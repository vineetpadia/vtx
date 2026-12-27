//! Removal of unused annular rings. KiCad stores the option and the layers
//! where a zone connects, not the result. A ring otherwise stays only where a
//! track, arc, pad or via of that layer reaches the *hole*: copper that ends
//! on the ring alone does not count, nor do drawings. Derived from KiCad's
//! plots; nets are not compared there either.
use super::super::{Fill, Object};
use super::{geometry::circle_through, AtomicBool, Board, Kind, Ordering, Pt, Shape, Transform};
use std::{collections::HashMap, sync::Arc};

/// Marks a contact whose file does not say where zones connect.
pub(super) const UNKNOWN_ZONES: usize = usize::MAX;

struct Hole {
    object: usize,
    drill: (Pt, Pt, i64),
    bare: Vec<usize>, // layers without a connection so far
}

// Holes in a grid by one end of their axis. A track visits few cells.
const CELL: i64 = 2_000_000;
struct Grid {
    cells: HashMap<[i64; 2], Vec<usize>>,
    reach: i64, // from that point to the far side of the longest slot
    count: usize,
}

impl Grid {
    fn new(holes: &[Hole]) -> Self {
        let mut grid = Self {
            cells: HashMap::new(),
            reach: 0,
            count: holes.len(),
        };
        for (i, hole) in holes.iter().enumerate() {
            let (a, b, d) = hole.drill;
            let length = (a[0] - b[0]).abs().max((a[1] - b[1]).abs());
            grid.reach = grid.reach.max(length + d / 2 + 1);
            let key = a.map(|v| v.div_euclid(CELL));
            grid.cells.entry(key).or_default().push(i);
        }
        grid
    }

    fn near(&self, [l, t, r, b]: [i64; 4], mut visit: impl FnMut(usize)) {
        let lo = [l, t].map(|v| (v - self.reach).div_euclid(CELL));
        let hi = [r, b].map(|v| (v + self.reach).div_euclid(CELL));
        let area = (hi[0] - lo[0] + 1).saturating_mul(hi[1] - lo[1] + 1);
        if area > self.cells.len() as i64 {
            (0..self.count).for_each(visit);
            return;
        }
        for x in lo[0]..=hi[0] {
            for y in lo[1]..=hi[1] {
                for &i in self.cells.get(&[x, y]).into_iter().flatten() {
                    visit(i);
                }
            }
        }
    }
}

pub(super) fn remove_unused(board: &mut Board, cancel: &AtomicBool) {
    let mut holes: Vec<Hole> = Vec::new();
    let mut wanted = vec![false; board.layers.len()];
    let mut unknown = false;
    for (object, o) in board.objects.iter().enumerate() {
        // Variants of one padstack share the contact, and with it the answer.
        if o.secondary || o.bare().is_empty() || !o.plated() {
            continue;
        }
        for &l in o.bare() {
            match wanted.get_mut(l) {
                Some(flag) => *flag = true,
                None => unknown = true,
            }
        }
        holes.push(Hole {
            object,
            drill: o.drill.unwrap_or_default(),
            bare: o.bare().to_vec(),
        });
    }
    if holes.is_empty() {
        return;
    }
    let grid = Grid::new(&holes);
    let mut kept = false;
    for (id, o) in board.objects.iter().enumerate() {
        if id & 0xff == 0 && cancel.load(Ordering::Relaxed) {
            return;
        }
        let zone = o.kind == Kind::Zone && o.fill == Fill::Stored;
        if !(zone && unknown || matches!(o.kind, Kind::Track | Kind::Pad | Kind::Via))
            || !o.layers.iter().any(|&l| wanted[l])
        {
            continue;
        }
        // Where the other ring may be missing as well, only its hole is sure
        // to be there.
        let bore = o.drill.filter(|_| !o.bare().is_empty());
        let bore = bore.map(|(a, b, d)| Shape::Stroke(a, b, d));
        let shapes = o.shapes.iter().map(|s| (s, false));
        for (shape, bore) in shapes.chain(bore.iter().map(|s| (s, true))) {
            let Some(bounds) = extent(shape) else {
                continue;
            };
            grid.near(bounds, |i| {
                let hole = &mut holes[i];
                let here = |l: &usize| o.layers.contains(l) && o.bare().contains(l) == bore;
                if !hole.bare.iter().any(here) || shared(&board.objects[hole.object], o) {
                    return;
                }
                if zone {
                    // Do not guess from the fill's shape; rather show a ring
                    // that is not there than the opposite.
                    let inside = (0..2).all(|j| {
                        (bounds[j]..=bounds[j + 2]).contains(&hole.drill.0[j])
                    });
                    let known = hole.bare.last() != Some(&UNKNOWN_ZONES);
                    if known || !inside || board.objects[hole.object].net != o.net {
                        return;
                    }
                    kept = true;
                } else if !touches(shape, hole.drill) {
                    return;
                }
                hole.bare.retain(|l| !here(l));
            });
        }
    }
    for mut hole in holes {
        hole.bare.retain(|&l| l != UNKNOWN_ZONES);
        let Some(old) = board.objects[hole.object].contact.clone() else {
            continue;
        };
        if old.bare == hole.bare {
            continue;
        }
        let mut contact = (*old).clone();
        contact.bare = hole.bare;
        let contact = Arc::new(contact);
        for o in &mut board.objects[hole.object..] {
            match &mut o.contact {
                Some(c) if Arc::ptr_eq(c, &old) => *c = contact.clone(),
                _ => break,
            }
        }
    }
    if kept {
        let text = "Unused annular rings kept within zones; zone connections are not stored";
        board.warnings.push(text.into());
    }
}

