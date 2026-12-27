//! Narrow phase in board nanometres. Ordinary tracks, vias and pads need
//! only their object box; keep a second level only for complex geometry.
use super::tree::{include, overlaps, span, Tree, EMPTY, LEAF};
use super::{check, font, AtomicBool, Bounds, Object, Pt, Shape};
use std::{collections::HashMap, f64::consts::TAU};

type Capsule = (Pt, Pt, i64);

fn stroke_bounds((a, b, width): Capsule) -> Bounds {
    span(a, b, width / 2 + width % 2)
}

fn delta(p: Pt, origin: Pt) -> [f64; 2] {
    [
        p[0] as f64 - origin[0] as f64,
        p[1] as f64 - origin[1] as f64,
    ]
}

fn cross(a: Pt, b: Pt, p: Pt) -> i128 {
    let [x, y] = a.map(i128::from);
    (b[0] as i128 - x) * (p[1] as i128 - y) - (b[1] as i128 - y) * (p[0] as i128 - x)
}

fn point_distance(p: Pt, a: Pt) -> f64 {
    let [x, y] = delta(p, a);
    x.hypot(y)
}

pub(super) fn capsule(p: Pt, (a, b, width): Capsule) -> f64 {
    let [u, v] = delta(b, a);
    let [x, y] = delta(p, a);
    let projection = u * x + v * y;
    let len2 = u * u + v * v;
    let d = if projection <= 0. {
        x.hypot(y) // includes coincident endpoints
    } else if projection >= len2 {
        point_distance(p, b)
    } else {
        (cross(a, b, p) as f64).abs() / len2.sqrt()
    };
    d - width as f64 * 0.5
}

fn rotation(degrees: f64) -> (f64, f64) {
    match degrees.rem_euclid(360.) {
        0. => (0., 1.),
        90. => (1., 0.),
        180. => (0., -1.),
        270. => (-1., 0.),
        angle => angle.to_radians().sin_cos(),
    }
}

// A roundrect is the Minkowski sum of a smaller rectangle and a disk.
fn rect_bounds([x, y]: Pt, size: Pt, angle: f64, r: i64) -> Bounds {
    let (s, c) = rotation(angle);
    let [w, h] = size.map(|n| n as f64 * 0.5 - r as f64);
    let dx = (w * c.abs() + h * s.abs() + r as f64).ceil() as i64;
    let dy = (w * s.abs() + h * c.abs() + r as f64).ceil() as i64;
    [x - dx, y - dy, x + dx, y + dy]
}

fn rect_distance(p: Pt, center: Pt, size: Pt, angle: f64, r: i64) -> f64 {
    let (s, c) = rotation(angle);
    let [x, y] = delta(p, center);
    let [w, h] = size.map(|n| n as f64 * 0.5 - r as f64);
    // Inverse of the shader's [cos, -sin] local X axis (board Y down).
    let dx = (c * x - s * y).abs() - w;
    let dy = (s * x + c * y).abs() - h;
    dx.max(0.).hypot(dy.max(0.)) - r as f64
}

struct Arc {
    center: [f64; 2], // relative to start
    radius: f64,
    start: f64,
    sweep: f64,
}

impl Arc {
    fn through(a: Pt, m: Pt, b: Pt) -> Option<Self> {
        // Same directed sweep and degenerate-arc fallback as gpu/geometry.
        let det = 2. * cross(a, m, b) as f64;
        if det == 0. {
            return None;
        }
        let [u, v] = delta(m, a);
        let [w, h] = delta(b, a);
        let l = u * u + v * v;
        let k = w * w + h * h;
        let [x, y] = [(l * h - k * v) / det, (k * u - l * w) / det];
        let radius = x.hypot(y);
        let start = (-y).atan2(-x);
        let end = (h - y).atan2(w - x);
        let sign = det.signum();
        let sweep = ((end - start) * sign).rem_euclid(TAU) * sign;
        (radius > 0. && radius < 1e16 && sweep != 0.).then_some(Self {
            center: [x, y],
            radius,
            start,
            sweep,
        })
    }

    fn contains(&self, angle: f64) -> bool {
        ((angle - self.start) * self.sweep.signum()).rem_euclid(TAU) <= self.sweep.abs()
    }

