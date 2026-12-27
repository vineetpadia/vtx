//! Read-only board-space picking and name lookup. Built on the loader thread;
//! no visibility, layer fan-out, zoom or camera state is baked into the index.
use super::{gpu::font, parallel, Board, Bounds, Display, Kind, Object, Pt, Shape, MM};
use std::{
    cmp::Reverse,
    sync::atomic::{AtomicBool, Ordering},
};

mod geometry;
mod search;
#[cfg(test)]
mod tests;
mod tree;
use geometry::{capsule, Details};
use search::Names;
use tree::{include, items, overlaps, span, Item, Tree, EMPTY};

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hit {
    Component(usize),
    Net(usize),
}

pub struct Index {
    fit: Bounds,
    objects: Tree,
    details: Details,
    components: Vec<Bounds>,
    nets: Vec<Bounds>,
    names: Names,
    // Built on first DRC/sidecar request, not on normal board open.
    uuid_order: std::sync::OnceLock<Vec<usize>>,
}

const CHUNK: usize = 2048;

// Everything one pass over some of the objects finds out.
struct Extents {
    all: Bounds,
    cuts: Bounds,
    copper: Bounds,
    pen: i64,
    components: Vec<Bounds>,
    nets: Vec<Bounds>,
    details: Details,
}

impl Extents {
    fn new(board: &Board) -> Self {
        Self {
            all: EMPTY,
            cuts: EMPTY,
            copper: EMPTY,
            pen: 0,
            components: vec![EMPTY; board.components.len()],
            nets: vec![EMPTY; board.nets.len()],
            details: Details::default(),
        }
    }

    fn add(
        &mut self,
        board: &Board,
        edge: Option<usize>,
        range: std::ops::Range<usize>,
        cancel: &AtomicBool,
    ) -> Result<(Vec<Bounds>, Vec<Item>), String> {
        let first = range.start;
        let mut boxes = Vec::with_capacity(range.len());
        for id in range {
            let obj = &board.objects[id];
            let b = self.details.add(id, obj, cancel)?;
            boxes.push(b);
            include(&mut self.all, b);
            if let Some(part) = obj.component.and_then(|i| self.components.get_mut(i)) {
                include(part, b);
            }
            if obj.net != 0 {
                if let Some(net) = self.nets.get_mut(obj.net) {
                    include(net, b);
                }
            }
            if matches!(obj.kind, Kind::Pad | Kind::Track | Kind::Via) {
                include(&mut self.copper, b);
            } else if matches!(obj.kind, Kind::Graphic | Kind::Footprint)
                && edge.is_some_and(|l| obj.layers.contains(&l))
            {
                include(&mut self.cuts, b);
                self.pen = self.pen.max(obj.width);
            }
        }
        let items = items(first, &boxes);
        Ok((boxes, items))
    }
}

impl Index {
    pub fn build(board: &Board, cancel: &AtomicBool) -> Result<Self, String> {
        let threads = parallel::threads(board.objects.len(), 2 * CHUNK);
        Self::build_on(threads, board, cancel)
    }

    /// The same on any number of threads.
    pub(super) fn build_on(
        threads: usize,
        board: &Board,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        check(cancel)?;
        if [
            board.objects.len(),
            board.components.len(),
            board.nets.len(),
        ]
        .iter()
        .any(|&len| len > u32::MAX as usize)
        {
            return Err("PCB exceeds 32-bit index space".into());
        }
        let edge = board.layers.iter().position(|s| s == "Edge.Cuts");
        let ranges = (0..board.objects.len().div_ceil(CHUNK)).map(|i| {
            let start = i * CHUNK;
            start..board.objects.len().min(start + CHUNK)
        });
        let shares = parallel::share(
            threads,
            ranges,
            |_| 0,
            cancel,
            || Extents::new(board),
            |extents, range| extents.add(board, edge, range, cancel),
        )?;
        let mut parts = Vec::with_capacity(shares.len());
        let Extents {
            mut all,
            mut cuts,
            mut copper,
            mut pen,
            mut components,
            mut nets,
            mut details,
        } = Extents::new(board);
        for (part, done) in shares {
            parts.extend(done);
            include(&mut all, part.all);
            include(&mut cuts, part.cuts);
            include(&mut copper, part.copper);
            pen = pen.max(part.pen);
            for (b, p) in components.iter_mut().zip(part.components) {
                include(b, p);
            }
            for (b, p) in nets.iter_mut().zip(part.nets) {
                include(b, p);
            }
            details.append(part.details);
        }
        parts.sort_unstable_by_key(|&(i, _)| i);
        let parts = parts.into_iter().map(|(_, part)| part).collect();
        let mut anchors = EMPTY;
        for (b, part) in components.iter_mut().zip(&board.components) {
            if *b == EMPTY {
                *b = span(part.at, part.at, 0);
                include(&mut anchors, *b);
            }
        }
        // Prefer the outline over outlying drawings, legends and dimensions,
        // but don't fit the whole view to a lone slot or a small local cutout.
        let fit = if cuts != EMPTY
            && (copper == EMPTY || overlaps(copper, cuts))
            && (0..2).all(|j| {
                let size = cuts[j + 2] - cuts[j];
                size > pen && (copper == EMPTY || size * 2 >= copper[j + 2] - copper[j])
            }) {
            cuts
        } else if all != EMPTY {
            all
        } else if anchors != EMPTY {
            anchors
        } else {
            [-1_000_000, -1_000_000, 1_000_000, 1_000_000]
        };
        let (names, objects) = parallel::join(
            threads,
            || Names::build(board, cancel),
            || Tree::join(threads, parts, cancel),
        )?;
        check(cancel)?;
        Ok(Self {
            fit,
            objects,
            details,
            components,
            nets,
            names,
            uuid_order: Default::default(),
        })
    }

