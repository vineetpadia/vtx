//! Solder mask and paste openings: copper outlines grown or shrunk by the
//! clearances of the pad, its footprint or the board, in that order.
use super::{geometry::stroke_path, stroke::Ratios, Expr, Fields, Pt, Shape};
use i_overlay::{
    core::fill_rule::FillRule,
    float::simplify::SimplifyShape,
    mesh::{
        outline::offset::OutlineOffset,
        style::{LineJoin, OutlineStyle},
    },
};
use std::f64::consts::TAU;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Margins {
    pub mask: i64,
    pub paste: i64,
    pub ratio: f64, // of the pad size, added to `paste` on each side
}

impl Margins {
    /// Each value falls back on its own: a pad may override only the ratio.
    pub fn read(self, f: Fields<'_, '_>) -> Self {
        let nm = |keys: &[&str], old| keys.iter().find_map(|k| f.get(k).nm()).unwrap_or(old);
        Self {
            mask: nm(&["solder_mask_margin", "pad_to_mask_clearance"], self.mask),
            paste: nm(
                &["solder_paste_margin", "pad_to_paste_clearance"],
                self.paste,
            ),
            ratio: [
                "solder_paste_margin_ratio",
                "solder_paste_ratio",
                "pad_to_paste_clearance_ratio",
            ]
            .iter()
            .find_map(|k| f.get(k).number())
            .unwrap_or(self.ratio)
            .clamp(-10., 10.),
        }
    }
}