    fn distance(&self, a: Pt, b: Pt, p: Pt) -> f64 {
        let [x, y] = delta(p, a);
        let [cx, cy] = self.center;
        if !self.contains((y - cy).atan2(x - cx)) {
            return point_distance(p, a).min(point_distance(p, b));
        }
        // Rationalize |length(p-center) - radius| for nearly straight arcs.
        (x * (x - 2. * cx) + y * (y - 2. * cy)).abs() / ((x - cx).hypot(y - cy) + self.radius)
    }
}

fn arc_bounds(a: Pt, m: Pt, b: Pt, width: i64) -> Bounds {
    let mut bounds = stroke_bounds((a, b, width));
    include(&mut bounds, stroke_bounds((m, m, width)));
    if let Some(arc) = Arc::through(a, m, b) {
        let outer = arc.radius + width as f64 * 0.5;
        for i in 0..4 {
            if arc.contains(i as f64 * TAU / 4.) {
                let axis = i % 2;
                let center = a[axis] as f64 + arc.center[axis];
                if i < 2 {
                    bounds[axis + 2] = bounds[axis + 2].max((center + outer).ceil() as i64);
                } else {
                    bounds[axis] = bounds[axis].min((center - outer).floor() as i64);
                }
            }
        }
    }
    bounds
}

// Reuse the actual single-line glyphs (including mirrored/multiline labels
// and fallback boxes), without keeping an additional CPU glyph stream.
fn text_strokes(
    shape: &Shape,
    width: i64,
    cancel: &AtomicBool,
    mut visit: impl FnMut(Capsule),
) -> Result<(), String> {
    let Shape::Text {
        at,
        size,
        angle,
        mirror,
        style,
        ref text,
    } = *shape
    else {
        unreachable!()
    };
    let width = if width > 0 {
        width
    } else {
        size[0].min(size[1]) / 8
    };
    if width <= 0 {
        return Ok(());
    }
    let round = |n: f64| n.round() as i64;
    font::strokes(at, size, angle, mirror, style, text, cancel, |a, b| {
        visit((a.map(round), b.map(round), width));
    })?;
    Ok(())
}

// Index runs of edges, not a box per vertex. A million-point pour costs
// about 1.4 MB, and neither its holes nor the point array are duplicated.
const RUN: usize = 32;
const SMALL: usize = 2 * RUN;

// A collinear path has no fill, even along its apparent edges. Check for
// non-collinearity rather than signed area: the GPU can repair bow ties.
fn has_area(points: &[Pt]) -> bool {
    points.len() >= 3
        && points[1..]
            .windows(2)
            .any(|e| cross(points[0], e[0], e[1]) != 0)
}

fn zero_width(shape: &Shape) -> bool {
    match *shape {
        Shape::Stroke(_, _, w) | Shape::Arc(_, _, _, w) => w <= 0,
        Shape::Rect { size, .. } => size[0] <= 0 || size[1] <= 0,
        _ => false,
    }
}

#[derive(Default)]
pub(super) struct Details {
    shapes: HashMap<usize, Tree>,
    contours: HashMap<(usize, usize), Tree>,
}

impl Details {
    pub fn add(&mut self, id: usize, obj: &Object, cancel: &AtomicBool) -> Result<Bounds, String> {
        let mut bounds = obj.drill.map_or(EMPTY, stroke_bounds);
        let mut boxes = (obj.shapes.len() > LEAF).then(|| Vec::with_capacity(obj.shapes.len()));
        for (j, shape) in obj.shapes.iter().enumerate() {
            check(cancel)?;
            let b = match *shape {
                _ if zero_width(shape) => EMPTY,
                Shape::Stroke(a, b, w) => stroke_bounds((a, b, w)),
                Shape::Arc(a, m, b, w) => arc_bounds(a, m, b, w),
                Shape::Rect {
                    center,
                    size,
                    angle,
                    radius,
                } => rect_bounds(center, size, angle, radius),
                Shape::Text { .. } => {
                    let mut b = EMPTY;
                    text_strokes(shape, obj.width, cancel, |stroke| {
                        include(&mut b, stroke_bounds(stroke))
                    })?;
                    b
                }
                Shape::Polygon(ref points) => self.polygon((id, j), points, cancel)?,
            };
            include(&mut bounds, b);
            if let Some(boxes) = &mut boxes {
                boxes.push(b);
            }
        }
        if let Some(boxes) = boxes {
            self.shapes.insert(id, Tree::build(boxes, cancel)?);
        }
        Ok(bounds)
    }

    /// Take over the objects of another part of the board.
    pub fn append(&mut self, other: Self) {
        self.shapes.extend(other.shapes);
        self.contours.extend(other.contours);
    }

