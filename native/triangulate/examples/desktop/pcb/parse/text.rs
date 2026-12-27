use super::{
    decoded, geometry::stroke_path, object, Component, Expr, Fields, Kind, Reader, Shape, Transform,
};

// Don't recursively expand user-supplied variables or read outside the board.
fn expand(text: String, part: Option<&Component>, layer: &str) -> Option<String> {
    if let Some(p) = part {
        match text.as_str() {
            "%R" => return Some(p.reference.clone()),
            "%V" => return Some(p.value.clone()),
            _ => (),
        }
    }
    if !text.contains("${") {
        return Some(text);
    }
    let mut result = String::new();
    let mut rest = text.as_str();
    while let Some((prefix, tail)) = rest.split_once("${") {
        let Some((key, more)) = tail.split_once('}') else {
            break;
        };
        result.push_str(prefix);
        match (key, part) {
            ("REFERENCE", Some(p)) => result.push_str(&p.reference),
            ("VALUE", Some(p)) => result.push_str(&p.value),
            ("LAYER", _) => result.push_str(layer),
            _ => result.push_str(&rest[prefix.len()..rest.len() - more.len()]),
        }
        if result.len() > 65536 {
            return None;
        }
        rest = more;
    }
    result.push_str(rest);
    Some(result)
}

impl Reader<'_> {
    pub(super) fn text(
        &mut self,
        e: Expr<'_>,
        f: Fields<'_, '_>,
        xf: Transform,
        component: Option<usize>,
    ) -> Option<()> {
        if e.key == "property" && !f.get("at").present() {
            return Some(());
        }
        let effects = f.get("effects");
        if f.flag("hide")
            || effects.entries().any(|a| {
                (a.key == "hide" && !matches!(a.first(), "no" | "false" | "0"))
                    || (!a.present() && a.first() == "hide")
            })
        {
            return Some(());
        }
        let mut args = e.words();
        if matches!(e.key, "fp_text" | "property") {
            args.next()?;
        }
        let raw = args.find(|s| *s != "locked")?;
        let layers = self.layers(f)?;
        let text = expand(
            decoded(raw).into_owned(),
            component.map(|i| &self.board.components[i]),
            &self.board.layers[layers[0]],
        )?;
        if text.len() > 65536 {
            return None;
        }
        let boxed = e.key.ends_with("_box");
        if text.is_empty() && !boxed {
            return Some(());
        }
        let font = effects.field("font");
        if !matches!(font.field("face").first(), "" | "KiCad Font")
            || f.get("render_cache").present()
        {
            self.warn("Custom fonts displayed with the viewer font");
        }
        // KiCad font size is (height width), unlike pads and rectangles.
        let size = font.field("size");
        let [h, w] = if size.present() {
            size.pair()?
        } else {
            [1_000_000; 2]
        };
        if w <= 0 || h <= 0 {
            return None;
        }
        if f.get("layer").words().any(|s| s == "knockout") || f.flag("knockout") {
            self.warn("Knockout text displayed as ordinary text");
        }
        let mut item = object(Kind::Text, layers, 0, component);
        item.width = font.field("thickness").nm().unwrap_or(0).max(0);
        let justify = effects.field("justify");
        let mirror = justify.words().any(|s| s == "mirror");
        let (at, angle) = if boxed {
            let p = if f.get("pts").present() {
                self.points(f.get("pts"), xf)?
            } else {
                let [a, b] = f.get("start").pair()?;
                let [c, d] = f.get("end").pair()?;
                [[a, b], [c, b], [c, d], [a, d]]
                    .map(|p| xf.apply(p))
                    .to_vec()
            };
            if p.len() < 4 {
                return None;
            }
            let center = [(p[0][0] + p[2][0]) / 2, (p[0][1] + p[2][1]) / 2];
            if f.get("border").first() != "no" {
                let width = f.get("stroke").field("width").nm().unwrap_or(0);
                stroke_path(&mut item.shapes, &p, width);
            }
            self.warn("Text boxes displayed centered without automatic wrapping");
            (center, xf.angle + f.get("angle").number().unwrap_or(0.))
        } else {
            // fp_text and properties use local positions but absolute angles.
            let pos = f.get("at");
            let (local, mut angle) = pos.at()?;
            if component.is_some() && !f.flag("unlocked") && !pos.words().any(|w| w == "unlocked") {
                angle = angle.rem_euclid(180.);
                if angle > 90. {
                    angle -= 180.;
                }
            }
            // Shape::Text is centered. Use nominal cell advances for edge
            // justification; actual glyph metrics are renderer-dependent.
            let mut offset = [0, 0];
            for word in justify.words() {
                match word {
                    "left" | "right" => {
                        let count = text
                            .lines()
                            .map(|line| line.chars().count())
                            .max()
                            .unwrap_or(0) as i64;
                        offset[0] = w * count / 2 * if (word == "left") ^ mirror { 1 } else { -1 };
                    }
                    "top" | "bottom" => {
                        offset[1] =
                            h * text.lines().count() as i64 / 2 * if word == "top" { 1 } else { -1 }
                    }
                    _ => (),
                }
            }
            (Transform::new(xf.apply(local), angle).apply(offset), angle)
        };
        if !text.is_empty() {
            item.shapes.push(Shape::Text {
                at,
                size: [w, h],
                angle,
                mirror,
                style: Default::default(),
                text,
            });
        }
        if !item.shapes.is_empty() {
            self.board.objects.push(item);
        }
        Some(())
    }
}