/// Board-wide defaults of (setup ...), needed to decode single items.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Setup {
    pub margins: Margins,
    pub open: [bool; 2], // vias without solder mask cover, front and back
    pub dashes: Ratios,
}
impl Setup {
    pub fn read(setup: Expr<'_>) -> Self {
        let fields: Vec<_> = setup.entries().collect();
        let f = Fields(&fields);
        let plot = f.get("pcbplotparams");
        let open = if f.get("tenting").present() {
            tenting(f.get("tenting")).map(|side| side != Some(true))
        } else {
            // Before KiCad 9 this was a plot option, off by default.
            [matches!(plot.field("viasonmask").first(), "yes" | "true"); 2]
        };
        Self {
            margins: Margins::default().read(f),
            open,
            dashes: Ratios::read(plot),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Margin {
    None,
    Mask(i64),
    Paste(i64, f64),
}
impl Margin {
    /// Growth per side in X and Y for a pad of this size.
    pub fn of(self, size: Pt) -> Pt {
        match self {
            Margin::None => [0; 2],
            // KiCad never shrinks a mask by more than half the (anchor) size.
            Margin::Mask(m) => [m.max(-size[0].min(size[1]) / 2); 2],
            Margin::Paste(m, ratio) => size.map(|v| m + (v as f64 * ratio).round() as i64),
        }
    }
}

/// `(tenting front back)`, `(tenting none)` or `(tenting (front yes) (back none))`.
/// A side that is not mentioned, or set to "none", is inherited.
pub(super) fn tenting(field: Expr<'_>) -> [Option<bool>; 2] {
    let mut sides = [None; 2];
    for e in field.entries() {
        let (side, value) = if e.present() {
            (e.key, e.first())
        } else {
            (e.first(), "yes")
        };
        let value = match value {
            "yes" | "true" => Some(true),
            "no" | "false" => Some(false),
            _ => None,
        };
        match side {
            "front" => sides[0] = value,
            "back" => sides[1] = value,
            _ => (),
        }
    }
    sides
}

/// Minkowski sum with a disk. Exact for every primitive, and therefore for
/// their union as well.
pub(super) fn grow(shapes: &mut Vec<Shape>, d: i64) {
    let mut edges = Vec::new();
    for shape in shapes.iter_mut() {
        match shape {
            Shape::Stroke(_, _, w) | Shape::Arc(_, _, _, w) => *w += 2 * d,
            Shape::Rect { size, radius, .. } => {
                *size = size.map(|v| v + 2 * d);
                *radius += d;
            }
            Shape::Polygon(points) => stroke_path(&mut edges, points, 2 * d),
            Shape::Text { .. } => (),
        }
    }
    shapes.append(&mut edges);
}

/// Offset a convex polygon of either orientation. A positive distance rounds
/// the corners; a negative one can leave nothing.
pub(super) fn offset_convex(points: &[Pt], d: i64) -> Vec<Pt> {
    let mut path: Vec<[f64; 2]> = Vec::with_capacity(points.len());
    for &p in points {
        let p = p.map(|v| v as f64);
        if path.last() != Some(&p) && path.first() != Some(&p) {
            path.push(p);
        }
    }
    let n = path.len();
    if n < 3 {
        return Vec::new();
    }
    if area(&path) < 0. {
        path.reverse();
    }
    let d = d as f64;
    let normal = |i: usize| {
        let ([a, b], [c, e]) = (path[i % n], path[(i + 1) % n]);
        let length = (c - a).hypot(e - b);
        [(e - b) / length, (a - c) / length]
    };
    let round = |p: [f64; 2]| p.map(|v| v.round() as i64);
    if d >= 0. {
        let mut out = Vec::new();
        for i in 0..n {
            let ([x, y], [u, v]) = (normal(i + n - 1), normal(i));
            let turn = (x * v - y * u).atan2(x * u + y * v).max(0.);
            let steps = (turn * (d / 8000.).sqrt()).ceil().clamp(1., 128.) as usize;
            for k in 0..=steps {
                let (s, c) = (turn * k as f64 / steps as f64).sin_cos();
                let [px, py] = path[i];
                out.push(round([px + d * (x * c - y * s), py + d * (y * c + x * s)]));
            }
        }
        out.dedup();
        return out;
    }
    // Clip by every edge moved inwards. Edges can vanish along the way.
    let mut region = path.clone();
    for i in 0..n {
        let [u, v] = normal(i);
        let limit = path[i][0] * u + path[i][1] * v + d;
        let old = std::mem::take(&mut region);
        for (j, &a) in old.iter().enumerate() {
            let b = old[(j + 1) % old.len()];
            let [s, t] = [a, b].map(|p| p[0] * u + p[1] * v - limit);
            if s <= 0. {
                region.push(a);
            }
            if (s < 0. && t > 0.) || (s > 0. && t < 0.) {
                let k = s / (s - t);
                region.push([a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]);
            }
        }
    }
    let mut out: Vec<Pt> = region.into_iter().map(round).collect();
    out.dedup();
    if out.len() < 3 || area(&out.iter().map(|p| p.map(|v| v as f64)).collect::<Vec<_>>()) == 0. {
        out.clear();
    }
    out
}

fn area(p: &[[f64; 2]]) -> f64 {
    let [x, y] = p[0];
    p.windows(2)
        .map(|e| (e[0][0] - x) * (e[1][1] - y) - (e[1][0] - x) * (e[0][1] - y))
        .sum()
}

fn arc(out: &mut Outline, center: [f64; 2], r: f64, start: f64, sweep: f64) {
    let n = (sweep.abs() * (r / (8. * out.flatness)).sqrt())
        .ceil()
        .clamp(2., 256.) as usize;
    for i in 0..=n {
        let (s, c) = (start + sweep * i as f64 / n as f64).sin_cos();
        out.points.push([center[0] + r * c, center[1] + r * s]);
    }
}

struct Outline {
    points: Vec<[f64; 2]>,
    flatness: f64, // largest distance of an arc from its chords
}

fn contour(shape: &Shape, flatness: f64) -> Option<Vec<[f64; 2]>> {
    let mut out = Outline {
        points: Vec::new(),
        flatness,
    };
    let point = |p: Pt| p.map(|v| v as f64);
    match *shape {
        Shape::Stroke(a, b, w) => {
            let ([ax, ay], [bx, by]) = (point(a), point(b));
            let angle = (by - ay).atan2(bx - ax);
            let r = w as f64 / 2.;
            arc(&mut out, point(b), r, angle - TAU / 4., TAU / 2.);
            arc(&mut out, point(a), r, angle + TAU / 4., TAU / 2.);
        }
        Shape::Arc(a, m, b, w) => {
            let Some((center, r, start, sweep)) = super::geometry::circle_through(a, m, b) else {
                return contour(&Shape::Stroke(a, b, w), flatness);
            };
            let (h, end) = (w as f64 / 2., start + sweep);
            let half = sweep.signum() * TAU / 2.;
            arc(&mut out, center, r + h, start, sweep);
            arc(&mut out, point(b), h, end, half);
            if r > h {
                arc(&mut out, center, r - h, end, -sweep);
            } else {
                out.points.push(center);
            }
            arc(&mut out, point(a), h, start + half, half);
        }
        Shape::Rect {
            center,
            size,
            angle,
            radius,
        } => {
            let xf = super::Transform::new(center, angle);
            let [w, h] = size.map(|v| (v / 2 - radius) as f64);
            let r = radius as f64;
            for (i, &[x, y]) in [[w, h], [-w, h], [-w, -h], [w, -h]].iter().enumerate() {
                if radius > 0 {
                    arc(&mut out, [x, y], r, TAU / 4. * i as f64, TAU / 4.);
                } else {
                    out.points.push([x, y]);
                }
            }
            for p in &mut out.points {
                *p = point(xf.apply(p.map(|v| v.round() as i64)));
            }
        }
        Shape::Polygon(ref points) => out.points.extend(points.iter().map(|&p| point(p))),
        Shape::Text { .. } => return None,
    }
    // Overlapping outlines must not cancel in the nonzero union.
    if area(&out.points) < 0. {
        out.points.reverse();
    }
    Some(out.points)
}

/// Erode the *union* of the shapes: what is left between two overlapping
/// primitives depends on both, so shrinking each of them is not enough.
/// None if that would take too long.
pub(super) fn shrink(shapes: &[Shape], d: i64, budget: &mut usize) -> Option<Vec<Shape>> {
    let d = d as f64;
    let flatness = (d / 2000.).max(1000.);
    let contours: Vec<_> = shapes
        .iter()
        .filter_map(|shape| contour(shape, flatness))
        .collect();
    let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for p in contours.iter().flatten() {
        for j in 0..2 {
            lo[j] = lo[j].min(p[j]);
            hi[j] = hi[j].max(p[j]);
        }
    }
    // Slivers below a percent of the pad are gone for any manufacturer. The
    // offset edges also all meet in one place then, which is slow to resolve.
    let side = (hi[0] - lo[0]).min(hi[1] - lo[1]);
    if !(side - 2. * d > side * 0.01) {
        return Some(Vec::new());
    }
    let points = contours.iter().map(Vec::len).sum::<usize>();
    let effort = if 2. * d > side * 0.9 { 1 } else { 256 };
    *budget = budget.checked_sub(points.checked_mul(points)? / effort)?;
    let style = OutlineStyle::new(-d).line_join(LineJoin::Round(0.1));
    let regions = contours
        .simplify_shape_as::<i64>(FillRule::NonZero)
        .outline_as::<i64>(&style);
    Some(
        regions
            .into_iter()
            .filter_map(fracture)
            .map(Shape::Polygon)
            .collect(),
    )
}

// The scene stores one contour per polygon. Join each hole to the contour on
// its left by a doubled horizontal bridge, as KiCad does for its own fills.
fn fracture(region: Vec<Vec<[f64; 2]>>) -> Option<Vec<Pt>> {
    let mut paths = region.into_iter().map(|path| {
        let mut path: Vec<Pt> = path
            .into_iter()
            .map(|p| p.map(|v| v.round() as i64))
            .collect();
        path.dedup();
        path
    });
    let mut out = paths.next().filter(|p| p.len() > 2)?;
    let mut holes: Vec<_> = paths.filter(|p| p.len() > 2).collect();
    for hole in &mut holes {
        let first = (0..hole.len()).min_by_key(|&i| hole[i]).unwrap();
        hole.rotate_left(first);
    }
    holes.sort_unstable_by_key(|h| h[0]);
    for hole in holes {
        let [x, y] = hole[0];
        let mut best: Option<(i64, usize)> = None;
        for i in 0..out.len() {
            let (a, b) = (out[i], out[(i + 1) % out.len()]);
            if (a[1] <= y) == (b[1] <= y) {
                continue;
            }
            let t = (y - a[1]) as f64 / (b[1] - a[1]) as f64;
            let hit = a[0] + ((b[0] - a[0]) as f64 * t).round() as i64;
            if hit <= x && best.is_none_or(|(old, _)| hit > old) {
                best = Some((hit, i));
            }
        }
        let (hit, i) = best?;
        let bridge = [hit, y];
        let path = std::iter::once(bridge)
            .chain(hole.iter().copied())
            .chain([hole[0], bridge]);
        out.splice(i + 1..i + 1, path);
    }
    Some(out)
}
