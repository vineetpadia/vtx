//! Dimensions carry their own rendered gr_text. Keep that string (including
//! overrides, precision and locale), not a measurement inferred by VTX.
use super::{decoded, object, Expr, Fields, Kind, Pt, Reader, Shape, Transform};

fn along(a: Pt, axis: [f64; 2], distance: f64) -> Pt {
    [0, 1].map(|j| a[j] + (axis[j] * distance).round() as i64)
}
fn arrow(out: &mut Vec<Shape>, tip: Pt, axis: [f64; 2], length: f64, width: i64) {
    let (s, c) = 27.5_f64.to_radians().sin_cos();
    for sign in [-1., 1.] {
        let dir = [
            c * axis[0] - sign * s * axis[1],
            c * axis[1] + sign * s * axis[0],
        ];
        out.push(Shape::Stroke(tip, along(tip, dir, length), width));
    }
}

/// The area around the label that lines keep clear of.
struct Label {
    at: Pt,
    angle: f64,
    half: [f64; 2], // of the text and half a glyph on either side
    circle: Option<f64>,
}

impl Label {
    fn read(e: Expr<'_>, frame: &str, leader: bool) -> Option<Self> {
        let (at, angle) = e.field("at").at()?;
        let text = decoded(e.words().next()?);
        let font = e.field("effects").field("font");
        let [h, w] = font.field("size").pair().unwrap_or([1_000_000; 2]);
        let [w, h] = [w as f64, h as f64];
        let pen = font.field("thickness").nm().unwrap_or(0) as f64;
        // Estimated: the glyph widths belong to the renderer's font.
        let length: f64 = text
            .chars()
            .map(|c| match c {
                'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | ' ' => 0.6,
                'm' | 'M' | 'w' | 'W' | '@' => 1.35,
                _ => 0.95,
            })
            .sum();
        Some(Self {
            at,
            angle,
            // Only leaders keep their distance above and below as well.
            half: [
                0.5 * w * (length + 1.),
                h * if leader { 1.148 } else { 0.66 },
            ],
            circle: (frame == "2").then(|| 0.5 * w * (length + 1.) - 0.5 * pen),
        })
    }

    /// Draw the parts of a line outside of the label.
    fn around(&self, out: &mut Vec<Shape>, a: Pt, b: Pt, width: i64) {
        // Into the text's own axes: the inverse of a rotation is its opposite.
        let turn = Transform::new([0; 2], -self.angle);
        let [p, q] = [a, b].map(|p| {
            let p = turn.apply([p[0] - self.at[0], p[1] - self.at[1]]);
            p.map(|v| v as f64)
        });
        let d = [q[0] - p[0], q[1] - p[1]];
        let (mut enter, mut leave) = (0_f64, 1_f64);
        if let Some(r) = self.circle {
            let (u, v) = (d[0] * d[0] + d[1] * d[1], p[0] * d[0] + p[1] * d[1]);
            let root = v * v - u * (p[0] * p[0] + p[1] * p[1] - r * r);
            if u > 0. && root > 0. {
                enter = enter.max((-v - root.sqrt()) / u);
                leave = leave.min((-v + root.sqrt()) / u);
            } else {
                leave = -1.;
            }
        } else {
            for j in 0..2 {
                let sides = [-self.half[j] - p[j], self.half[j] - p[j]];
                if d[j].abs() < 1. {
                    if sides[0] > 0. || sides[1] < 0. {
                        leave = -1.;
                    }
                    continue;
                }
                let [s, t] = sides.map(|v| v / d[j]);
                enter = enter.max(s.min(t));
                leave = leave.min(s.max(t));
            }
        }
        if enter >= leave {
            out.push(Shape::Stroke(a, b, width));
            return;
        }
        let at = |t: f64| [0, 1].map(|j| a[j] + ((b[j] - a[j]) as f64 * t).round() as i64);
        if enter > 0. {
            out.push(Shape::Stroke(a, at(enter), width));
        }
        if leave < 1. {
            out.push(Shape::Stroke(at(leave), b, width));
        }
    }

    fn frame(&self, out: &mut Vec<Shape>, width: i64) {
        let [x, y] = self.half.map(|v| v.round() as i64);
        if let Some(r) = self.circle {
            super::geometry::circle(out, self.at, r.round() as i64, width, false);
        } else {
            let xf = Transform::new(self.at, self.angle);
            let corners = [[-x, -y], [-x, y], [x, y], [x, -y]].map(|p| xf.apply(p));
            super::geometry::stroke_path(out, &corners, width);
        }
    }
}

