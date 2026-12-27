//! Dimensions carry their own rendered gr_text. Keep that string (including
//! overrides, precision and locale), not a measurement inferred by VTX.
use super::{object, Fields, Kind, Pt, Reader, Shape, Transform};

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
                out.push(Shape::Stroke(start, end, width));
                for (p, tip, dir) in [(a, start, sign), (b, end, -sign)] {
                    let diff = [0, 1].map(|j| (tip[j] - p[j]) as f64);
                    let side = (diff[0] * v[0] + diff[1] * v[1]).signum();
                    out.push(Shape::Stroke(
                        along(p, v, gap * side),
                        along(tip, v, extra * side),
                        width,
                    ));
                    arrow(out, tip, u.map(|x| x * dir), length, width);
                }
                if style.field("text_position_mode").first() == "1" {
                    self.warn("Inline dimension labels drawn over continuous dimension lines");
                }
            }
            "leader" | "radial" => {
                let (tip, knee) = if kind == "leader" {
                    (a, b)
                } else {
                    (b, along(b, axis, f.get("leader_length").nm()? as f64))
                };
                arrow(out, tip, axis, length, width);
                out.push(Shape::Stroke(tip, knee, width));
                if let Some(p) = label.field("at").pair() {
                    out.push(Shape::Stroke(knee, p, width));
                }
                self.warn("Dimension leader ends and frames approximated");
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
        if label.present() {
            let fields: Vec<_> = label.entries().collect();
            self.text(
                label,
                Fields(&fields),
                &[],
                Transform::identity(),
                component,
            )?;
        } else if kind != "center" {
            self.warn("Dimension has no saved label");
        }
        Some(())
    }
}
