//! The bare board as closed meshes: substrate, copper, solder mask, silkscreen
//! and plated holes. CPU only; positions are mm with X as on the board, Y up
//! (board Y negated) and Z up from the bottom face of the substrate.
//!
//! Every layer is one polygon union on an integer grid, extruded. Caps and
//! walls share their vertices, so each part is watertight by construction.
//!
//! Parts are in painter's order: where two overlap, the later one is the real
//! material. Copper lies inside the slab of mask that covers it (and inner
//! copper inside the substrate). A mask that followed the relief of the copper
//! would add as many triangles as the copper itself without looking different.
use super::{Board, Fill, Object, Pt, Shape, MM};
use std::sync::atomic::{AtomicBool, Ordering};

mod flat;
mod holes;
mod mesh;
mod outline;
mod region;
mod stack;
mod sweep;
#[cfg(test)]
mod tests;
use flat::{Builder, Contours};
use holes::Hole;
use mesh::{extrude, Frame};
use region::{boolean, Rule};
use stack::Stack;

#[derive(Default, Debug, Clone)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    /// Counterclockwise from outside.
    pub triangles: Vec<[u32; 3]>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Substrate,
    Mask,
    Copper,
    Barrel,
    Silk,
}
#[derive(Debug)]
pub struct Part {
    pub name: String,
    pub role: Role,
    pub color: [u8; 4], // sRGB, alpha
    pub mesh: Mesh,
}
#[derive(Debug, Default)]
pub struct Solid {
    pub parts: Vec<Part>,
    /// Outer faces of the outer copper, where components sit.
    pub top: f32,
    pub bottom: f32,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone)]
pub struct Options {
    /// Invisible unless the board is cut open.
    pub inner_copper: bool,
    /// Cut copper at the board edge, as routing the board does to castellated
    /// pads. Otherwise it shows as drawn.
    pub clip_copper: bool,
    pub mask: bool,
    pub silkscreen: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            inner_copper: false,
            clip_copper: false,
            mask: true,
            silkscreen: true,
        }
    }
}

/// The underside of the mask lies this deep in the substrate. Flush faces would
/// fight for the same depth, and a face in the open would tint the view twice.
const SINK: f64 = 0.01; // mm

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

/// Zone outlines and keepouts are not made of anything.
fn is_drawn(object: &Object) -> bool {
    !matches!(object.fill, Fill::Outline | Fill::Keepout)
}
fn is_copper(board: &Board, object: &Object) -> bool {
    is_drawn(object)
        && object
            .layers
            .iter()
            .any(|&l| board.layers.get(l).is_some_and(|n| n.ends_with(".Cu")))
}

/// Middle of the outline, or of everything when there is none, on the grid.
fn origin(board: &Board) -> Pt {
    let edge = board.layers.iter().position(|l| l == "Edge.Cuts");
    let mut range = [[i64::MAX, i64::MAX], [i64::MIN, i64::MIN]];
    let mut include = |p: Pt| {
        for j in 0..2 {
            range[0][j] = range[0][j].min(p[j]);
            range[1][j] = range[1][j].max(p[j]);
        }
    };
    let on_edge = |o: &&Object| edge.is_some_and(|e| o.layers.contains(&e));
    let mut any = false;
    for pass in [true, false] {
        for object in board.objects.iter().filter(|o| !pass || on_edge(o)) {
            for shape in &object.shapes {
                any = true;
                match *shape {
                    Shape::Stroke(a, b, _) | Shape::Arc(a, _, b, _) => [a, b].map(&mut include),
                    Shape::Rect { center: at, .. } | Shape::Text { at, .. } => {
                        [at; 2].map(&mut include)
                    }
                    Shape::Polygon(ref p) => {
                        p.iter().for_each(|&p| include(p));
                        continue;
                    }
                };
            }
        }
        if any {
            break;
        }
    }
    if !any {
        return [0; 2];
    }
    let grid = flat::GRID as i64;
    [0, 1].map(|j| (range[0][j] / 2 + range[1][j] / 2).div_euclid(grid) * grid)
}

/// The independent pieces of work. Sides are 0 for the top, copper counts from
/// the top.
#[derive(Clone, Copy)]
enum Layer {
    Substrate,
    Mask(usize),
    Copper(usize),
    Barrels,
    Silk(usize, bool), // side, on top of a mask
}