    pub fn bounds(&self) -> Bounds {
        self.fit
    }

    pub fn object_bounds(&self, id: usize) -> Bounds {
        self.objects
            .boxes
            .get(id)
            .copied()
            .filter(|&b| b != EMPTY)
            .unwrap_or_default()
    }

    pub fn component_bounds(&self, id: usize) -> Bounds {
        self.components.get(id).copied().unwrap_or_default()
    }

    pub fn net_bounds(&self, id: usize) -> Option<Bounds> {
        self.nets.get(id).copied().filter(|&b| b != EMPTY)
    }

    pub fn search(&self, _board: &Board, query: &str, limit: usize) -> Vec<Hit> {
        self.names.search(query, limit)
    }

    /// Source IDs can map to multiple stack variants or fill polygons.
    pub fn uuid<'a>(&'a self, board: &Board, key: &str) -> &'a [usize] {
        let name = |i: usize| board.objects[i].uuid.as_deref().unwrap_or_default();
        let ids = self.uuid_order.get_or_init(|| {
            let mut ids: Vec<_> = (0..board.objects.len())
                .filter(|&i| !name(i).is_empty())
                .collect();
            ids.sort_unstable_by_key(|&i| (name(i), i));
            ids
        });
        let start = ids.partition_point(|&i| name(i) < key);
        let end = start + ids[start..].partition_point(|&i| name(i) == key);
        &ids[start..end]
    }

    /// All intersecting objects, not just the topmost pixel. Include the
    /// drill as part of its owner; do not let it obscure other layers.
    pub fn near(
        &self,
        board: &Board,
        at: Pt,
        radius: i64,
        layer: Option<usize>,
        net: Option<usize>,
    ) -> Vec<(usize, f64)> {
        let window = span(at, at, radius);
        let mut hits = Vec::new();
        self.objects.visit(window, |id| {
            let obj = &board.objects[id];
            if layer.is_some_and(|l| !obj.layers.contains(&l)) || net.is_some_and(|n| n != obj.net)
            {
                return;
            }
            let mut d = obj.drill.map_or(f64::INFINITY, |hole| capsule(at, hole));
            let drawn = layer.map_or_else(
                || obj.layers.iter().any(|l| !obj.bare().contains(l)),
                |l| !obj.bare().contains(&l),
            );
            if d > 0. && drawn {
                d = d.min(self.details.distance(id, obj, at, window));
            }
            if d <= radius as f64 + 1e-6 {
                hits.push((id, d.max(0.) / MM));
            }
        });
        hits.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        hits
    }

    /// `at` is already in board space (including the inverse of display.flip).
    pub fn pick(&self, board: &Board, display: &Display, at: Pt, tolerance: i64) -> Option<usize> {
        self.hit(board, display, at, tolerance, false)
    }

    /// A cursor in the middle of a drill should inspect its owner, even
    /// though a pixel query at the same location correctly finds no ink.
    pub fn probe(&self, board: &Board, display: &Display, at: Pt, tolerance: i64) -> Option<usize> {
        self.hit(board, display, at, tolerance, true)
    }

    fn hit(
        &self,
        board: &Board,
        display: &Display,
        at: Pt,
        tolerance: i64,
        inspect_drill: bool,
    ) -> Option<usize> {
        if display.opacity <= 0. || display.scale <= 0. || !display.scale.is_finite() {
            return None;
        }
        let tolerance = tolerance.max(0);
        let window = span(at, at, tolerance);
        let mut best = None;
        let mut drilled = false;
        let mut bore = None;
        self.objects.visit(window, |id| {
            if bore.is_some() {
                return;
            }
            let obj = &board.objects[id];
            let Some(layer) = display.layer(obj) else {
                return;
            };

            // The final GPU pass punches every visible drill through *all*
            // earlier layers. Inside one, only its own rim can be in reach;
            // never pick e.g. a selected track ending under the hole.
            let mark = display.marks.as_ref().map_or(0, |m| m[id]);
            let previous = mark & super::review::OLD != 0;
            // Old drill locations are context, not a cut through today's board.
            let depth = obj
                .drill
                .filter(|_| !previous)
                .map_or(f64::NEG_INFINITY, |hole| -capsule(at, hole));
            if depth > tolerance as f64 {
                bore = Some(id);
                best = None;
                return;
            }
            if depth > 0. && !drilled {
                drilled = true;
                best = None;
            } else if drilled && depth <= 0. {
                return;
            }
            let distance = if obj.bare().contains(&layer) {
                depth.abs() // no ring here, only the edge of the hole
            } else {
                self.details.distance(id, obj, at, window).max(depth)
            };
            // A tiny numerical allowance on analytic boundaries, far below 1 nm.
            if distance > tolerance as f64 + 1e-6 {
                return;
            }
            let distance = if distance <= 1e-6 { 0. } else { distance };
            let phase = if display.selected == Some(id) {
                3
            } else if previous {
                1
            } else if mark != 0
                || (display.marks.is_none() && obj.net != 0 && display.highlight == Some(obj.net))
            {
                2
            } else {
                0
            };
            let class = match obj.kind {
                Kind::Zone => 0,
                Kind::Track | Kind::Pad | Kind::Via => 1,
                Kind::Graphic | Kind::Footprint => 2,
                Kind::Text => 3,
            };
            // Avoid sticky, board-sized translucent pours. Otherwise prefer
            // direct hits, then proximity, then GPU paint order. Object ID
            // breaks ties within a batch independently of tree traversal.
            let rank = (
                obj.kind != Kind::Zone,
                -distance,
                phase,
                class,
                layer == display.active,
                Reverse(layer),
                obj.kind as u32,
            );
            if best.is_none_or(|old| (rank, id) > old) {
                best = Some((rank, id));
            }
        });
        best.map(|(_, id)| id)
            .or(if inspect_drill { bore } else { None })
    }

    pub fn describe(&self, board: &Board, id: usize) -> String {
        let Some(obj) = board.objects.get(id) else {
            return String::new();
        };
        let mut parts = vec![match obj.kind {
            Kind::Pad => format!("Pad {}", short(obj.number(), 16))
                .trim_end()
                .to_owned(),
            Kind::Via => obj
                .contact
                .as_ref()
                .map_or_else(|| "Via".into(), |p| format!("Via ({})", p.kind)),
            Kind::Track if matches!(obj.shapes.first(), Some(Shape::Arc(..))) => "Track arc".into(),
            Kind::Track => "Track".into(),
            Kind::Zone => match obj.fill {
                super::Fill::Outline => "Zone (no stored fill)",
                super::Fill::Keepout => "Keepout",
                _ => "Zone",
            }
            .into(),
            Kind::Footprint => "Footprint".into(),
            Kind::Graphic => "Graphic".into(),
            Kind::Text => obj
                .shapes
                .iter()
                .find_map(|s| match s {
                    Shape::Text { text, .. } => Some(format!("Text “{}”", short(text, 40))),
                    _ => None,
                })
                .unwrap_or_else(|| "Text".into()),
        }];
        if let Some(c) = obj.component.and_then(|i| board.components.get(i)) {
            let name = format!("{} {}", short(&c.reference, 16), short(&c.value, 28));
            if !name.trim().is_empty() {
                parts.push(name.trim().to_owned());
            }
        }
        if obj.net != 0 {
            if let Some(name) = board.nets.get(obj.net) {
                parts.push(format!("Net {}", short(name, 40)));
            }
        }
        let layers = |i: usize| board.layers.get(i).map(|s| short(s, 20));
        let mut names = obj.layers.iter().copied().filter_map(layers);
        if let Some(first) = names.next() {
            parts.push(match names.next_back() {
                None => first,
                Some(last) if obj.kind == Kind::Via => format!("{first}–{last}"),
                Some(last) if obj.layers.len() == 2 => format!("{first}, {last}"),
                Some(_) => format!("{first} +{}", obj.layers.len() - 1),
            });
        }
        if obj.kind == Kind::Pad {
            match obj.shapes.first() {
                Some(Shape::Rect { size: [w, h], .. }) => {
                    parts.push(format!("{} × {} mm", mm(*w as f64), mm(*h as f64)))
                }
                Some(Shape::Stroke(a, b, w)) => parts.push(diameter(*a, *b, *w)),
                _ => (),
            }
        } else if obj.width > 0 && matches!(obj.kind, Kind::Track | Kind::Via) {
            let prefix = if obj.kind == Kind::Via { "Ø" } else { "" };
            parts.push(format!("{}{} mm", prefix, mm(obj.width as f64)));
        }
        if let Some((a, b, w)) = obj.drill {
            parts.push(format!("drill {}", diameter(a, b, w)));
        }
        parts.join(" · ")
    }
}

fn short(s: &str, limit: usize) -> String {
    let mut chars = s.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut text: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

fn mm(nm: f64) -> String {
    format!("{:.6}", nm / MM)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn diameter(a: Pt, b: Pt, w: i64) -> String {
    if a == b {
        return format!("Ø{} mm", mm(w as f64));
    }
    let length = (a[0].abs_diff(b[0]) as f64).hypot(a[1].abs_diff(b[1]) as f64) + w as f64;
    format!("{} × {} mm", mm(length), mm(w as f64))
}
