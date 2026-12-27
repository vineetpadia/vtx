//! Immutable CPU-side vertex streams, built on the loader thread.
use super::super::parallel::{self, Jobs};
use super::{check, fill, font, AtomicBool, Board, Kind, Pt, Shape};
use bytemuck::{Pod, Zeroable};
use std::{
    collections::{HashMap, HashSet},
    f64::consts::TAU,
    mem::{size_of, MaybeUninit},
    ops::Range,
    sync::Arc,
};

#[cfg(test)]
mod tests;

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

// A place between two shapes: object, then shape.
type Cut = (usize, usize);

const SURVEY: usize = 4096;
// About 100 us of tessellation, in units of one stroke.
const PIECE: usize = 8192;

enum Piece {
    Shapes(Range<Cut>),
    Band(Cut, Arc<fill::Rows>, usize), // of a large polygon
}

struct Survey {
    lo: [f64; 2],
    hi: [f64; 2],
    cuts: Vec<Cut>,
    pours: Vec<(Cut, fill::Rows)>, // large polygons and where to cut them
}

// The extent of some objects, and where to cut them for equal work: objects
// range from one stroke to a layer of copper with 100 000 points.
fn survey(
    board: &Board,
    range: Range<usize>,
    split: bool,
    cancel: &AtomicBool,
) -> Result<Survey, String> {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    let mut include = |p: Pt, pad: f64| {
        for j in 0..2 {
            lo[j] = lo[j].min(p[j] as f64 - pad);
            hi[j] = hi[j].max(p[j] as f64 + pad);
        }
    };
    let mut cuts = Vec::new();
    let mut pours = Vec::new();
    let mut work = 0;
    for index in range {
        let obj = &board.objects[index];
        work += 1;
        if let Some((a, b, _)) = obj.drill {
            include(a, 0.);
            include(b, 0.);
        }
        for (i, shape) in obj.shapes.iter().enumerate() {
            work += 1;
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
                        cols as f64 * size[0] as f64 + text.lines().count() as f64 * size[1] as f64,
                    );
                    work += 16 * text.len();
                }
                Shape::Polygon(ref points) => {
                    for chunk in points.chunks(4096) {
                        check(cancel)?;
                        for &p in chunk {
                            include(p, 0.);
                        }
                    }
                    match split.then(|| fill::rows(points)).flatten() {
                        Some(rows) => pours.push(((index, i), rows)),
                        None => work += 8 * points.len(),
                    }
                }
                Shape::Arc(a, m, b, _) => {
                    // A minor arc stays within a sagitta of the chord.
                    let rise = Circle::through(a, m, b)
                        .map_or(0., |c| 2. * c.radius * (0.25 * c.sweep).sin().powi(2));
                    include(a, rise);
                    include(b, rise);
                    include(m, 0.);
                    work += 4;
                }
            }
            if work >= PIECE {
                work = 0;
                cuts.push(if i + 1 < obj.shapes.len() {
                    (index, i + 1)
                } else {
                    (index + 1, 0)
                });
            }
        }
    }
    Ok(Survey {
        lo,
        hi,
        cuts,
        pours,
    })
}

#[derive(Clone, Copy)]
pub(super) struct Space {
    pub origin: [f64; 2],
    pub unit: f64, // nm per integer GPU coordinate
}