struct Plan<'a> {
    board: &'a Board,
    options: &'a Options,
    frame: Frame,
    stack: &'a Stack,
    holes: &'a [Hole],
    crowded: &'a [bool],
    outline: &'a Contours,
    cancel: &'a AtomicBool,
    // Worth a warning, but only one for all layers.
    crossing: AtomicBool,
    clamped: AtomicBool,
}
impl Plan<'_> {
    fn describe(&self, layer: Layer) -> (String, Role, [u8; 4]) {
        let (name, role, color) = match layer {
            Layer::Substrate => ("Substrate", Role::Substrate, self.stack.body),
            Layer::Mask(s) => (["F.Mask", "B.Mask"][s], Role::Mask, self.stack.mask[s]),
            Layer::Copper(i) => {
                let name = self.stack.layers[i].map_or("", |l| &self.board.layers[l]);
                (name, Role::Copper, stack::COPPER)
            }
            Layer::Barrels => ("Plated holes", Role::Barrel, stack::COPPER),
            Layer::Silk(s, _) => (
                ["F.Silkscreen", "B.Silkscreen"][s],
                Role::Silk,
                self.stack.ink[s],
            ),
        };
        (name.to_owned(), role, color)
    }
    fn build(&self, layer: Layer) -> Result<(Mesh, Option<String>), String> {
        let mesh = match layer {
            Layer::Substrate => return self.substrate(),
            Layer::Mask(side) => self.mask(side)?,
            Layer::Copper(index) => self.copper(index)?,
            Layer::Barrels => holes::barrels(self)?,
            Layer::Silk(side, masked) => self.silk(side, masked)?,
        };
        Ok((mesh, None))
    }
    fn substrate(&self) -> Result<(Mesh, Option<String>), String> {
        let (mesh, skipped) = holes::substrate(self)?;
        let note = (skipped > 0).then(|| {
            format!("Substrate is not cut for {skipped} blind or buried via(s) that run into another hole or the board edge")
        });
        Ok((mesh, note))
    }
    fn layer(&self, names: &[&str]) -> Option<usize> {
        let layers = &self.board.layers;
        layers.iter().position(|l| names.contains(&l.as_str()))
    }
    fn drills(&self, copper: usize) -> Contours {
        let last = self.stack.copper.len() - 1;
        holes::contours(self.frame.0, self.holes, |h| h.cuts(copper, last))
    }
    /// The union-to-be of everything drawn on one layer.
    fn artwork(&self, layer: Option<usize>) -> Result<Contours, String> {
        let mut pen = Builder::new(self.frame.0);
        let Some(layer) = layer else {
            return Ok(pen.out);
        };
        for object in &self.board.objects {
            let ringless = object.bare().contains(&layer);
            if !object.layers.contains(&layer) || ringless || !is_drawn(object) {
                continue;
            }
            check(self.cancel)?;
            for shape in &object.shapes {
                match *shape {
                    Shape::Text { .. } => self.text(&mut pen, object, shape)?,
                    Shape::Polygon(ref points) => {
                        if pen.polygon(points) && region::settle(&mut pen.out, self.cancel)? {
                            self.crossing.store(true, Ordering::Relaxed);
                        }
                    }
                    _ => pen.shape(shape),
                }
            }
        }
        if pen.clamped {
            self.clamped.store(true, Ordering::Relaxed);
        }
        Ok(pen.out)
    }
    fn text(&self, pen: &mut Builder, object: &Object, shape: &Shape) -> Result<(), String> {
        let Shape::Text {
            at,
            size,
            angle,
            mirror,
            style,
            ref text,
        } = *shape
        else {
            return Ok(());
        };
        // KiCad never lets the pen exceed a quarter of the text.
        let least = size[0].min(size[1]);
        let width = if object.width > 0 {
            object.width.min(least / 4)
        } else {
            least / 8
        };
        let stroke = |a, b| pen.pen(a, b, width);
        super::gpu::font::strokes(
            at,
            size,
            angle,
            mirror,
            style,
            width,
            text,
            self.cancel,
            stroke,
        )?;
        Ok(())
    }
    fn copper(&self, index: usize) -> Result<Mesh, String> {
        let art = self.artwork(self.stack.layers[index])?;
        let mut cut = self.drills(index);
        if self.options.clip_copper {
            cut.append(&region::outside(self.outline, &art));
        }
        let region = boolean(&art, &cut, Rule::Difference, self.cancel)?;
        extrude(self.frame, &region, self.stack.copper[index], self.cancel)
    }
    // Openings and holes. `side` 0 is the top.
    fn openings(&self, side: usize) -> Result<Contours, String> {
        let layer = self.layer(&[["F.Mask", "B.Mask"][side]]);
        let mut cut = self.artwork(layer)?;
        cut.append(&self.drills(side * (self.stack.copper.len() - 1)));
        Ok(cut)
    }
    // From the substrate outwards, as [low, high].
    fn above(&self, side: usize, from: f64, to: f64) -> [f64; 2] {
        if side == 0 {
            [self.stack.thickness + from, self.stack.thickness + to]
        } else {
            [-to, -from]
        }
    }
    fn mask(&self, side: usize) -> Result<Mesh, String> {
        let cut = self.openings(side)?;
        let region = boolean(self.outline, &cut, Rule::Difference, self.cancel)?;
        let z = self.above(side, -SINK, self.stack.mask_face(side));
        extrude(self.frame, &region, z, self.cancel)
    }
    fn silk(&self, side: usize, masked: bool) -> Result<Mesh, String> {
        let names = [["F.SilkS", "F.Silkscreen"], ["B.SilkS", "B.Silkscreen"]][side];
        let art = self.artwork(self.layer(&names))?;
        if art.is_empty() {
            return Ok(Mesh::default());
        }
        let mut cut = self.openings(side)?;
        cut.append(&region::outside(self.outline, &art));
        let region = boolean(&art, &cut, Rule::Difference, self.cancel)?;
        let face = self.stack.mask_face(side);
        let from = if masked { face } else { -SINK };
        let z = self.above(side, from, face + self.stack.silk[side]);
        extrude(self.frame, &region, z, self.cancel)
    }
}