impl Reader<'_> {
    pub(super) fn dimension(&mut self, f: Fields<'_, '_>, component: Option<usize>) -> Option<()> {
        // Footprint dimensions, like zone vertices, are stored in board space.
        let points = self.points(f.get("pts"), Transform::identity())?;
        let &[a, b] = points.as_slice() else {
            return None;
        };
        let style = f.get("style");
        let width = style.field("thickness").nm().unwrap_or(150_000).max(1);
        let length = style.field("arrow_length").nm().unwrap_or(1_270_000).max(0) as f64;
        let kind = f.get("type").first();
        let mut item = object(
            if component.is_some() {
                Kind::Footprint
            } else {
                Kind::Graphic
            },
            self.layers(f)?,
            0,
            component,
        );
        item.width = width;
        let out = &mut item.shapes;
        let label = f.get("gr_text");
        let delta = [0, 1].map(|j| (b[j] - a[j]) as f64);
        let magnitude = delta[0].hypot(delta[1]);
        if magnitude == 0. {
            return None;
        }
        let axis = delta.map(|x| x / magnitude);
        let frame = style.field("text_frame").first();
        let text = Label::read(label, frame, matches!(kind, "leader" | "radial"));
        let clear = |out: &mut Vec<Shape>, a, b| {
            let before = out.len();
            match &text {
                Some(text) => text.around(out, a, b, width),
                None => out.push(Shape::Stroke(a, b, width)),
            }
            // Whether the width of the label mattered.
            !matches!(out[before..], [Shape::Stroke(c, d, _)] if c == a && d == b)
        };
        let mut estimated = false;
        match kind {
            "aligned" | "orthogonal" => {
                let h = f.get("height").nm()? as f64;
                let (u, v) = if kind == "aligned" {
                    (axis, [-axis[1], axis[0]])
                } else if f.get("orientation").first() == "1" {
                    ([0., delta[1].signum()], [1., 0.])
                } else {
                    ([delta[0].signum(), 0.], [0., 1.])
                };
                let start = along(a, v, h);
                let end = along(b, v, h - delta[0] * v[0] - delta[1] * v[1]);
                let gap = style.field("extension_offset").nm().unwrap_or(0) as f64;
                let extra = style.field("extension_height").nm().unwrap_or(0) as f64;
                let sign = if style.field("arrow_direction").first() == "inward" {
                    -1.
                } else {
                    1.
                };
                estimated |= clear(out, start, end);
                for (p, tip, dir) in [(a, start, sign), (b, end, -sign)] {
                    let diff = [0, 1].map(|j| (tip[j] - p[j]) as f64);
                    let side = (diff[0] * v[0] + diff[1] * v[1]).signum();
                    out.push(Shape::Stroke(
                        along(p, v, gap * side),
                        along(tip, v, extra * side),
                        width,
                    ));
                    arrow(out, tip, u.map(|x| x * dir), length, width);
                    if sign < 0. {
                        // Inward arrows come with a tail outside the lines.
                        let tail = along(tip, u, dir * 2. * length);
                        out.push(Shape::Stroke(tip, tail, width));
                    }
                }
            }
            "leader" | "radial" => {
                let (tip, knee) = if kind == "leader" {
                    let gap = style.field("extension_offset").nm().unwrap_or(0) as f64;
                    (along(a, axis, gap), b)
                } else {
                    for dir in [[1., 0.], [0., 1.]] {
                        let ends = [-length, length].map(|d| along(a, dir, d));
                        out.push(Shape::Stroke(ends[0], ends[1], width));
                    }
                    (b, along(b, axis, f.get("leader_length").nm()? as f64))
                };
                arrow(out, tip, axis, length, width);
                estimated |= clear(out, tip, knee);
                if let Some(text) = &text {
                    estimated |= clear(out, knee, text.at);
                    if kind == "leader" && matches!(frame, "1" | "2") {
                        text.frame(out, width);
                        estimated = true;
                    }
                }
            }
            "center" => {
                let other = [-axis[1], axis[0]];
                for dir in [axis, other] {
                    out.push(Shape::Stroke(
                        along(a, dir, -magnitude),
                        along(a, dir, magnitude),
                        width,
                    ));
                }
            }
            _ => {
                self.warn("Unsupported dimension type");
                return None;
            }
        }
        self.board.objects.push(item);
        if estimated {
            self.warn("Dimension lines end at an estimated label width");
        }
        if label.present() {
            let fields: Vec<_> = label.entries().collect();
            self.text(label, Fields(&fields), Transform::identity(), component)?;
        } else if kind != "center" {
            self.warn("Dimension has no saved label");
        }
        Some(())
    }
}