// `v.round() as i32` without a library call, which baseline x86-64 needs.
#[inline]
fn round(v: f64) -> i32 {
    let whole = v as i64;
    let rest = v - whole as f64;
    let near = whole.saturating_add((rest >= 0.5) as i64 - (rest <= -0.5) as i64);
    near.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

impl Space {
    fn new(
        threads: usize,
        board: &Board,
        cancel: &AtomicBool,
    ) -> Result<(Self, Vec<Piece>), String> {
        let objects = board.objects.len();
        let ranges = (0..objects.div_ceil(SURVEY)).map(|i| i * SURVEY..objects);
        let parts = parallel::map(
            threads,
            ranges,
            |_| 0,
            cancel,
            |range| {
                let end = range.end.min(range.start + SURVEY);
                survey(board, range.start..end, threads > 1, cancel)
            },
        )?;
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        let mut pieces = Vec::new();
        let mut start = (0, 0);
        for part in parts {
            for j in 0..2 {
                lo[j] = lo[j].min(part.lo[j]);
                hi[j] = hi[j].max(part.hi[j]);
            }
            for cut in part.cuts {
                pieces.push(Piece::Shapes(start..cut));
                start = cut;
            }
            for (at, rows) in part.pours {
                let rows = Arc::new(rows);
                pieces.extend((0..=rows.first.len()).map(|i| Piece::Band(at, rows.clone(), i)));
            }
        }
        if start < (objects, 0) {
            pieces.push(Piece::Shapes(start..(objects, 0)));
        }
        Ok((Self::around(lo, hi), pieces))
    }

    fn around(lo: [f64; 2], hi: [f64; 2]) -> Self {
        if !lo[0].is_finite() {
            return Self {
                origin: [0.; 2],
                unit: 1.,
            };
        }
        let origin = [0, 1].map(|j| ((hi[j] + lo[j]) * 0.5).round());
        // Both camera and vertex coordinates have headroom for signed subtraction.
        let unit = ((hi[0] - lo[0]).max(hi[1] - lo[1]) / 2e9).ceil().max(1.);
        Self { origin, unit }
    }

    fn pos(self, p: [f64; 2]) -> Pos {
        [0, 1].map(|j| round((p[j] - self.origin[j]) / self.unit))
    }
    fn row(self, [x0, x1, y]: [f64; 3]) -> [i32; 3] {
        let [a, y] = self.pos([x0, y]);
        [a, round((x1 - self.origin[0]) / self.unit), y]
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
impl<T> Stream<T> {
    fn bytes(&self) -> usize {
        self.data.len() * size_of::<T>()
    }
}
impl<T> Default for Stream<T> {
    fn default() -> Self {
        Self {
            data: Vec::new(),
            blocks: Vec::new(),
        }
    }
}

// Where an instance lies, as integers that order like its (truncated) f32
// center, and which one it is of which part of the stream.
#[derive(Clone, Copy)]
struct Key {
    center: [i32; 2],
    part: u32,
    at: u32,
}
impl Key {
    fn new(value: impl Instance, part: usize, at: usize) -> Self {
        let b = value.extent().0;
        let center = [0, 1].map(|j| {
            let bits = ((b[j] + b[j + 2]) as i64 as f32).to_bits() as i32;
            bits ^ ((bits >> 31) as u32 >> 1) as i32
        });
        let (part, at) = (part as u32, at as u32);
        Self { center, part, at }
    }
}

// Halves of more instances than this may go to another thread.
const ALONE: usize = 32 * BLOCK;

// Aligned median splits give spatial locality without building (or retaining)
// a tree. Moving small keys instead of instances and their bounds takes a
// quarter of the time.
struct Page<'a, T> {
    keys: &'a mut [Key],
    data: &'a mut [MaybeUninit<T>],
    blocks: &'a mut [MaybeUninit<Block>],
}

struct Sources<'a, T> {
    parts: &'a [Vec<T>],
    records: &'a [[u32; 2]],
    cancel: &'a AtomicBool,
}
impl<T> Clone for Sources<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Sources<'_, T> {}

impl<'a, T: Instance + Send + Sync> Page<'a, T> {
    fn split(self, i: usize) -> (Self, Self) {
        let (keys, more_keys) = self.keys.split_at_mut(i);
        let (data, more_data) = self.data.split_at_mut(i);
        let (blocks, more_blocks) = self.blocks.split_at_mut(i.div_ceil(BLOCK));
        (
            Self { keys, data, blocks },
            Self {
                keys: more_keys,
                data: more_data,
                blocks: more_blocks,
            },
        )
    }

    fn partition(
        mut self,
        mut axis: usize,
        from: Sources<'a, T>,
        jobs: &Jobs<'a>,
    ) -> Result<(), String> {
        while self.keys.len() > BLOCK {
            check(from.cancel)?;
            let i = self.keys.len().div_ceil(BLOCK) / 2 * BLOCK;
            self.keys
                .select_nth_unstable_by_key(i, |key| key.center[axis]);
            axis = 1 - axis;
            let (left, right) = self.split(i);
            if right.keys.len() > ALONE {
                jobs.push(right.keys.len(), move |jobs| {
                    right.partition(axis, from, jobs)
                });
            } else {
                right.partition(axis, from, jobs)?;
            }
            self = left;
        }
        self.finish(from)
    }

    // One block of instances in their final order.
    fn finish(self, from: Sources<'a, T>) -> Result<(), String> {
        let mut bounds = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        let mut ids = [u32::MAX, 0];
        let mut nets = 0u64;
        for (place, key) in self.data.iter_mut().zip(self.keys) {
            let value = from.parts[key.part as usize][key.at as usize];
            place.write(value);
            let (a, id) = value.extent();
            for j in 0..2 {
                bounds[j] = bounds[j].min(a[j]);
                bounds[j + 2] = bounds[j + 2].max(a[j + 2]);
            }
            ids = [ids[0].min(id), ids[1].max(id)];
            nets |= 1u64 << (from.records[id as usize][0] & 63);
        }
        self.blocks[0].write(Block { bounds, ids, nets });
        Ok(())
    }
}

// All parts of one stream, and room for the result.
struct Merge<T> {
    parts: Vec<Vec<T>>,
    keys: Vec<Key>,
    data: Vec<T>,
    blocks: Vec<Block>,
}

impl<T> Default for Merge<T> {
    fn default() -> Self {
        Self {
            parts: Vec::new(),
            keys: Vec::new(),
            data: Vec::new(),
            blocks: Vec::new(),
        }
    }
}

impl<T: Instance + Send + Sync> Merge<T> {
    fn add(&mut self, part: Vec<T>) {
        if !part.is_empty() {
            self.parts.push(part);
        }
    }

    fn len(&self) -> usize {
        self.parts.iter().map(Vec::len).sum()
    }

    fn start<'a>(&'a mut self, records: &'a [[u32; 2]], cancel: &'a AtomicBool, jobs: &Jobs<'a>) {
        let n = self.len();
        if n == 0 {
            return;
        }
        let Self {
            parts,
            keys,
            data,
            blocks,
        } = self;
        let from = Sources {
            parts,
            records,
            cancel,
        };
        jobs.push(n, move |jobs| {
            keys.reserve_exact(n);
            for (i, part) in from.parts.iter().enumerate() {
                check(cancel)?;
                keys.extend(part.iter().enumerate().map(|(j, &v)| Key::new(v, i, j)));
            }
            data.reserve_exact(n);
            blocks.reserve_exact(n.div_ceil(BLOCK));
            let mut rest = Page {
                keys,
                data: &mut data.spare_capacity_mut()[..n],
                blocks: &mut blocks.spare_capacity_mut()[..n.div_ceil(BLOCK)],
            };
            while rest.keys.len() > PAGE {
                let (page, more) = rest.split(PAGE);
                rest = more;
                jobs.push(PAGE, move |jobs| page.partition(0, from, jobs));
            }
            rest.partition(0, from, jobs)
        });
    }

    /// # Safety
    /// Every job that descends from `start` must have returned `Ok`.
    unsafe fn finish(mut self) -> Stream<T> {
        let n = self.len();
        // Pages cover all of the room, and each of their blocks was written.
        self.data.set_len(n);
        self.blocks.set_len(n.div_ceil(BLOCK));
        Stream {
            data: self.data,
            blocks: self.blocks,
        }
    }
}

