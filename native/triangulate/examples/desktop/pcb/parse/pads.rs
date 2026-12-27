use super::{
    aperture::{grow, offset_convex, shrink, tenting, Margin},
    decoded, nm, object, Expr, Fields, Kind, Object, Pt, Reader, Shape, Transform,
};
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

// Whether a round pad is no larger than its hole.
fn inside([w, h]: Pt, (a, b, d): (Pt, Pt, i64)) -> bool {
    let length = ((b[0] - a[0]) as f64).hypot((b[1] - a[1]) as f64).round() as i64;
    w.min(h) <= d && w.max(h) <= d + length
}

// A chamfer can coexist with round corners on the same pad. The scene has
// no mixed-corner rect, so emit a single contour, not an overlapping rect.
fn chamfered(xf: Transform, [w, h]: Pt, r: i64, cut: i64, corners: Expr<'_>) -> Vec<Pt> {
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
    out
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
            contact.number = decoded(args.next()?).into_owned();
            contact.kind = args.next()?.to_owned();
            contact.function =
                decoded(f.get("pinfunction").words().next().unwrap_or_default()).into_owned();
            contact.electrical =
                decoded(f.get("pintype").words().next().unwrap_or_default()).into_owned();
            drilled = matches!(contact.kind.as_str(), "thru_hole" | "np_thru_hole");
            shape = args.next()?;
        }
        item.drill = drill(f.get("drill"), xf);
        match item.drill {
            Some(hole) if contact.kind == "np_thru_hole" => {
                // Usually there is no copper outside the hole at all.
                let round = matches!(shape, "circle" | "oval") && !f.get("padstack").present();
                if round && f.get("size").pair().is_some_and(|size| inside(size, hole)) {
                    contact.bare = item.layers.clone();
                    contact.bare.retain(|&id| self.is(id, ".Cu"));
                }
            }
            Some(_) => contact.bare = self.removable(&item, f),
            None => (),
        }
        item.contact = Some(std::sync::Arc::new(contact));
        if drilled && item.drill.is_none() {
            self.warn("Missing or malformed drill; showing outer shape only");
        }

        let start = self.board.objects.len();
        let copper = item.layers.iter().any(|&id| self.is(id, ".Cu"));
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
                let mut variant = object(kind, selected.clone(), net, component);
                variant.contact.clone_from(&item.contact);
                variant.drill = item.drill;
                let sub: Vec<_> = entry.entries().collect();
                let part = Fields(&sub);
                let name = part.get("shape").first();
                let name = if name.is_empty() { shape } else { name };
                if self.pad_layers(variant, xf, name, part, copper).is_none() {
                    self.warn("Invalid padstack override; using main shape");
                    continue;
                }
                item.layers.retain(|id| !selected.contains(id));
            }
        }
        if !item.layers.is_empty() {
            self.pad_layers(item, xf, shape, f, copper)?;
        }
        if via {
            self.via_openings(start, tenting(f.get("tenting")));
        }
        // Count the item once, whatever its number of layer variants.
        for (i, item) in self.board.objects[start..].iter_mut().enumerate() {
            item.secondary = i != 0;
        }
        Some(())
    }

    fn is(&self, layer: usize, suffix: &str) -> bool {
        self.board.layers[layer].ends_with(suffix)
    }

    // Layers whose ring KiCad drops unless something connects there. Whether
    // anything does is only known once the whole board is read: see rings.rs.
    fn removable(&self, item: &Object, f: Fields<'_, '_>) -> Vec<usize> {
        let ends = f.flag("keep_end_layers"); // implies removal elsewhere
        if !ends && !f.flag("remove_unused_layers") && !f.flag("remove_unused_layer") {
            return Vec::new();
        }
        let mut layers = item.layers.clone();
        layers.retain(|&id| self.is(id, ".Cu"));
        if ends && item.kind == Kind::Via {
            layers.pop();
            layers.drain(..layers.len().min(1));
        } else if ends {
            layers.retain(|&id| self.board.layers[id].starts_with("In"));
        }
        let zones = f.get("zone_layer_connections");
        for name in zones.words() {
            layers.retain(|&id| self.board.layers[id] != super::unquote(name));
        }
        if !zones.present() && !layers.is_empty() {
            layers.push(super::rings::UNKNOWN_ZONES);
        }
        layers
    }

    // Openings share the copper outline unless a clearance applies. Pads
    // that exist only as an opening are drawn at their stored size.
    fn pad_layers(
        &mut self,
        mut item: Object,
        xf: Transform,
        shape: &str,
        f: Fields<'_, '_>,
        copper: bool,
    ) -> Option<()> {
        let mut margins = self.margins.read(f);
        if !copper || item.kind == Kind::Via {
            margins = Default::default();
        }
        let mut openings = Vec::new();
        for (suffix, margin) in [
            (".Mask", Margin::Mask(margins.mask)),
            (".Paste", Margin::Paste(margins.paste, margins.ratio)),
        ] {
            if matches!(margin, Margin::Mask(0)) || margin == Margin::Paste(0, 0.) {
                continue;
            }
            let layers: Vec<_> = item
                .layers
                .iter()
                .copied()
                .filter(|&id| self.is(id, suffix))
                .collect();
            if layers.is_empty() {
                continue;
            }
            item.layers.retain(|id| !layers.contains(id));
            let mut opening = object(item.kind, layers, item.net, item.component);
            opening.contact.clone_from(&item.contact);
            opening.drill = item.drill;
            self.pad_shape(&mut opening, xf, shape, f, margin)?;
            openings.push(opening);
        }
        let main = !item.layers.is_empty();
        if main {
            self.pad_shape(&mut item, xf, shape, f, Margin::None)?;
            self.board.objects.push(item);
        }
        // An opening can shrink to nothing. Keep the pad itself countable.
        let mut placed = main;
        openings.sort_by_key(|o| o.shapes.is_empty());
        for opening in openings {
            if !placed || !opening.shapes.is_empty() {
                self.board.objects.push(opening);
            }
            placed = true;
        }
        Some(())
    }

    // Vias are covered by solder mask unless they or the board say otherwise.
    fn via_openings(&mut self, start: usize, covered: [Option<bool>; 2]) {
        let mut openings: Vec<Object> = Vec::new();
        for (side, &(copper, mask)) in [("F.Cu", "F.Mask"), ("B.Cu", "B.Mask")].iter().enumerate() {
            if !covered[side].map_or(self.setup.open[side], |yes| !yes) {
                continue;
            }
            let Some(mask) = self.board.layers.iter().position(|s| s == mask) else {
                continue;
            };
            let on = |o: &&Object| o.layers.iter().any(|&id| self.board.layers[id] == copper);
            let Some(ring) = self.board.objects[start..].iter().find(on) else {
                continue;
            };
            let width = ring.width + 2 * self.setup.margins.mask.max(-ring.width / 2);
            if width <= 0 {
                continue;
            }
            if let Some(same) = openings.iter_mut().find(|o| o.width == width) {
                same.layers.push(mask);
                same.layers.sort_unstable();
                continue;
            }
            let mut opening = object(Kind::Via, vec![mask], ring.net, ring.component);
            opening.contact.clone_from(&ring.contact);
            opening.drill = ring.drill;
            opening.width = width;
            let center = ring.contact.as_ref().map_or([0; 2], |c| c.at);
            opening.shapes.push(Shape::Stroke(center, center, width));
            openings.push(opening);
        }
        self.board.objects.append(&mut openings);
    }

    fn pad_shape(
        &mut self,
        item: &mut Object,
        mut xf: Transform,
        shape: &str,
        f: Fields<'_, '_>,
        margin: Margin,
    ) -> Option<()> {
        let nominal = if item.kind == Kind::Via {
            item.width = f.get("size").nm()?;
            [item.width; 2]
        } else {
            f.get("size").pair()?
        };
        if nominal[0] <= 0 || nominal[1] <= 0 {
            return None;
        }
        let growth = margin.of(nominal);
        let size = [0, 1].map(|j| nominal[j] + 2 * growth[j]);
        let [w, h] = size;
        if shape != "custom" && (w <= 0 || h <= 0) {
            return Some(()); // the opening shrank to nothing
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
        // A custom pad is assembled at its nominal size and offset as a whole.
        let ([w, h], [dx, dy]) = if shape == "custom" {
            (nominal, [0; 2])
        } else {
            (size, growth)
        };
        let out = &mut item.shapes;
        let base = match anchor {
            "circle" => Shape::Stroke(center, center, w),
            "oval" => {
                let (a, b, d) = capsule(xf, [w, h]);
                Shape::Stroke(a, b, d)
            }
            "rect" | "roundrect" | "chamfered_rect" => {
                let ratio = f
                    .get("roundrect_rratio")
                    .number()
                    .unwrap_or(if anchor == "roundrect" { 0.25 } else { 0. });
                let cut_ratio = f.get("chamfer_ratio").number().unwrap_or(0.);
                let corners = f.get("chamfer");
                let part = |side: i64, ratio: f64| {
                    ((side as f64 * ratio).round() as i64).clamp(0, side / 2)
                };
                let shortest = w.min(h);
                if corners.present() && part(shortest, cut_ratio) > 0 {
                    // Equal growth rounds the cut corners. Otherwise KiCad
                    // applies the same ratios to the new size.
                    let even = dx == dy && dx > 0;
                    let [w, h] = if even { nominal } else { [w, h] };
                    let shortest = w.min(h);
                    let (r, cut) = (part(shortest, ratio), part(shortest, cut_ratio));
                    let points = chamfered(xf, [w, h], r, cut, corners);
                    Shape::Polygon(if even {
                        offset_convex(&points, dx)
                    } else {
                        points
                    })
                } else {
                    let radius = if ratio <= 0. {
                        dx.max(0)
                    } else if dx == dy {
                        part(nominal[0].min(nominal[1]), ratio) + dx
                    } else {
                        part(shortest, ratio)
                    };
                    Shape::Rect {
                        center,
                        size: [w, h],
                        angle,
                        radius: radius.clamp(0, shortest / 2),
                    }
                }
            }
            "trapezoid" => {
                // rect_delta.x tapers the vertical edges, .y the horizontal ones.
                let [u, v] = f.get("rect_delta").pair().unwrap_or_default();
                let (x, y, u, v) = (nominal[0] / 2, nominal[1] / 2, u / 2, v / 2);
                let corners = [
                    [-x + v, -y - u],
                    [x - v, -y + u],
                    [x + v, y - u],
                    [-x - v, y + u],
                ]
                .map(|p| xf.apply(p));
                if dx == 0 {
                    Shape::Polygon(corners.to_vec())
                } else {
                    let points = offset_convex(&corners, dx);
                    if points.is_empty() {
                        return Some(());
                    }
                    Shape::Polygon(points)
                }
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
            match growth[0] {
                0 => (),
                d if d > 0 => grow(&mut item.shapes, d),
                d => match shrink(&item.shapes, -d, &mut self.budget) {
                    Some(rest) => item.shapes = rest,
                    None => self.warn("Complex custom pads keep their full size on mask or paste"),
                },
            }
        }
        Some(())
    }
}