    fn polygon(
        &mut self,
        key: (usize, usize),
        points: &[Pt],
        cancel: &AtomicBool,
    ) -> Result<Bounds, String> {
        if !has_area(points) {
            return Ok(EMPTY);
        }
        let mut bounds = EMPTY;
        let mut blocks = if points.len() > SMALL {
            Vec::with_capacity(points.len().div_ceil(RUN))
        } else {
            Vec::new()
        };
        for (i, block) in points.chunks(RUN).enumerate() {
            check(cancel)?;
            let mut b = EMPTY;
            for &p in block {
                include(&mut b, span(p, p, 0));
            }
            // Each block owns the outgoing edge of its final vertex too.
            let next = points.get((i + 1) * RUN).unwrap_or(&points[0]);
            include(&mut b, span(*next, *next, 0));
            include(&mut bounds, b);
            if points.len() > SMALL {
                blocks.push(b);
            }
        }
        if !blocks.is_empty() {
            self.contours.insert(key, Tree::build(blocks, cancel)?);
        }
        Ok(bounds)
    }

    pub fn distance(&self, id: usize, obj: &Object, p: Pt, window: Bounds) -> f64 {
        let mut best = f64::INFINITY;
        let mut test = |j: usize| {
            if best <= 0. {
                return;
            }
            let shape = &obj.shapes[j];
            let d = match *shape {
                _ if zero_width(shape) => return,
                Shape::Stroke(a, b, w) => capsule(p, (a, b, w)),
                Shape::Arc(a, m, b, w) => match Arc::through(a, m, b) {
                    Some(arc) => arc.distance(a, b, p) - w as f64 * 0.5,
                    None => capsule(p, (a, m, w)).min(capsule(p, (m, b, w))),
                },
                Shape::Rect {
                    center,
                    size,
                    angle,
                    radius,
                } => rect_distance(p, center, size, angle, radius),
                Shape::Text { .. } => {
                    let mut d = f64::INFINITY;
                    text_strokes(shape, obj.width, &AtomicBool::new(false), |s| {
                        d = d.min(capsule(p, s))
                    })
                    .expect("text picking cannot be cancelled");
                    d
                }
                Shape::Polygon(ref points) => {
                    let tree = if points.len() > SMALL {
                        let Some(tree) = self.contours.get(&(id, j)) else {
                            return;
                        };
                        Some(tree)
                    } else if has_area(points) {
                        None
                    } else {
                        return;
                    };
                    polygon_distance(p, window, points, tree)
                }
            };
            best = best.min(d);
        };
        if obj.shapes.len() > LEAF {
            self.shapes[&id].visit(window, test);
        } else {
            for j in 0..obj.shapes.len() {
                test(j);
            }
        }
        best.max(0.)
    }
}

fn edges(points: &[Pt], tree: Option<&Tree>, query: Bounds, mut visit: impl FnMut(Pt, Pt)) {
    let mut run = |start: usize, end: usize| {
        for i in start..end {
            visit(points[i], *points.get(i + 1).unwrap_or(&points[0]));
        }
    };
    if let Some(tree) = tree {
        tree.visit(query, |i| run(i * RUN, ((i + 1) * RUN).min(points.len())));
    } else {
        run(0, points.len());
    }
}

fn polygon_distance(p: Pt, window: Bounds, points: &[Pt], tree: Option<&Tree>) -> f64 {
    let [x, y] = p;
    let mut inside = false;
    // Half-open Y intervals count vertices once. The even-odd rule cancels
    // both traversals of a fracture without depending on contour winding.
    edges(points, tree, [x, y, i64::MAX, y], |a, b| {
        if (a[1] > y) != (b[1] > y) {
            let side = cross(a, b, p);
            if (b[1] > a[1] && side > 0) || (b[1] < a[1] && side < 0) {
                inside = !inside;
            }
        }
    });
    if inside {
        return 0.;
    }
    // Outside or in a hole, apply the cursor tolerance only to actual
    // boundaries, not to a doubled bridge leading to a nested island.
    let mut near = Vec::new();
    edges(points, tree, window, |a, b| {
        if a != b && overlaps(window, span(a, b, 0)) {
            near.push((a.min(b), a.max(b)));
        }
    });
    near.sort_unstable();
    near.chunk_by(|a, b| a == b)
        .filter(|edges| edges.len() % 2 == 1)
        .map(|edges| capsule(p, (edges[0].0, edges[0].1, 0)))
        .fold(f64::INFINITY, f64::min)
}