#[derive(Default)]
struct Merges {
    fills: Merge<Strip>,
    rects: Merge<Rectangle>,
    lines: Merge<Stroke>,
    arcs: Merge<Sector>,
    drills: Merge<Stroke>,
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

// Number the distinct sets of layers and kinds. Neighbours mostly agree.
// The second list holds layers without a ring, where only a drill shows.
type Group<'a> = (Kind, &'a [usize], &'a [usize]);
#[derive(Default)]
struct Groups<'a> {
    numbers: HashMap<(u32, &'a [usize], &'a [usize]), usize>,
    last: Option<(Group<'a>, usize)>,
    all: Vec<Group<'a>>,
}
impl<'a> Groups<'a> {
    fn number(&mut self, group: Group<'a>) -> usize {
        if let Some((_, number)) = self.last.filter(|&(last, _)| last == group) {
            return number;
        }
        let all = &mut self.all;
        let number = *self
            .numbers
            .entry((group.0 as u32, group.1, group.2))
            .or_insert_with(|| {
                all.push(group);
                all.len() - 1
            });
        self.last = Some((group, number));
        number
    }
}

enum Pour {
    Whole,
    Repaired,
    Missing,
}

impl Space {
    fn strip(self, id: u32) -> impl Fn([f64; 3], [f64; 3]) -> Strip {
        move |a, b| Strip {
            top: self.row(a),
            bottom: self.row(b),
            id,
        }
    }
}

fn pour(
    space: Space,
    points: &[Pt],
    id: u32,
    cancel: &AtomicBool,
    out: &mut Vec<Strip>,
) -> Result<Pour, String> {
    let checkpoint = out.len();
    let strip = space.strip(id);
    if fill::triangulate(points, cancel, |a, b| out.push(strip(a, b)))? {
        return Ok(Pour::Whole);
    }
    out.truncate(checkpoint);
    Ok(repair(space, points, id, out))
}

fn repair(space: Space, points: &[Pt], id: u32, out: &mut Vec<Strip>) -> Pour {
    let strip = space.strip(id);
    if fill::crossing_fill(points, |a, b| out.push(strip(a, b))) {
        Pour::Repaired
    } else {
        Pour::Missing
    }
}

// The tessellation of one piece of the board, with buckets of its own.
struct Part<'a> {
    records: Vec<[u32; 2]>, // of the objects that start here
    groups: Vec<Group<'a>>,
    buckets: Vec<Bucket>,
    pours: Vec<(usize, usize, Cut)>, // left out of a bucket, at this strip
    missing: usize,
    repaired: usize,
    bad_arcs: usize,
    unknown: bool,
}

