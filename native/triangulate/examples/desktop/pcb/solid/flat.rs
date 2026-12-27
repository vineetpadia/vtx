//! Board shapes as closed integer contours, Y up. Curves become chords with
//! their vertices exactly on the curve, so nominal diameters stay measurable.
use super::super::{Pt, Shape};
use std::f64::consts::{PI, TAU};

pub type P = [i32; 2];
/// Nanometres per unit. An i32 then spans far more than any panel while the
/// snapping error stays well under every chord error below.
pub const GRID: f64 = 100.;
// The boolean engine needs |coordinate| < 2^30; the sweep's products as well.
const LIMIT: f64 = ((1 << 29) - 1) as f64;
const ROUND: f64 = 5_000.; // chord error in nm for everything visible as a curve

#[derive(Default, Clone)]
pub struct Contours {
    pub points: Vec<P>,
    pub ends: Vec<u32>,
}
impl Contours {
    pub fn iter(&self) -> impl Iterator<Item = &[P]> {
        let mut start = 0;
        self.ends.iter().map(move |&end| {
            let part = &self.points[start..end as usize];
            start = end as usize;
            part
        })
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    pub fn append(&mut self, other: &Self) {
        let base = self.points.len() as u32;
        self.points.extend_from_slice(&other.points);
        self.ends.extend(other.ends.iter().map(|e| e + base));
    }
    /// Close the contour under construction. Keep only real areas.
    pub fn close(&mut self) -> bool {
        let start = self.ends.last().map_or(0, |&e| e as usize);
        while self.points.len() > start + 1 && self.points.last() == self.points.get(start) {
            self.points.pop();
        }
        let area = area(&self.points[start..]);
        if area == 0 {
            self.points.truncate(start);
            return false;
        }
        if area < 0 {
            self.points[start..].reverse();
        }
        self.ends.push(self.points.len() as u32);
        true
    }
    pub fn reversed(mut self) -> Self {
        let mut start = 0;
        for &end in &self.ends {
            self.points[start..end as usize].reverse();
            start = end as usize;
        }
        self
    }
    pub fn bounds(&self) -> Option<[P; 2]> {
        let first = *self.points.first()?;
        Some(self.points.iter().fold([first; 2], |[lo, hi], p| {
            [
                [lo[0].min(p[0]), lo[1].min(p[1])],
                [hi[0].max(p[0]), hi[1].max(p[1])],
            ]
        }))
    }
}

pub fn cross(a: P, b: P, c: P) -> i64 {
    let [u, v] = [b[0] - a[0], b[1] - a[1]].map(i64::from);
    u * (c[1] - a[1]) as i64 - v * (c[0] - a[0]) as i64
}

/// Twice the signed area, counterclockwise positive.
pub fn area(points: &[P]) -> i128 {
    let Some(&origin) = points.first() else {
        return 0;
    };
    points
        .windows(2)
        .map(|w| cross(origin, w[0], w[1]) as i128)
        .sum()
}

/// Circular arc through three points, as a start vector and a signed sweep.
pub struct Circle {
    pub center: [f64; 2],
    pub start: [f64; 2],
    pub radius: f64,
    pub sweep: f64,
}
impl Circle {
    pub fn through(a: [f64; 2], m: [f64; 2], b: [f64; 2]) -> Option<Self> {
        let (u, v) = (m[0] - a[0], m[1] - a[1]);
        let (w, h) = (b[0] - a[0], b[1] - a[1]);
        let det = 2. * (u * h - v * w);
        let (l, k) = (u * u + v * v, w * w + h * h);
        let (x, y) = ((l * h - k * v) / det, (k * u - l * w) / det);
        let radius = x.hypot(y);
        // Beyond this, the arc is a line to within the grid anyway.
        if !radius.is_finite() || radius == 0. || radius * GRID > 1e13 {
            return None;
        }
        let angle = (h - y).atan2(w - x) - (-y).atan2(-x);
        let sweep = (angle * det.signum()).rem_euclid(TAU) * det.signum();
        (sweep != 0.).then_some(Self {
            center: [a[0] + x, a[1] + y],
            start: [-x, -y],
            radius,
            sweep,
        })
    }
    pub fn at(&self, angle: f64) -> [f64; 2] {
        let (s, c) = angle.sin_cos();
        let [x, y] = self.start;
        [
            self.center[0] + c * x - s * y,
            self.center[1] + s * x + c * y,
        ]
    }
}

/// Chords per full turn, a multiple of four: the extremes in X and Y are exact.
/// `coarse` bounds the error relative to the radius, for features so small that
/// the absolute one would leave them recognizably polygonal, or too detailed.
pub fn turns(radius: f64, coarse: f64) -> usize {
    let ratio = (ROUND / (radius * GRID)).min(coarse).max(1e-7);
    let n = PI / (1. - ratio).acos();
    (n * 0.25).ceil().clamp(2., 512.) as usize * 4
}
const FINE: f64 = 0.02; // at least 16 chords
const PEN: f64 = 0.05; // at least 12: round ends of narrow tracks and strokes

/// Appends shapes to contours, in units of GRID around a common origin.
#[derive(Clone)]
pub struct Builder {
    pub origin: Pt,
    pub out: Contours,
    pub clamped: bool,
}
impl Builder {
    pub fn new(origin: Pt) -> Self {
        Self {
            origin,
            out: Contours::default(),
            clamped: false,
        }
    }
    pub fn local(&self, p: Pt) -> [f64; 2] {
        let [x, y] = [0, 1].map(|j| p[j].saturating_sub(self.origin[j]) as f64 / GRID);
        [x, -y]
    }
    pub fn put(&mut self, p: [f64; 2]) {
        let q = p.map(|v| v.round().clamp(-LIMIT, LIMIT) as i32);
        self.clamped |= !(p[0].abs() <= LIMIT && p[1].abs() <= LIMIT);
        let start = self.out.ends.last().map_or(0, |&e| e as usize);
        if self.out.points.len() == start || self.out.points.last() != Some(&q) {
            self.out.points.push(q);
        }
    }
    // From center + arm, turning by `sweep` in `n` steps, both ends included.
    fn fan(&mut self, center: [f64; 2], arm: [f64; 2], sweep: f64, n: usize) {
        let (s, c) = (sweep / n as f64).sin_cos();
        let [mut x, mut y] = arm;
        for _ in 0..=n {
            self.put([center[0] + x, center[1] + y]);
            let next = x * c - y * s;
            y = x * s + y * c;
            x = next;
        }
    }
    pub fn capsule(&mut self, a: Pt, b: Pt, width: i64) {
        self.stroke(self.local(a), self.local(b), width, FINE);
    }
    fn stroke(&mut self, a: [f64; 2], b: [f64; 2], width: i64, coarse: f64) {
        if width <= 0 {
            return;
        }
        let r = width as f64 * 0.5 / GRID;
        let n = turns(r, coarse);
        let (x, y) = (b[0] - a[0], b[1] - a[1]);
        let length = x.hypot(y);
        if length < 0.5 {
            self.fan(a, [r, 0.], TAU, n);
        } else {
            let side = [y * r / length, -x * r / length];
            self.fan(b, side, PI, n / 2);
            self.fan(a, side.map(|v| -v), PI, n / 2);
        }
        self.out.close();
    }
    fn arc(&mut self, a: Pt, m: Pt, b: Pt, width: i64) {
        if width <= 0 {
            return;
        }
        let [mut a, m, mut b] = [a, m, b].map(|p| self.local(p));
        let Some(mut circle) = Circle::through(a, m, b) else {
            self.stroke(a, m, width, PEN);
            self.stroke(m, b, width, PEN);
            return;
        };
        if circle.sweep < 0. {
            std::mem::swap(&mut a, &mut b);
            circle.start = [a[0] - circle.center[0], a[1] - circle.center[1]];
            circle.sweep = -circle.sweep;
        }
        let half = width as f64 * 0.5 / GRID;
        let r = circle.radius;
        let part = circle.sweep / TAU;
        let n = ((turns(r + half, PEN) as f64 * part).ceil() as usize).max(1);
        if r <= half * 1.001 {
            // The pen covers the center: there is no inner edge to follow.
            let mut last = a;
            for i in 1..=n {
                let next = circle.at(circle.sweep * i as f64 / n as f64);
                self.stroke(last, next, width, PEN);
                last = next;
            }
            return;
        }
        let end = circle.at(circle.sweep);
        let outward = |p: [f64; 2], k: f64| [0, 1].map(|j| (p[j] - circle.center[j]) / r * k);
        let caps = turns(half, PEN) / 2;
        self.fan(circle.center, outward(a, r + half), circle.sweep, n);
        self.fan(end, outward(end, half), PI, caps);
        self.fan(circle.center, outward(end, r - half), -circle.sweep, n);
        self.fan(a, outward(a, -half), PI, caps);
        self.out.close();
    }
    fn rect(&mut self, center: Pt, [w, h]: Pt, angle: f64, radius: i64) {
        if w <= 0 || h <= 0 {
            return;
        }
        let center = self.local(center);
        let [x, y] = [w, h].map(|v| v as f64 * 0.5 / GRID);
        let r = (radius as f64 / GRID).clamp(0., x.min(y));
        let n = if r < 1. { 0 } else { turns(r, FINE) / 4 };
        let (s, c) = angle.to_radians().sin_cos();
        let place = |u: f64, v: f64| [u * c - v * s, u * s + v * c];
        for (sx, sy, arm) in [
            (1., 1., [r, 0.]),
            (-1., 1., [0., r]),
            (-1., -1., [-r, 0.]),
            (1., -1., [0., -r]),
        ] {
            if n == 0 {
                let [u, v] = place(sx * x, sy * y);
                self.put([center[0] + u, center[1] + v]);
            } else {
                let [u, v] = place(sx * (x - r), sy * (y - r));
                self.fan(
                    [center[0] + u, center[1] + v],
                    place(arm[0], arm[1]),
                    PI * 0.5,
                    n,
                );
            }
        }
        self.out.close();
    }
    /// False if it has no area.
    pub fn polygon(&mut self, points: &[Pt]) -> bool {
        for &p in points {
            self.put(self.local(p));
        }
        self.out.close()
    }
    /// Everything but text, which needs a font.
    pub fn shape(&mut self, shape: &Shape) {
        match *shape {
            Shape::Stroke(a, b, width) if a == b => self.capsule(a, b, width),
            Shape::Stroke(a, b, width) => self.stroke(self.local(a), self.local(b), width, PEN),
            Shape::Arc(a, m, b, width) => self.arc(a, m, b, width),
            Shape::Rect {
                center,
                size,
                angle,
                radius,
            } => self.rect(center, size, angle, radius),
            Shape::Polygon(ref points) => {
                self.polygon(points);
            }
            Shape::Text { .. } => (),
        }
    }
    /// A pen stroke between unrounded board positions, such as font strokes.
    pub fn pen(&mut self, a: [f64; 2], b: [f64; 2], width: i64) {
        let [a, b] = [a, b].map(|p| {
            [
                (p[0] - self.origin[0] as f64) / GRID,
                (self.origin[1] as f64 - p[1]) / GRID,
            ]
        });
        self.stroke(a, b, width, PEN);
    }
}
