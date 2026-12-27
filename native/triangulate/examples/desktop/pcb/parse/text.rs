use super::super::gpu::font;
use super::super::TextStyle;
use super::{
    decoded, geometry::stroke_path, object, outline, Expr, Fields, Kind, Pt, Reader, Shape,
    Transform,
};
use std::{borrow::Cow, collections::HashMap};

const LIMIT: usize = 65536;
const POINTS: usize = 1 << 18; // of the glyphs in one knocked out text

/// Text variables stored in the board itself. Nothing is read from a project,
/// the environment or the clock.
#[derive(Default, Clone)]
pub(super) struct Variables {
    board: HashMap<String, String>,
    layers: HashMap<String, String>, // user names that differ
    fields: (Option<usize>, HashMap<String, String>), // of the last footprint asked
}

impl Variables {
    pub fn forget(&mut self) {
        self.fields = Default::default();
    }
}

// Title block entries always exist, if only empty.
fn title(key: &str) -> bool {
    matches!(key, "TITLE" | "ISSUE_DATE" | "REVISION" | "COMPANY")
        || key
            .strip_prefix("COMMENT")
            .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
}

// `{slash}` and friends stand for characters KiCad reserves in names.
fn unescape(text: &str) -> Cow<'_, str> {
    if !text.contains('{') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.bytes().take(12).position(|b| b == b'}');
        let plain = match end.map(|end| &rest[1..end]) {
            _ if out.ends_with(['$', '~', '^', '_', '@']) => None,
            Some("slash") => Some('/'),
            Some("backslash") => Some('\\'),
            Some("space") => Some(' '),
            Some("colon") => Some(':'),
            Some("comma") => Some(','),
            Some("bar") => Some('|'),
            Some("lt") => Some('<'),
            Some("gt") => Some('>'),
            Some("quote") => Some('\''),
            Some("dblquote") => Some('"'),
            Some("brace") => Some('{'),
            Some("tab") => Some('\t'),
            Some("return") => Some('\n'),
            _ => None,
        };
        match (plain, end) {
            (Some(c), Some(end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            _ => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.into()
}

fn corners(points: impl IntoIterator<Item = Pt>, margin: i64) -> [Pt; 4] {
    let mut b = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
    for [x, y] in points {
        b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
    let [x0, y0, x1, y1] = [b[0] - margin, b[1] - margin, b[2] + margin, b[3] + margin];
    [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

// Everything else a footprint's text can refer to, by the name it uses.
fn part_fields(items: &[Expr<'_>]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for e in items {
        let mut words = e.words().filter(|w| *w != "private").map(decoded);
        let Some(name) = words.next() else {
            continue;
        };
        if e.key == "property" {
            if let Some(value) = words.next() {
                out.insert(name.into_owned(), unescape(&value).into_owned());
            }
        } else if e.key == "pad" && !name.is_empty() {
            if let Some(net) = e.field("net").words().last() {
                let net = decoded(net);
                let short = net.rsplit('/').next().unwrap_or(&net);
                out.insert(format!("SHORT_NET_NAME({name})"), short.to_owned());
                out.insert(format!("NET_NAME({name})"), net.into_owned());
            }
            let pin = e.field("pinfunction");
            if pin.present() {
                out.insert(
                    format!("PIN_NAME({name})"),
                    decoded(pin.first()).into_owned(),
                );
            }
        }
    }
    out
}

impl Reader<'_> {
    pub(super) fn variables(&mut self, e: Expr<'_>) {
        let vars = &mut self.vars;
        let mut set = |key: &str, value: &str| {
            vars.board
                .insert(key.to_owned(), decoded(value).into_owned());
        };
        match e.key {
            "property" => {
                let mut words = e.words();
                if let (Some(key), Some(value)) = (words.next(), words.next()) {
                    let key = decoded(key);
                    if !title(&key) {
                        set(&key, value);
                    }
                }
            }
            "title_block" => {
                for field in e.entries() {
                    let mut words = field.words();
                    let value = words.next().unwrap_or_default();
                    match field.key {
                        "title" => set("TITLE", value),
                        "date" => set("ISSUE_DATE", value),
                        "rev" => set("REVISION", value),
                        "company" => set("COMPANY", value),
                        "comment" => set(
                            &format!("COMMENT{value:.2}"),
                            words.next().unwrap_or_default(),
                        ),
                        _ => (),
                    }
                }
            }
            "layers" => {
                for layer in e.entries() {
                    let mut words = layer.words();
                    if let (Some(name), Some(user)) = (words.next(), words.nth(1)) {
                        vars.layers
                            .insert(decoded(name).into_owned(), decoded(user).into_owned());
                    }
                }
            }
            _ => (),
        }
    }

    fn variable(
        &mut self,
        key: &str,
        siblings: &[Expr<'_>],
        component: Option<usize>,
        layer: usize,
    ) -> Option<String> {
        if key == "LAYER" {
            let name = &self.board.layers[layer];
            return Some(self.vars.layers.get(name).unwrap_or(name).clone());
        }
        if title(key) {
            return Some(self.vars.board.get(key).cloned().unwrap_or_default());
        }
        if let Some(id) = component {
            let part = &self.board.components[id];
            let (library, name) = part
                .footprint
                .split_once(':')
                .unwrap_or(("", &part.footprint));
            match key {
                "REFERENCE" => return Some(unescape(&part.reference).into_owned()),
                "VALUE" => return Some(unescape(&part.value).into_owned()),
                "FOOTPRINT_NAME" => return Some(name.to_owned()),
                "FOOTPRINT_LIBRARY" => return Some(library.to_owned()),
                _ => (),
            }
            if self.vars.fields.0 != Some(id) {
                self.vars.fields = (Some(id), part_fields(siblings));
            }
            if let Some(value) = self.vars.fields.1.get(key) {
                return Some(value.clone());
            }
        }
        self.vars.board.get(key).cloned()
    }

    // Values may refer to further variables. Bound both nesting and the total
    // number of substitutions; what remains, and unknown names, stay verbatim.
    fn expand(
        &mut self,
        text: &str,
        siblings: &[Expr<'_>],
        component: Option<usize>,
        layer: usize,
        depth: usize,
        budget: &mut usize,
    ) -> Option<String> {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find("${") {
            let (prefix, tail) = rest.split_at(at);
            let Some(end) = tail.find('}') else {
                break;
            };
            let (whole, more) = tail.split_at(end + 1);
            let key = &whole[2..end];
            if let Some(prefix) = prefix.strip_suffix('\\') {
                out.push_str(prefix); // an escaped reference is literal
                out.push_str(whole);
            } else {
                out.push_str(prefix);
                let value = if key.is_empty() {
                    Some(String::new())
                } else if depth == 6 || *budget == 0 {
                    None
                } else {
                    self.variable(key, siblings, component, layer)
                };
                match value {
                    Some(value) if value.contains("${") => {
                        *budget -= 1;
                        let value =
                            self.expand(&value, siblings, component, layer, depth + 1, budget)?;
                        out.push_str(&value);
                    }
                    Some(value) => out.push_str(&value),
                    None => out.push_str(whole),
                }
            }
            if out.len() > LIMIT {
                return None;
            }
            rest = more;
        }
        out.push_str(rest);
        Some(out)
    }

    // Break lines at spaces the way KiCad fills a text box. What doesn't fit
    // starts a line and swallows the spaces before it, but nothing is broken
    // without a space, and markup runs count as part of a word.
    fn wrap(&self, text: &str, size: Pt, width: f64) -> Option<String> {
        let space = font::advance(" ", size, self.cancel).ok()?;
        let mut out = String::with_capacity(text.len() + 16);
        for (row, line) in text.lines().enumerate() {
            if row > 0 {
                out.push('\n');
            }
            let mut runs = font::markup(line);
            runs.sort_unstable();
            let mut runs = runs.into_iter().peekable();
            // Spaces since the last word, and how many of them to write.
            let (mut i, mut used, mut spaces, mut shown) = (0, 0., 0, 0);
            while i < line.len() {
                let blank = line[i..].len() - line[i..].trim_start_matches(' ').len();
                i += blank;
                // Quirk: one space at most is kept in front of a markup run.
                let count = match runs.peek() {
                    Some(run) if run[0] == i + 1 => blank.min(1),
                    _ => blank,
                };
                for _ in 0..count {
                    if spaces > 0 && used + (spaces + 1) as f64 * space > width {
                        out.push('\n');
                        (used, spaces, shown) = (0., 0, count);
                    }
                    spaces += 1;
                }
                shown = count - shown;
                let start = i;
                let mut marked = false;
                while i < line.len() && !line[i..].starts_with(' ') {
                    marked = false;
                    let next = runs.peek().map_or(line.len(), |run| run[0] - 1);
                    if i < next {
                        i += line[i..next].find(' ').unwrap_or(next - i);
                    } else if let Some([_, end]) = runs.next() {
                        i = end + 1;
                        marked = true;
                        while runs.next_if(|run| run[0] < i).is_some() {} // nested
                    }
                }
                if i == start {
                    break;
                }
                let mut wide = font::advance(&line[start..i], size, self.cancel).ok()?;
                if marked && i < line.len() {
                    wide += space; // another quirk of spaces after a run
                }
                if spaces > 0 && used + spaces as f64 * space + wide > width {
                    out.push('\n');
                    used = 0.;
                } else if shown > 0 {
                    out.extend(std::iter::repeat_n(' ', shown));
                    used += spaces as f64 * space;
                }
                (spaces, shown) = (0, 0);
                out.push_str(&line[start..i]);
                used += wide;
            }
        }
        Some(out)
    }

    pub(super) fn text(
        &mut self,
        e: Expr<'_>,
        f: Fields<'_, '_>,
        xf: Transform,
        component: Option<usize>,
    ) -> Option<()> {
        self.text_among(e, f, &[], xf, component)
    }

    /// Text that may refer to the other `siblings` of its footprint.
    pub(super) fn text_among(
        &mut self,
        e: Expr<'_>,
        f: Fields<'_, '_>,
        siblings: &[Expr<'_>],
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
        let mut args = e.words().filter(|w| *w != "private");
        if matches!(e.key, "fp_text" | "property") {
            args.next()?;
        }
        let raw = args.find(|s| *s != "locked")?;
        let layers = self.layers(f)?;
        let raw = decoded(raw);
        let mut text = unescape(&raw).into_owned();
        if text.contains('%') {
            // KiCad 5 spellings, still accepted.
            text = text.replace("%R", "${REFERENCE}").replace("%V", "${VALUE}");
        }
        if text.contains("${") {
            text = self.expand(&text, siblings, component, layers[0], 0, &mut 256)?;
        }
        if text.len() > LIMIT {
            return None;
        }
        let boxed = e.key.ends_with("_box");
        if text.is_empty() && !boxed {
            return Some(());
        }
        let face = effects.field("font");
        let fonts: Vec<_> = face.entries().collect();
        let fonts = Fields(&fonts);
        // KiCad font size is (height width), unlike pads and rectangles.
        let size = fonts.get("size");
        let [h, w] = if size.present() {
            size.pair()?
        } else {
            [1_000_000; 2]
        };
        if w <= 0 || h <= 0 {
            return None;
        }
        let size = [w, h];
        let stored = fonts.get("thickness").nm().unwrap_or(0).max(0);
        let mut item = object(Kind::Text, layers, 0, component);
        let bold = fonts.flag("bold");
        item.width = font::pen(size, stored, bold);
        let mut style = TextStyle {
            italic: fonts.flag("italic"),
            line_spacing: (fonts.get("line_spacing").number())
                .unwrap_or(1.)
                .clamp(0., 10.),
            ..TextStyle::default()
        };
        let mut mirror = false;
        for word in effects.field("justify").words() {
            match word {
                "left" => style.align[0] = -1,
                "right" => style.align[0] = 1,
                "top" => style.align[1] = -1,
                "bottom" => style.align[1] = 1,
                "mirror" => mirror = true,
                _ => (),
            }
        }
        let mut plate = None; // the background of knocked out text
        let (at, angle, stored_angle) = if boxed {
            let angle = xf.angle + f.get("angle").number().unwrap_or(0.);
            let corners = self.text_box(f, xf, angle)?;
            let border = f.get("stroke").field("width").nm().unwrap_or(0).max(0);
            if border > 0 && f.get("border").first() != "no" {
                if !matches!(
                    f.get("stroke").field("type").first(),
                    "" | "default" | "solid"
                ) {
                    self.warn("Dashed strokes displayed as solid");
                }
                stroke_path(&mut item.shapes, &corners, border);
            }
            plate = Some(corners.to_vec());
            // Work upright, about the first corner.
            let turn = Transform::new(corners[0], angle);
            let back = Transform::new([0; 2], -angle);
            let [width, height] =
                back.apply([corners[2][0] - corners[0][0], corners[2][1] - corners[0][1]]);
            let margins = f.get("margins");
            let mut margin = [border / 2 + h * 3 / 4; 4]; // left, top, right, bottom
            if margins.present() {
                let mut words = margins.words();
                for m in &mut margin {
                    *m = super::nm(words.next()?)?;
                }
            }
            let [left, top, right, bottom] = margin;
            // Unless it is horizontal, KiCad fits text to the other two margins.
            let sides = if angle % 180. == 0. {
                left + right
            } else {
                top + bottom
            };
            let room = (width - sides - item.width) as f64;
            text = self.wrap(&text, size, room)?;
            // Centered text ignores the margins, even uneven ones.
            let place = |align: i8, start: i64, size: i64, end: i64| match align {
                -1 => start,
                0 => size / 2,
                _ => size - end,
            };
            let across = if mirror {
                -style.align[0]
            } else {
                style.align[0]
            };
            let at = turn.apply([
                place(across, left, width, right),
                place(style.align[1], top, height, bottom),
            ]);
            (at, angle, angle)
        } else {
            // fp_text and properties use local positions but absolute angles.
            let pos = f.get("at");
            let (local, stored) = pos.at()?;
            let mut angle = stored;
            if component.is_some() && !f.flag("unlocked") && !pos.words().any(|w| w == "unlocked") {
                angle = angle.rem_euclid(180.);
                if angle > 90. {
                    angle -= 180.;
                }
            }
            (xf.apply(local), angle, stored)
        };
        if !text.is_empty() {
            // Outline fonts come with the exact contours KiCad last drew. They
            // stay valid for this text, however its own font wraps in a box.
            let cache = f.get("render_cache");
            let mut words = cache.words();
            let mut contours: Option<Vec<Vec<Pt>>> = None;
            if cache.present()
                && words
                    .next()
                    .is_some_and(|s| decoded(s).split_whitespace().eq(text.split_whitespace()))
                && words
                    .next()
                    .and_then(|a| a.parse().ok())
                    .is_some_and(|a: f64| {
                        let turn = |b: f64| (a - b + 1.).rem_euclid(360.);
                        (turn(angle) - 1.).abs() < 0.01 || (turn(stored_angle) - 1.).abs() < 0.01
                    })
            {
                contours = self.cached(cache);
            }
            if contours.is_none()
                && (cache.present() || !matches!(fonts.get("face").first(), "" | "KiCad Font"))
            {
                self.warn("Custom fonts displayed with the viewer font");
            }
            let mut label = Shape::Text {
                at,
                size,
                angle,
                mirror,
                style,
                text,
            };
            if f.get("layer").words().any(|s| s == "knockout") || f.flag("knockout") {
                // Only here, KiCad places text by a pen it neither caps nor
                // thickens for bold.
                let pen = if stored > 0 { stored } else { item.width };
                let pen = if bold { pen * 5 / 8 } else { pen };
                match self.knock_out(&label, item.width, pen, plate, contours.as_deref()) {
                    Some(cut) => contours = Some(cut),
                    None => self.warn("Knockout text displayed as ordinary text"),
                }
            }
            if let (Some(contours), Shape::Text { style, .. }) = (contours, &mut label) {
                style.outlined = true;
                item.shapes.extend(contours.into_iter().map(Shape::Polygon));
            }
            item.shapes.push(label);
        }
        if !item.shapes.is_empty() {
            self.board.objects.push(item);
        }
        Some(())
    }

    // The glyphs cut out of their surroundings, as contours on the board.
    fn knock_out(
        &self,
        label: &Shape,
        width: i64,
        pen: i64,
        plate: Option<Vec<Pt>>,
        outlines: Option<&[Vec<Pt>]>,
    ) -> Option<Vec<Vec<Pt>>> {
        let Shape::Text {
            at,
            size,
            angle,
            mirror,
            style,
            ref text,
        } = *label
        else {
            return None;
        };
        let ink = if let Some(outlines) = outlines {
            outlines.to_vec()
        } else {
            // Consecutive strokes of a glyph start where the last one ended.
            let mut lines: Vec<Vec<Pt>> = Vec::new();
            let mut last = [f64::NAN; 2];
            font::strokes(
                at,
                size,
                angle,
                mirror,
                style,
                pen,
                text,
                self.cancel,
                |a, b| {
                    let [p, q] = [a, b].map(|p| p.map(|v| v.round() as i64));
                    match lines.last_mut().filter(|_| a == last) {
                        Some(line) => line.push(q),
                        None => lines.push(vec![p, q]),
                    }
                    last = b;
                },
            )
            .ok()?;
            let pen = outline::pen(width);
            lines
                .iter()
                .map(|line| outline::trace(&pen, line))
                .collect()
        };
        if ink.is_empty() || ink.iter().map(Vec::len).sum::<usize>() > POINTS {
            return None;
        }
        let plate = plate.unwrap_or_else(|| {
            // The upright bounds of the ink and a measured margin.
            let back = Transform::new([0; 2], -angle);
            let turn = Transform::new([0; 2], angle);
            let ink = ink.iter().flatten().map(|&p| back.apply(p));
            corners(ink, (size[1] / 9).max(width / 2))
                .map(|p| turn.apply(p))
                .to_vec()
        });
        outline::cut(plate, ink)
    }

    // Corners on the board, starting at the upper left one of the upright box.
    fn text_box(&self, f: Fields<'_, '_>, xf: Transform, angle: f64) -> Option<[Pt; 4]> {
        let back = Transform::new([0; 2], -angle);
        let points = f.get("pts");
        if points.present() {
            let p = self.points(points, xf)?;
            if p.len() < 4 || p.len() > 4096 {
                return None;
            }
            let turn = Transform::new([0; 2], angle);
            return Some(corners(p.into_iter().map(|p| back.apply(p)), 0).map(|p| turn.apply(p)));
        }
        let ends = [f.get("start").pair()?, f.get("end").pair()?];
        let quarter = f.get("angle").number().unwrap_or(0.).rem_euclid(360.) / 90.;
        if quarter.fract() == 0. && self.board.version <= 20260206 {
            // Up to KiCad 10 the rectangle is stored as it lies on the board.
            let mut lying = corners(ends, 0);
            lying.rotate_left((4 - quarter as usize % 4) % 4);
            return Some(lying.map(|p| xf.apply(p)));
        }
        let upright = corners(ends, 0);
        let [[a, b], _, [c, d], _] = upright;
        let center = [a + (c - a) / 2, b + (d - b) / 2];
        let turn = Transform::new(center, angle - xf.angle);
        Some(upright.map(|p| xf.apply(turn.apply([p[0] - center[0], p[1] - center[1]]))))
    }

    // Each polygon is an outline followed by any holes. Fonts do contain
    // specks without an area.
    fn cached(&self, cache: Expr<'_>) -> Option<Vec<Vec<Pt>>> {
        let mut out = Vec::new();
        for polygon in cache.entries().filter(|e| e.key == "polygon") {
            let mut contours = Vec::new();
            for pts in polygon.entries().filter(|e| e.key == "pts") {
                contours.push(self.points(pts, Transform::identity())?);
            }
            out.push(outline::fracture(contours)?);
            if outline::area(&out[out.len() - 1]) == 0 {
                out.pop();
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