impl<'a> Part<'a> {
    fn build(
        board: &'a Board,
        space: Space,
        piece: Range<Cut>,
        large: &HashSet<Cut>,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let mut records = Vec::with_capacity(piece.end.0 - piece.start.0 + 1);
        let mut groups = Groups::default();
        let mut buckets = Vec::new();
        let mut pours = Vec::new();
        let (mut missing, mut repaired, mut bad_arcs, mut unknown) = (0, 0, 0, false);
        for index in piece.start.0..board.objects.len().min(piece.end.0 + 1) {
            let obj = &board.objects[index];
            let first = if index == piece.start.0 {
                piece.start.1
            } else {
                0
            };
            let end = if index == piece.end.0 {
                piece.end.1
            } else {
                obj.shapes.len()
            };
            if index == piece.end.0 && end == 0 {
                break;
            }
            let id = index as u32;
            if obj.layers.is_empty() || obj.layers.iter().any(|&l| l >= board.layers.len()) {
                return Err(format!(
                    "PCB object {} has an invalid layer assignment",
                    index
                ));
            }
            let kind = obj.kind as u32;
            let group = groups.number((obj.kind, &obj.layers, obj.bare()));
            if group > (u32::MAX >> 3) as usize || obj.net >= u32::MAX as usize {
                return Err("PCB exceeds renderer layer or net limits".into());
            }
            if group == buckets.len() {
                let mut bucket = Bucket::new(&obj.layers, obj.kind);
                bucket.bare = obj.bare().to_vec();
                buckets.push(bucket);
            }
            let batch = &mut buckets[group];
            if first == 0 {
                records.push([obj.net as u32, (group as u32) << 3 | kind]);
                if let Some((a, b, diameter)) = obj.drill {
                    let mut hole = space.stroke(a, b, diameter, id);
                    if !obj.plated() {
                        hole.radius = -hole.radius; // drawn with a rim, see board.wgsl
                    }
                    batch.drills.data.push(hole);
                }
            }
            for (i, shape) in obj.shapes[first..end].iter().enumerate() {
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
                        let at = (index, first + i);
                        if large.contains(&at) {
                            pours.push((group, out.len(), at));
                            continue;
                        }
                        match pour(space, points, id, cancel, out)? {
                            Pour::Whole => (),
                            Pour::Repaired => repaired += 1,
                            Pour::Missing => missing += 1,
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
        Ok(Self {
            records,
            groups: groups.all,
            buckets,
            pours,
            missing,
            repaired,
            bad_arcs,
            unknown,
        })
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
        Self::build_on(parallel::threads(usize::MAX, 1), board, cancel)
    }

    /// The same on any number of threads.
    pub(in super::super) fn build_on(
        threads: usize,
        board: &Board,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        check(cancel)?;
        if board.objects.len() >= u32::MAX as usize || board.nets.len() >= u32::MAX as usize {
            return Err("PCB exceeds 32-bit object or net index space".into());
        }
        let (space, pieces) = Space::new(threads, board, cancel)?;
        let mut warnings = Vec::new();
        if space.unit > 1. {
            warnings.push(format!(
                "Large PCB extent: display coordinates rounded to {} nm",
                space.unit
            ));
        }
        let threads = threads.min(pieces.len()).max(1);
        let large: HashSet<_> = pieces
            .iter()
            .filter_map(|piece| match piece {
                Piece::Band(at, ..) => Some(*at),
                _ => None,
            })
            .collect();
        let polygon = |(object, shape): Cut| match &board.objects[object].shapes[shape] {
            Shape::Polygon(points) => &points[..],
            _ => &[],
        };
        // Large polygons are at the end of most files. Begin with them.
        let size = |piece: &Piece| matches!(piece, Piece::Band(..)) as usize;
        let done = parallel::map(threads, pieces, size, cancel, |piece| {
            Ok(match piece {
                Piece::Shapes(range) => Ok(Part::build(board, space, range, &large, cancel)?),
                Piece::Band(at, rows, i) => {
                    let strip = space.strip(at.0 as u32);
                    Err((at, fill::band(polygon(at), &rows, i, cancel, strip)?))
                }
            })
        })?;
        let mut parts = Vec::with_capacity(done.len());
        let mut bands: HashMap<Cut, Vec<_>> = HashMap::new();
        for done in done {
            match done {
                Ok(part) => parts.push(part),
                Err((at, band)) => bands.entry(at).or_default().push(band),
            }
        }

        let mut groups = Groups::default();
        let mut merges: Vec<Merges> = Vec::new();
        let (mut missing, mut repaired, mut bad_arcs, mut unknown) = (0, 0, 0, false);
        let mut records = Vec::with_capacity(board.objects.len());
        for part in &mut parts {
            let mut numbers = Vec::with_capacity(part.groups.len());
            for (i, (&group, b)) in part.groups.iter().zip(&mut part.buckets).enumerate() {
                let number = groups.number(group);
                if number == merges.len() {
                    merges.push(Merges::default());
                }
                let merge = &mut merges[number];
                let mut fills = std::mem::take(&mut b.fills.data);
                let mut start = 0;
                for &(_, end, at) in part.pours.iter().filter(|p| p.0 == i) {
                    let rest = fills.split_off(end - start);
                    merge.fills.add(std::mem::replace(&mut fills, rest));
                    start = end;
                    let id = at.0 as u32;
                    let bands = bands.remove(&at).unwrap_or_default();
                    let mut strips = Vec::new();
                    let result = match fill::join(bands, space.strip(id)) {
                        Some((bands, true)) => {
                            bands.into_iter().for_each(|b| merge.fills.add(b));
                            Pour::Whole
                        }
                        Some((_, false)) => repair(space, polygon(at), id, &mut strips),
                        None => pour(space, polygon(at), id, cancel, &mut strips)?,
                    };
                    match result {
                        Pour::Whole => (),
                        Pour::Repaired => repaired += 1,
                        Pour::Missing => missing += 1,
                    }
                    merge.fills.add(strips);
                }
                merge.fills.add(fills);
                merge.rects.add(std::mem::take(&mut b.rects.data));
                merge.lines.add(std::mem::take(&mut b.lines.data));
                merge.arcs.add(std::mem::take(&mut b.arcs.data));
                merge.drills.add(std::mem::take(&mut b.drills.data));
                numbers.push(number as u32);
            }
            records.extend(
                part.records
                    .iter()
                    .map(|&[net, r]| [net, numbers[(r >> 3) as usize] << 3 | r & 7]),
            );
            missing += part.missing;
            repaired += part.repaired;
            bad_arcs += part.bad_arcs;
            unknown |= part.unknown;
        }
        drop(parts);
        if merges.len() > (u32::MAX >> 3) as usize {
            return Err("PCB exceeds renderer layer or net limits".into());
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
        let jobs = Jobs::new();
        for m in &mut merges {
            m.fills.start(&records, cancel, &jobs);
            m.rects.start(&records, cancel, &jobs);
            m.lines.start(&records, cancel, &jobs);
            m.arcs.start(&records, cancel, &jobs);
            m.drills.start(&records, cancel, &jobs);
        }
        jobs.run(threads, cancel)?;
        let mut bytes = records.len() * size_of::<[u32; 2]>();
        let mut buckets = Vec::with_capacity(merges.len());
        for ((kind, layers, bare), m) in groups.all.into_iter().zip(merges) {
            let mut b = Bucket::new(layers, kind);
            b.bare = bare.to_vec();
            // SAFETY: all jobs succeeded.
            unsafe {
                b.fills = m.fills.finish();
                b.rects = m.rects.finish();
                b.lines = m.lines.finish();
                b.arcs = m.arcs.finish();
                b.drills = m.drills.finish();
            }
            bytes += b.fills.bytes() + b.rects.bytes() + b.lines.bytes();
            bytes += b.arcs.bytes() + b.drills.bytes();
            buckets.push(b);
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
