use super::{decoded, nm, object, Expr, Fields, Kind, Object, Pt, Reader, Shape, Transform};
use std::f64::consts::FRAC_PI_2;

fn capsule(xf: Transform, [w, h]: Pt) -> (Pt, Pt, i64) {
    let diameter = w.min(h);
    let (x, y) = ((w - diameter) / 2, (h - diameter) / 2);
    (xf.apply([-x, -y]), xf.apply([x, y]), diameter)
}

fn drill(field: Expr<'_>, xf: Transform) -> Option<(Pt, Pt, i64)> {
    let mut dims = field.words().filter(|s| *s != "oval");
    let w = nm(dims.next()?)?;
    let h = match dims.next() {
        Some(s) => nm(s)?,
        None => w,
    };
    (w > 0 && h > 0).then(|| capsule(xf, [w, h]))
}

// A chamfer can coexist with round corners on the same pad. The scene has
// no mixed-corner rect, so emit a single contour, not an overlapping rect.
fn chamfered(xf: Transform, [w, h]: Pt, r: i64, cut: i64, corners: Expr<'_>) -> Shape {
    let mut out = Vec::new();
    let n = (FRAC_PI_2 * (r as f64 / 8000.).sqrt())
        .ceil()
        .clamp(1., 64.) as usize;
    for (corner, sx, sy) in [
        ("top_left", -1, -1),
        ("top_right", 1, -1),
        ("bottom_right", 1, 1),
        ("bottom_left", -1, 1),
    ] {
        let x = sx * w / 2;
        let y = sy * h / 2;
        if corners.words().any(|s| s == corner) {
            let mut ends = [[x, y - sy * cut], [x - sx * cut, y]];
            if sx != sy {
                ends.reverse();
            }
            out.extend(ends.map(|p| xf.apply(p)));
        } else if r > 0 {
            for i in 0..=n {
                let t = if sx == sy { i } else { n - i };
                let (sin, cos) = (FRAC_PI_2 * t as f64 / n as f64).sin_cos();
                out.push(xf.apply([
                    x - sx * (r - (cos * r as f64).round() as i64),
                    y - sy * (r - (sin * r as f64).round() as i64),
                ]));
            }
        } else {
            out.push(xf.apply([x, y]));
        }
    }
    Shape::Polygon(out)
}

