//! Immutable CPU-side vertex streams, built on the loader thread.
use super::{check, fill, font, AtomicBool, Board, Kind, Pt, Shape};
use bytemuck::{Pod, Zeroable};
use std::{collections::HashMap, f64::consts::TAU, mem::size_of, sync::Arc};

// Integer coordinates keep small features stable even at high magnification:
// the vertex shader subtracts the integer camera *before* conversion to f32.
type Pos = [i32; 2];
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Stroke {
    a: Pos,
    b: Pos,
    radius: f32,
    id: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Rectangle {
    center: Pos,
    half: [f32; 2],
    axis: [f32; 2],
    radius: f32,
    id: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Sector {
    a: Pos,
    b: Pos,
    rise: f32, // signed sagitta, not the offset to a potentially remote center
    radius: f32,
    id: u32,
    caps: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Strip {
    top: [i32; 3], // left, right, y
    bottom: [i32; 3],
    id: u32,
}

fn point(p: Pt) -> [f64; 2] {
    p.map(|v| v as f64)
}

struct Circle {
    center: [f64; 2],
    radius: f64,
    start: f64,
    sweep: f64,
}
impl Circle {
    fn through(a: Pt, m: Pt, b: Pt) -> Option<Self> {
        let det = 2. * fill::cross(a, m, b) as f64;
        if det == 0. {
            return None;
        }
        let [x, y] = point(a);
        let (u, v) = (m[0] as f64 - x, m[1] as f64 - y);
        let (w, h) = (b[0] as f64 - x, b[1] as f64 - y);
        let l = u * u + v * v;
        let k = w * w + h * h;
        let (cx, cy) = ((l * h - k * v) / det, (k * u - l * w) / det);
        let radius = cx.hypot(cy);
        let start = (-cy).atan2(-cx);
        let end = (h - cy).atan2(w - cx);
        let sign = det.signum();
        let sweep = ((end - start) * sign).rem_euclid(TAU) * sign;
        (radius > 0. && radius < 1e16 && sweep != 0.).then_some(Self {
            center: [x + cx, y + cy],
            radius,
            start,
            sweep,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Space {
    pub origin: [f64; 2],
    pub unit: f64, // nm per integer GPU coordinate
}
impl Space {
    fn new(board: &Board, cancel: &AtomicBool) -> Result<Self, String> {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        let mut include = |p: Pt, pad: f64| {
            for j in 0..2 {
                lo[j] = lo[j].min(p[j] as f64 - pad);
                hi[j] = hi[j].max(p[j] as f64 + pad);
            }
        };
        for obj in &board.objects {
            check(cancel)?;
            if let Some((a, b, _)) = obj.drill {
                include(a, 0.);
                include(b, 0.);
            }
            for shape in &obj.shapes {
                check(cancel)?;
                match *shape {
                    Shape::Stroke(a, b, _) => {
                        include(a, 0.);
                        include(b, 0.);
                    }
                    Shape::Rect { center, .. } => include(center, 0.),
                    Shape::Text {
                        at, size, ref text, ..
                    } => {
                        let cols = text.lines().map(str::len).max().unwrap_or(0);
                        include(
                            at,
                            cols as f64 * size[0] as f64
                                + text.lines().count() as f64 * size[1] as f64,
                        );
                    }
                    Shape::Polygon(ref points) => {
                        for chunk in points.chunks(4096) {
                            check(cancel)?;
                            for &p in chunk {
                                include(p, 0.);
                            }
                        }
                    }
                    Shape::Arc(a, m, b, _) => {
                        // A minor arc stays within a sagitta of the chord.
                        let rise = Circle::through(a, m, b)
                            .map_or(0., |c| 2. * c.radius * (0.25 * c.sweep).sin().powi(2));
                        include(a, rise);
                        include(b, rise);
                        include(m, 0.);
                    }
                }
            }
        }
        if !lo[0].is_finite() {
            return Ok(Self {
                origin: [0.; 2],
                unit: 1.,
            });
        }
        let origin = [0, 1].map(|j| ((hi[j] + lo[j]) * 0.5).round());
        // Both camera and vertex coordinates have headroom for signed subtraction.
        let unit = ((hi[0] - lo[0]).max(hi[1] - lo[1]) / 2e9).ceil().max(1.);
        Ok(Self { origin, unit })
    }

    fn pos(self, p: [f64; 2]) -> Pos {
        [0, 1].map(|j| ((p[j] - self.origin[j]) / self.unit).round() as i32)
    }
    fn row(self, [x0, x1, y]: [f64; 3]) -> [i32; 3] {
        let [a, y] = self.pos([x0, y]);
        [a, ((x1 - self.origin[0]) / self.unit).round() as i32, y]
    }
    fn half(self, diameter: i64) -> f32 {
        (diameter as f64 * 0.5 / self.unit) as f32
    }
    fn stroke(self, a: Pt, b: Pt, width: i64, id: u32) -> Stroke {
        Stroke {
            a: self.pos(point(a)),
            b: self.pos(point(b)),
            radius: self.half(width),
            id,
        }
    }
}

pub(super) type Aabb = [f32; 4];
fn bounds(a: Pos, b: Pos, pad: f32) -> Aabb {
    [
        a[0].min(b[0]) as f32 - pad,
        a[1].min(b[1]) as f32 - pad,
        a[0].max(b[0]) as f32 + pad,
        a[1].max(b[1]) as f32 + pad,
    ]
}
pub(super) trait Instance: Pod {
    fn extent(self) -> (Aabb, u32);
}
impl Instance for Stroke {
    fn extent(self) -> (Aabb, u32) {
        (bounds(self.a, self.b, self.radius.abs()), self.id)
    }
}
impl Instance for Rectangle {
    fn extent(self) -> (Aabb, u32) {
        (
            bounds(self.center, self.center, self.half[0] + self.half[1]),
            self.id,
        )
    }
}
impl Instance for Sector {
    fn extent(self) -> (Aabb, u32) {
        (
            bounds(self.a, self.b, self.radius + self.rise.abs()),
            self.id,
        )
    }
}
impl Instance for Strip {
    fn extent(self) -> (Aabb, u32) {
        let [x0, x1, y] = self.top;
        let [x2, x3, z] = self.bottom;
        (bounds([x0.min(x2), y], [x1.max(x3), z], 0.), self.id)
    }
}

// Keep draw count low at fit-to-board and reject whole spatial blocks when
// zoomed in. A page always fits even conservative native buffer limits.
pub(super) const PAGE: usize = 1 << 20;
pub(super) const BLOCK: usize = 512;
#[derive(Clone, Copy)]
pub(super) struct Block {
    pub bounds: Aabb,
    pub ids: [u32; 2],
    pub nets: u64,
}
pub(super) struct Stream<T> {
    pub data: Vec<T>,
    pub blocks: Vec<Block>,
}
impl<T> Default for Stream<T> {
    fn default() -> Self {
        Self {
            data: Vec::new(),
            blocks: Vec::new(),
        }
    }
}

// Aligned median splits give spatial locality without building (or retaining)
// a tree, allocating sort keys, or copying a second vertex array.
fn partition<T: Instance>(data: &mut [T], axis: usize, cancel: &AtomicBool) -> Result<(), String> {
    if data.len() > BLOCK {
        check(cancel)?;
        let i = data.len().div_ceil(BLOCK) / 2 * BLOCK;
        data.select_nth_unstable_by_key(i, |t| {
            let b = t.extent().0;
            (b[axis] + b[axis + 2]) as i64
        });
        let (left, right) = data.split_at_mut(i);
        partition(left, 1 - axis, cancel)?;
        partition(right, 1 - axis, cancel)?;
    }
    Ok(())
}

impl<T: Instance> Stream<T> {
    fn finish(&mut self, records: &[[u32; 2]], cancel: &AtomicBool) -> Result<usize, String> {
        for page in self.data.chunks_mut(PAGE) {
            partition(page, 0, cancel)?;
            for block in page.chunks(BLOCK) {
                check(cancel)?;
                let (mut b, id) = block[0].extent();
                let mut ids = [id; 2];
                let mut nets = 0u64;
                for value in block {
                    let (a, id) = value.extent();
                    for j in 0..2 {
                        b[j] = b[j].min(a[j]);
                        b[j + 2] = b[j + 2].max(a[j + 2]);
                    }
                    ids = [ids[0].min(id), ids[1].max(id)];
                    nets |= 1u64 << (records[id as usize][0] & 63);
                }
                self.blocks.push(Block {
                    bounds: b,
                    ids,
                    nets,
                });
            }
        }
        self.data.shrink_to_fit();
        Ok(self.data.len() * size_of::<T>())
    }
}

pub(super) struct Bucket {
    pub layers: Vec<usize>,
    pub bare: Vec<usize>, // subset without rings, where only drills show
    pub kind: Kind,
    pub fills: Stream<Strip>,
    pub rects: Stream<Rectangle>,
    pub lines: Stream<Stroke>,
    pub arcs: Stream<Sector>,
    pub drills: Stream<Stroke>,
}
impl Bucket {
    fn new(layers: &[usize], kind: Kind) -> Self {
        Self {
            layers: layers.to_vec(),
            bare: Vec::new(),
            kind,
            fills: Default::default(),
            rects: Default::default(),
            lines: Default::default(),
            arcs: Default::default(),
            drills: Default::default(),
        }
    }

    fn arc(&mut self, space: Space, id: u32, a: Pt, m: Pt, b: Pt, width: i64) -> bool {
        let Some(circle) = Circle::through(a, m, b) else {
            self.lines.data.push(space.stroke(a, m, width, id));
            self.lines.data.push(space.stroke(m, b, width, id));
            return false;
        };
        // Split *analytic* sectors solely to limit overdraw. No chord-error
        // threshold or view-dependent re-tessellation is needed at any zoom.
        let step = (8. * width as f64 / circle.radius)
            .sqrt()
            .clamp(TAU / 256., TAU / 4.);
        let n = (circle.sweep.abs() / step).ceil() as usize;
        let sweep = circle.sweep / n as f64;
        let rise = (sweep.signum() * 2. * circle.radius * (0.25 * sweep).sin().powi(2) / space.unit)
            as f32;
        let mut start = space.pos(point(a));
        for i in 1..=n {
            let end = if i == n {
                space.pos(point(b))
            } else {
                let (s, c) = (circle.start + i as f64 * sweep).sin_cos();
                space.pos([
                    circle.center[0] + c * circle.radius,
                    circle.center[1] + s * circle.radius,
                ])
            };
            let caps = (i == 1) as u32 | ((i == n) as u32) << 1;
            self.arcs.data.push(Sector {
                a: start,
                b: end,
                rise,
                radius: space.half(width),
                id,
                caps,
            });
            start = end;
        }
        true
    }
}

pub struct Geometry {
    pub(super) space: Space,
    pub(super) buckets: Vec<Bucket>,
    // One indirection keeps even a multi-layer via to one 24-byte instance.
    // Share this small table with Gpu for constant-time selection lookup.
    pub(super) records: Arc<Vec<[u32; 2]>>, // net, (bucket << 3 | kind)
    warnings: Vec<String>,
    bytes: usize,
}
impl Geometry {
    pub fn build(board: &Board, cancel: &AtomicBool) -> Result<Self, String> {
        check(cancel)?;
        if board.objects.len() >= u32::MAX as usize || board.nets.len() >= u32::MAX as usize {
            return Err("PCB exceeds 32-bit object or net index space".into());
        }
        let space = Space::new(board, cancel)?;
        let mut warnings = Vec::new();
        if space.unit > 1. {
            warnings.push(format!(
                "Large PCB extent: display coordinates rounded to {} nm",
                space.unit
            ));
        }
        let mut records = Vec::with_capacity(board.objects.len());
        let mut lookup = HashMap::new();
        let mut buckets = Vec::new();
        let (mut missing, mut repaired, mut bad_arcs, mut unknown) = (0, 0, 0, false);
        for (index, obj) in board.objects.iter().enumerate() {
            check(cancel)?;
            let id = index as u32;
            if obj.layers.is_empty() || obj.layers.iter().any(|&l| l >= board.layers.len()) {
                return Err(format!(
                    "PCB object {} has an invalid layer assignment",
                    index
                ));
            }
            let kind = obj.kind as u32;
            let group = *lookup
                .entry((kind, obj.layers.as_slice(), obj.bare()))
                .or_insert_with(|| {
                    let idx = buckets.len();
                    buckets.push(Bucket::new(&obj.layers, obj.kind));
                    buckets[idx].bare = obj.bare().to_vec();
                    idx
                });
            if group > (u32::MAX >> 3) as usize || obj.net >= u32::MAX as usize {
                return Err("PCB exceeds renderer layer or net limits".into());
            }
            records.push([obj.net as u32, (group as u32) << 3 | kind]);
            let batch = &mut buckets[group];
            if let Some((a, b, diameter)) = obj.drill {
                let mut hole = space.stroke(a, b, diameter, id);
                if !obj.plated() {
                    hole.radius = -hole.radius; // drawn with a rim, see board.wgsl
                }
                batch.drills.data.push(hole);
            }
            for shape in &obj.shapes {
                check(cancel)?;
                match *shape {
                    Shape::Stroke(a, b, width) => {
                        batch.lines.data.push(space.stroke(a, b, width, id))
                    }
                    Shape::Rect {
                        center,
                        size,
                        angle,
                        radius,
                    } => {
                        let (s, c) = angle.to_radians().sin_cos();
                        batch.rects.data.push(Rectangle {
                            center: space.pos(point(center)),
                            half: size.map(|v| space.half(v)),
                            axis: [c as f32, -s as f32],
                            radius: (radius as f64 / space.unit) as f32,
                            id,
                        });
                    }
                    Shape::Arc(a, m, b, width) => {
                        if !batch.arc(space, id, a, m, b, width) {
                            bad_arcs += 1;
                        }
                    }
                    Shape::Polygon(ref points) => {
                        let out = &mut batch.fills.data;
                        let checkpoint = out.len();
                        let strip = |a, b| Strip {
                            top: space.row(a),
                            bottom: space.row(b),
                            id,
                        };
                        if !fill::triangulate(points, cancel, |a, b| out.push(strip(a, b)))? {
                            out.truncate(checkpoint);
                            if fill::crossing_fill(points, |a, b| out.push(strip(a, b))) {
                                repaired += 1;
                            } else {
                                missing += 1;
                            }
                        }
                    }
                    Shape::Text {
                        at,
                        size,
                        angle,
                        mirror,
                        style,
                        ref text,
                    } => {
                        let radius = space.half(if obj.width > 0 {
                            obj.width
                        } else {
                            size[0].min(size[1]) / 8
                        });
                        unknown |= !font::strokes(
                            at,
                            size,
                            angle,
                            mirror,
                            style,
                            text,
                            cancel,
                            |a, b| {
                                batch.lines.data.push(Stroke {
                                    a: space.pos(a),
                                    b: space.pos(b),
                                    radius,
                                    id,
                                });
                            },
                        )?;
                    }
                }
            }
        }
        if missing > 0 {
            warnings.insert(0, format!("Incomplete PCB: {} polygon fill(s) failed triangulation; copper may be missing", missing));
        }
        if repaired > 0 {
            warnings.push(format!(
                "{} self-crossing polygon(s) shown with approximate even-odd fill",
                repaired
            ));
        }
        if bad_arcs > 0 {
            warnings.push(format!(
                "{} degenerate PCB arc(s) approximated by lines",
                bad_arcs
            ));
        }
        if unknown {
            warnings.push("Some PCB text glyphs are unavailable and shown as boxes".into());
        }
        let mut bytes = records.len() * size_of::<[u32; 2]>();
        for b in &mut buckets {
            bytes += b.fills.finish(&records, cancel)?;
            bytes += b.rects.finish(&records, cancel)?;
            bytes += b.lines.finish(&records, cancel)?;
            bytes += b.arcs.finish(&records, cancel)?;
            bytes += b.drills.finish(&records, cancel)?;
        }
        check(cancel)?;
        Ok(Self {
            space,
            buckets,
            records: Arc::new(records),
            warnings,
            bytes,
        })
    }

    /// Once uploaded, keep only the diagnostics, byte count and shared metadata.
    pub fn release_staging(&mut self) {
        self.buckets = Vec::new();
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}