fn shared(a: &Object, b: &Object) -> bool {
    matches!((&a.contact, &b.contact), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
}

fn extent(shape: &Shape) -> Option<[i64; 4]> {
    let around = |points: &[Pt], pad: i64| {
        let mut b = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for p in points {
            for j in 0..2 {
                b[j] = b[j].min(p[j] - pad);
                b[j + 2] = b[j + 2].max(p[j] + pad);
            }
        }
        b
    };
    Some(match *shape {
        Shape::Stroke(a, b, w) => around(&[a, b], w / 2 + 1),
        Shape::Arc(a, m, b, w) => {
            // Within the sagitta of its chord, or the circle if it is longer.
            let rise = circle_through(a, m, b).map_or(0., |(_, r, _, sweep)| {
                r * (1. - (sweep / 2.).cos()).max(0.)
            });
            around(&[a, m, b], w / 2 + 1 + rise as i64)
        }
        Shape::Rect { center, size, .. } => {
            around(&[center], ((size[0] as f64).hypot(size[1] as f64) / 2.) as i64 + 1)
        }
        Shape::Polygon(ref points) => around(points, 1),
        Shape::Text { .. } => return None,
    })
}

/// Whether copper overlaps a round or slotted hole. Merely touching is not
/// enough.
fn touches(shape: &Shape, (a, b, d): (Pt, Pt, i64)) -> bool {
    let r = d as f64 / 2.;
    match *shape {
        Shape::Stroke(p, q, w) => between([p, q], [a, b]) < r + w as f64 / 2.,
        Shape::Arc(p, m, q, w) => {
            let reach = r + w as f64 / 2.;
            let Some((center, radius, start, sweep)) = circle_through(p, m, q) else {
                return between([p, q], [a, b]) < reach;
            };
            // Chords are within a tenth of a percent of the sagitta.
            let n = (sweep.abs() * 10.).ceil().max(1.) as usize;
            let at = |i: usize| {
                let (s, c) = (start + sweep * i as f64 / n as f64).sin_cos();
                [center[0] + radius * c, center[1] + radius * s].map(|v| v.round() as i64)
            };
            if a == b {
                let [x, y] = [a[0] as f64 - center[0], a[1] as f64 - center[1]];
                let turn = ((y.atan2(x) - start) * sweep.signum()).rem_euclid(std::f64::consts::TAU);
                let d = if turn <= sweep.abs() {
                    (x.hypot(y) - radius).abs()
                } else {
                    between([p, p], [a, a]).min(between([q, q], [a, a]))
                };
                return d < reach;
            }
            (0..n).any(|i| between([at(i), at(i + 1)], [a, b]) < reach)
        }
        Shape::Rect {
            center,
            size,
            angle,
            radius,
        } => {
            let xf = Transform::new(center, angle);
            let [w, h] = size.map(|v| v / 2 - radius);
            let corners = [[-w, -h], [w, -h], [w, h], [-w, h]].map(|p| xf.apply(p));
            covers(&corners, [a, b], r + radius as f64)
        }
        Shape::Polygon(ref points) => covers(points, [a, b], r),
        Shape::Text { .. } => false,
    }
}

fn covers(points: &[Pt], axis: [Pt; 2], reach: f64) -> bool {
    let [x, y] = axis[0].map(|v| v as f64);
    let mut inside = false;
    for (i, &p) in points.iter().enumerate() {
        let q = points[(i + 1) % points.len()];
        if between([p, q], axis) < reach {
            return true;
        }
        if (p[1] as f64 > y) != (q[1] as f64 > y) {
            let t = (y - p[1] as f64) / (q[1] - p[1]) as f64;
            inside ^= x < p[0] as f64 + (q[0] - p[0]) as f64 * t;
        }
    }
    inside
}

/// Distance between two segments.
fn between(s: [Pt; 2], t: [Pt; 2]) -> f64 {
    let side = |[a, b]: [Pt; 2], p| super::geometry::cross(a, b, p).signum();
    if side(s, t[0]) * side(s, t[1]) < 0 && side(t, s[0]) * side(t, s[1]) < 0 {
        return 0.;
    }
    let point = |p: Pt, [a, b]: [Pt; 2]| {
        let [u, v] = [0, 1].map(|j| (b[j] - a[j]) as f64);
        let [x, y] = [0, 1].map(|j| (p[j] - a[j]) as f64);
        let length = u * u + v * v;
        let k = if length > 0. {
            ((x * u + y * v) / length).clamp(0., 1.)
        } else {
            0.
        };
        (x - k * u).hypot(y - k * v)
    };
    point(s[0], t)
        .min(point(s[1], t))
        .min(point(t[0], s))
        .min(point(t[1], s))
}
