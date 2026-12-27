//! Line patterns: dashed outlines and hatched interiors, as plain strokes.
use super::{geometry::circle_through, Expr, Pt, Shape};

/// Mark and gap lengths in pen widths, from (setup (pcbplotparams ...)). They
/// are measured between the round ends, so the pen itself takes one width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ratios {
    dash: f64,
    gap: f64,
}
impl Default for Ratios {
    fn default() -> Self {
        Self { dash: 12., gap: 3. }
    }
}
impl Ratios {
    pub fn read(plot: Expr<'_>) -> Self {
        let old = Self::default();
        let get = |key: &str, old: f64| plot.field(key).number().unwrap_or(old).clamp(0., 1e4);
        Self {
            dash: get("dashed_line_dash_ratio", old.dash),
            gap: get("dashed_line_gap_ratio", old.gap),
        }
    }

    /// Alternating drawn and skipped lengths in nm; None for a solid line.
    pub fn pattern(self, style: &str, width: i64) -> Option<Vec<f64>> {
        let dash = (self.dash - 1.).max(0.);
        let gap = self.gap + 1.;
        const DOT: f64 = 0.2;
        let marks: &[f64] = match style {
            "dash" => &[dash],
            "dot" => &[DOT],
            "dash_dot" => &[dash, DOT],
            "dash_dot_dot" => &[dash, DOT, DOT],
            _ => return None,
        };
        let w = width as f64;
        Some(marks.iter().flat_map(|&m| [m * w, gap * w]).collect())
    }
}

/// Cut a solid outline into marks. Every side of a polygon starts the pattern
/// afresh, but the pieces of a circle or a flattened curve (`joined`) do not.
/// False if that takes more than `budget` pieces; nothing is changed then.
pub(super) fn dashed(
    outline: &mut Vec<Shape>,
    pattern: &[f64],
    joined: bool,
    budget: &mut usize,
) -> bool {
    let period: f64 = pattern.iter().sum();
    let sides: Vec<Side> = outline.iter().filter_map(Side::new).collect();
    let length: f64 = sides.iter().map(|s| s.length).sum();
    let count = (length / period + sides.len() as f64) * (pattern.len() / 2) as f64;
    if !(count <= *budget as f64) {
        return false;
    }
    *budget -= count as usize;
    outline.clear();
    let (mut index, mut left) = (0, pattern[0]);
    for side in sides {
        if !joined {
            (index, left) = (0, pattern[0]);
        }
        let mut at = 0.;
        loop {
            let end = (at + left).min(side.length);
            if index % 2 == 0 {
                outline.push(side.piece(at, end));
            }
            left -= end - at;
            at = end;
            if left > 0. {
                break;
            }
            index = (index + 1) % pattern.len();
            left = pattern[index];
        }
    }
    true
}

struct Side {
    a: Pt,
    b: Pt,
    width: i64,
    length: f64,
    circle: Option<([f64; 2], f64, f64, f64)>,
}

impl Side {
    fn new(shape: &Shape) -> Option<Self> {
        let chord = |a: Pt, b: Pt| ((b[0] - a[0]) as f64).hypot((b[1] - a[1]) as f64);
        Some(match *shape {
            Shape::Stroke(a, b, width) => Self {
                a,
                b,
                width,
                length: chord(a, b),
                circle: None,
            },
            Shape::Arc(a, m, b, width) => {
                let circle = circle_through(a, m, b).map(|(center, r, start, sweep)| {
                    // KiCad plots every arc in the direction of growing angles.
                    let start = if sweep < 0. { start + sweep } else { start };
                    (center, r, start, sweep.abs())
                });
                Self {
                    a,
                    b,
                    width,
                    length: circle.map_or(chord(a, b), |(_, r, _, sweep)| r * sweep),
                    circle,
                }
            }
            _ => return None,
        })
    }

    fn at(&self, distance: f64) -> Pt {
        match self.circle {
            Some((center, r, start, _)) => {
                let (s, c) = (start + distance / r).sin_cos();
                [center[0] + r * c, center[1] + r * s].map(|v| v.round() as i64)
            }
            None => {
                let t = if self.length > 0. {
                    distance / self.length
                } else {
                    0.
                };
                [0, 1].map(|j| self.a[j] + ((self.b[j] - self.a[j]) as f64 * t).round() as i64)
            }
        }
    }

    fn piece(&self, from: f64, to: f64) -> Shape {
        let (a, m, b) = (self.at(from), self.at((from + to) / 2.), self.at(to));
        // A dot is shorter than the rounding of its own middle point.
        let flat = self
            .circle
            .is_none_or(|(_, r, ..)| (to - from).powi(2) / (8. * r) < 50.);
        if flat || super::geometry::cross(a, m, b) == 0 {
            Shape::Stroke(a, b, self.width)
        } else {
            Shape::Arc(a, m, b, self.width)
        }
    }
}

/// Lines at 45° through a contour, on a grid anchored at the board origin.
/// `slopes` holds +1 for "/" and -1 for "\" on screen.
pub(super) fn hatched(
    out: &mut Vec<Shape>,
    contour: &[Pt],
    slopes: &[i64],
    width: i64,
    budget: &mut usize,
) -> bool {
    let w = width as f64;
    // Crossed lines are ten pens apart, single ones as far along each axis.
    let (step, shift) = if slopes.len() > 1 {
        (10. * w * 2_f64.sqrt(), -w / 2_f64.sqrt())
    } else {
        (10. * w, 0.)
    };
    for &slope in slopes {
        let turned: Vec<[f64; 2]> = contour
            .iter()
            .map(|&[x, y]| [(x + slope * y) as f64, (x - slope * y) as f64])
            .collect();
        let (lo, hi) = turned
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p[0]), hi.max(p[0]))
            });
        let lines = ((lo - shift) / step).ceil()..=((hi - shift) / step).floor();
        let count = lines.end() - lines.start() + 1.;
        if !(count.max(0.) * contour.len() as f64 <= 16. * *budget as f64) {
            return false;
        }
        let mut k = *lines.start();
        let mut hits = Vec::new();
        while k <= *lines.end() {
            let u = k * step + shift;
            hits.clear();
            for (i, &[u0, v0]) in turned.iter().enumerate() {
                let [u1, v1] = turned[(i + 1) % turned.len()];
                if (u0 <= u) != (u1 <= u) {
                    hits.push(v0 + (v1 - v0) * (u - u0) / (u1 - u0));
                }
            }
            hits.sort_unstable_by(f64::total_cmp);
            for pair in hits.chunks_exact(2) {
                if *budget == 0 {
                    return false;
                }
                *budget -= 1;
                let [a, b] = [pair[0], pair[1]].map(|v| {
                    let [x, y] = [(u + v) / 2., (u - v) / 2.];
                    [x.round() as i64, slope * y.round() as i64]
                });
                out.push(Shape::Stroke(a, b, width));
            }
            k += 1.;
        }
    }
    true
}