pub fn build(board: &Board, options: &Options, cancel: &AtomicBool) -> Result<Solid, String> {
    check(cancel)?;
    let mut warnings = Vec::new();
    let stack = Stack::new(board, &mut warnings);
    let frame = Frame(origin(board));
    let outline = outline::build(board, frame.0, cancel)?;
    warnings.extend(outline.warnings);
    let holes = holes::collect(board, &stack, cancel)?;
    let crowded = holes::crowded(frame.0, &holes, &outline.region, &stack, cancel)?;
    let plan = Plan {
        board,
        options,
        frame,
        stack: &stack,
        holes: &holes,
        crowded: &crowded,
        outline: &outline.region,
        cancel,
        crossing: AtomicBool::new(false),
        clamped: AtomicBool::new(false),
    };
    let plan = &plan;
    let last = stack.copper.len() - 1;
    let masked = |side: usize| options.mask && stack.masked[side];
    let mut layers = vec![Layer::Substrate];
    layers.extend((0..2).filter(|&s| masked(s)).map(Layer::Mask));
    if options.inner_copper {
        layers.extend((1..last).map(Layer::Copper));
    }
    layers.extend([Layer::Copper(0), Layer::Copper(last), Layer::Barrels]);
    if options.silkscreen {
        layers.extend([0, 1].map(|s| Layer::Silk(s, masked(s))));
    }

    let done: Vec<_> = std::thread::scope(|scope| {
        let running: Vec<_> = layers
            .iter()
            .map(|&layer| {
                std::thread::Builder::new()
                    .name("vtx pcb layer".into())
                    .spawn_scoped(scope, move || plan.build(layer))
            })
            .collect();
        running
            .into_iter()
            .map(|job| match job {
                Ok(job) => job.join().unwrap_or_else(|_| Err("internal error".into())),
                Err(e) => Err(e.to_string()),
            })
            .collect()
    });
    check(cancel)?;
    if plan.crossing.load(Ordering::Relaxed) {
        warnings.push("Self-crossing polygons are filled throughout".into());
    }
    if plan.clamped.load(Ordering::Relaxed) {
        warnings.push("Some artwork lies beyond the supported size and is distorted".into());
    }
    let mut parts = Vec::new();
    for (&layer, result) in layers.iter().zip(done) {
        let (name, role, color) = plan.describe(layer);
        match result {
            Ok((mesh, note)) => {
                warnings.extend(note);
                if !mesh.triangles.is_empty() {
                    parts.push(Part {
                        name,
                        role,
                        color,
                        mesh,
                    });
                }
            }
            // One bad layer should not cost the whole view.
            Err(e) => warnings.push(format!("Incomplete 3D board: {name} is missing ({e})")),
        }
    }
    let [_, top] = stack.copper[0];
    let [bottom, _] = stack.copper[last];
    Ok(Solid {
        parts,
        top: top as f32,
        bottom: bottom as f32,
        warnings,
    })
}