impl Reader<'_> {
    pub(super) fn pad_or_via(
        &mut self,
        e: Expr<'_>,
        f: Fields<'_, '_>,
        parent: Transform,
        component: Option<usize>,
    ) -> Option<()> {
        let via = e.key == "via";
        let kind = if via { Kind::Via } else { Kind::Pad };
        let (pos, angle) = f.get("at").at()?;
        // Position is local to the footprint, but the pad's stored orientation
        // is already absolute (including a missing angle, which means zero).
        let xf = Transform::new(parent.apply(pos), angle);
        let mut layers = if via && !f.get("layers").present() && !f.get("layer").present() {
            self.warn("Via without a layer pair; assuming through via");
            (0..self.board.layers.len()).collect()
        } else {
            self.layers(f)?
        };
        if via {
            layers.retain(|&id| self.board.layers[id].ends_with(".Cu"));
            let (start, end) = (*layers.first()?, *layers.last()?);
            if f.flag("start_end_only") {
                layers.retain(|&id| id == start || id == end);
            } else {
                layers.clear();
                layers.extend((start..=end).filter(|&id| self.board.layers[id].ends_with(".Cu")));
            }
        } else if f.flag("start_end_only") {
            layers.retain(|&id| !self.board.layers[id].starts_with("In"));
            if layers.is_empty() {
                return None;
            }
        }
        if f.flag("remove_unused_layers") || f.flag("remove_unused_layer") {
            self.warn("Unconnected annular rings shown; connectivity not recomputed");
        }
        if f.0.iter().any(|e| {
            matches!(
                e.key,
                "backdrill" | "tertiary_drill" | "front_post_machining" | "back_post_machining"
            )
        }) {
            self.warn("Secondary drills and post-machining not displayed");
        }
        let net = self.net(f.get("net"), "");
        let mut item = object(kind, layers, net, component);
        let mut args = e.words();
        let mut shape = "circle";
        let mut drilled = via;
        let mut contact = super::super::Contact {
            at: xf.origin,
            ..Default::default()
        };
        if via {
            contact.kind = match e.first() {
                "micro" => "micro",
                "blind" | "buried" => {
                    if item
                        .layers
                        .iter()
                        .any(|&i| matches!(self.board.layers[i].as_str(), "F.Cu" | "B.Cu"))
                    {
                        "blind"
                    } else {
                        "buried"
                    }
                }
                _ => "through",
            }
            .to_owned();
        } else {
            self.check_margins(f.0.iter().copied());
            contact.number = decoded(args.next()?).into_owned();
            contact.kind = args.next()?.to_owned();
            contact.function =
                decoded(f.get("pinfunction").words().next().unwrap_or_default()).into_owned();
            contact.electrical =
                decoded(f.get("pintype").words().next().unwrap_or_default()).into_owned();
            drilled = matches!(contact.kind.as_str(), "thru_hole" | "np_thru_hole");
            shape = args.next()?;
        }
        item.contact = Some(std::sync::Arc::new(contact));
        item.drill = drill(f.get("drill"), xf);
        if drilled && item.drill.is_none() {
            self.warn("Missing or malformed drill; showing outer shape only");
        }

        // KiCad 9+ may override the shape/diameter on individual padstack
        // layers. Split only those layers; normal pads are one shared object.
        let stack = f.get("padstack");
        if stack.present() {
            for entry in stack.entries().filter(|e| e.key == "layer") {
                if self.cancelled() {
                    return None;
                }
                let target = entry.first();
                let selected: Vec<_> = item
                    .layers
                    .iter()
                    .copied()
                    .filter(|&id| {
                        let name = &self.board.layers[id];
                        name == target
                            || (target == "Inner"
                                && name.starts_with("In")
                                && name.ends_with(".Cu"))
                            || (target == "B.Cu" && matches!(name.as_str(), "B.Mask" | "B.Paste"))
                    })
                    .collect();
                if selected.is_empty() {
                    continue;
                }
                let mut variant = object(kind, selected, net, component);
                variant.contact.clone_from(&item.contact);
                variant.secondary = item.secondary;
                variant.drill = item.drill;
                let sub: Vec<_> = entry.entries().collect();
                let part = Fields(&sub);
                let name = part.get("shape").first();
                if self
                    .pad_shape(
                        &mut variant,
                        xf,
                        if name.is_empty() { shape } else { name },
                        part,
                    )
                    .is_none()
                {
                    self.warn("Invalid padstack override; using main shape");
                    continue;
                }
                item.layers.retain(|id| !variant.layers.contains(id));
                self.board.objects.push(variant);
                item.secondary = true;
            }
        }
        if !item.layers.is_empty() {
            self.pad_shape(&mut item, xf, shape, f)?;
            self.board.objects.push(item);
        }
        Some(())
    }

    fn pad_shape(
        &mut self,
        item: &mut Object,
        mut xf: Transform,
        shape: &str,
        f: Fields<'_, '_>,
    ) -> Option<()> {
        let size = if item.kind == Kind::Via {
            item.width = f.get("size").nm()?;
            [item.width; 2]
        } else {
            f.get("size").pair()?
        };
        let [w, h] = size;
        if w <= 0 || h <= 0 {
            return None;
        }
        // The historical (drill ... (offset X Y)) moves the copper, NOT
        // the hole. Stack overrides use a direct (offset X Y) instead.
        let mut offset = f.get("offset");
        if !offset.present() {
            offset = f.get("drill").field("offset");
        }
        if offset.present() {
            xf.origin = xf.apply(offset.pair()?);
        }
        let center = xf.origin;
        let angle = xf.angle;
        let anchor = if shape == "custom" {
            match f.get("options").field("anchor").first() {
                "rect" => "rect",
                "" | "circle" => "circle",
                _ => {
                    self.warn("Unsupported custom pad anchor; using circle");
                    "circle"
                }
            }
        } else {
            shape
        };
        let out = &mut item.shapes;
        let base = match anchor {
            "circle" => Shape::Stroke(center, center, w),
            "oval" => {
                let (a, b, d) = capsule(xf, size);
                Shape::Stroke(a, b, d)
            }
            "rect" | "roundrect" | "chamfered_rect" => {
                let shortest = w.min(h);
                let ratio = f
                    .get("roundrect_rratio")
                    .number()
                    .unwrap_or(if anchor == "roundrect" { 0.25 } else { 0. });
                let r = ((shortest as f64 * ratio).round() as i64).clamp(0, shortest / 2);
                let cut =
                    ((shortest as f64 * f.get("chamfer_ratio").number().unwrap_or(0.)).round()
                        as i64)
                        .clamp(0, shortest / 2);
                let corners = f.get("chamfer");
                if corners.present() && cut > 0 {
                    chamfered(xf, size, r, cut, corners)
                } else {
                    Shape::Rect {
                        center,
                        size,
                        angle,
                        radius: r,
                    }
                }
            }
            "trapezoid" => {
                // rect_delta.x tapers the vertical edges, .y the horizontal ones.
                let [dx, dy] = f.get("rect_delta").pair().unwrap_or_default();
                let (x, y, u, v) = (w / 2, h / 2, dx / 2, dy / 2);
                let corners = [
                    [-x + v, -y - u],
                    [x - v, -y + u],
                    [x + v, y - u],
                    [-x - v, y + u],
                ];
                Shape::Polygon(corners.map(|p| xf.apply(p)).to_vec())
            }
            _ => {
                self.warn(&format!("Unsupported pad shape {:.48}", anchor));
                return None;
            }
        };
        out.push(base);
        if shape == "custom" {
            if !f.get("primitives").present() {
                self.warn("Custom pad missing primitives; showing anchor only");
            }
            let mut scratch = Vec::new();
            for primitive in f.get("primitives").entries() {
                if self.cancelled() {
                    return None;
                }
                // KiCad's measurement / bounding-box helpers aren't copper.
                if matches!(primitive.key, "gr_bbox" | "gr_vector") {
                    continue;
                }
                scratch.clear();
                scratch.extend(primitive.entries());
                if self
                    .draw(primitive, Fields(&scratch), xf, true, out)
                    .is_none()
                {
                    self.warn(&format!(
                        "Skipped unsupported or malformed custom pad primitive {:.48}",
                        primitive.key
                    ));
                }
            }
        }
        Some(())
    }
}
