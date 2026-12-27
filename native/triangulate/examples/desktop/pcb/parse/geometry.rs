use super::{
    aperture::{grow, shrink},
    object,
    stroke::{dashed, hatched},
    Expr, Fields, Kind, Object, Pt, Reader, Shape,
};
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

#[derive(Clone, Copy)]
pub(super) struct Transform {
    pub origin: Pt,
    pub angle: f64,
    sin: f64,
    cos: f64,
}

impl Transform {
    pub fn identity() -> Self {
        Self::new([0, 0], 0.)
    }
    pub fn new(origin: Pt, angle: f64) -> Self {
        let (sin, cos) = match angle.rem_euclid(360.) {
            0. => (0., 1.),
            90. => (1., 0.),
            180. => (0., -1.),
            270. => (-1., 0.),
            a => a.to_radians().sin_cos(),
        };
        Self {
            origin,
            angle,
            sin,
            cos,
        }
    }
    pub fn apply(self, [x, y]: Pt) -> Pt {
        // Positive angles are CCW, but board Y increases downwards. Rotate
        // about the local origin and round once, *before* integer translation.
        let [dx, dy] = if self.angle == 0. {
            [x, y]
        } else {
            [
                (self.cos * x as f64 + self.sin * y as f64).round() as i64,
                (self.cos * y as f64 - self.sin * x as f64).round() as i64,
            ]
        };
        [self.origin[0] + dx, self.origin[1] + dy]
    }
}

pub(super) fn stroke_path(out: &mut Vec<Shape>, p: &[Pt], width: i64) {
    if width <= 0 || p.len() < 2 {
        return;
    }
    for i in 0..p.len() {
        let a = p[i];
        let b = p[(i + 1) % p.len()];
        if a != b {
            out.push(Shape::Stroke(a, b, width));
        }
    }
}

pub(super) fn circle(out: &mut Vec<Shape>, [x, y]: Pt, radius: i64, width: i64, fill: bool) {
    if fill || width >= 2 * radius {
        out.push(Shape::Stroke([x, y], [x, y], 2 * radius + width));
    } else {
        // From angle zero onwards, where the dashes of a circle start.
        let (left, right) = ([x - radius, y], [x + radius, y]);
        out.push(Shape::Arc(right, [x, y + radius], left, width));
        out.push(Shape::Arc(left, [x, y - radius], right, width));
    }
}

fn rect(
    out: &mut Vec<Shape>,
    xf: Transform,
    f: Fields<'_, '_>,
    width: i64,
    fill: bool,
) -> Option<()> {
    let [a, b] = f.get("start").pair()?;
    let [c, d] = f.get("end").pair()?;
    let [w, h] = [(a - c).abs(), (b - d).abs()];
    let r = f.get("radius").nm().unwrap_or(0).clamp(0, w.min(h) / 2);
    if fill {
        // A filled rectangle with a round pen is another rounded rectangle.
        out.push(Shape::Rect {
            center: xf.apply([(a + c) / 2, (b + d) / 2]),
            size: [w + width, h + width],
            angle: xf.angle,
            radius: r + width / 2,
        });
    } else if r == 0 {
        stroke_path(
            out,
            &[[a, b], [c, b], [c, d], [a, d]].map(|p| xf.apply(p)),
            width,
        );
    } else {
        let k = (r as f64 * FRAC_1_SQRT_2).round() as i64;
        let x = a.min(c);
        let y = b.min(d);
        let mut prev = xf.apply([x, y + h - r]);
        for (sx, sy) in [(-1, -1), (1, -1), (1, 1), (-1, 1)] {
            let cx = x + if sx < 0 { r } else { w - r };
            let cy = y + if sy < 0 { r } else { h - r };
            let mut start = xf.apply([cx + sx * r, cy]);
            let mut end = xf.apply([cx, cy + sy * r]);
            if sx != sy {
                std::mem::swap(&mut start, &mut end);
            }
            if prev != start {
                out.push(Shape::Stroke(prev, start, width));
            }
            out.push(Shape::Arc(
                start,
                xf.apply([cx + sx * k, cy + sy * k]),
                end,
                width,
            ));
            prev = end;
        }
    }
    Some(())
}

// Cubic Bézier curves have no native scene primitive. Bound chord error by
// max |B''| / (8 n²), targeting 1 µm, with a hard cap for bad control points.
fn curve(out: &mut Vec<Shape>, p: &[Pt], width: i64) -> Option<()> {
    let [a, b, c, d] = p else {
        return None;
    };
    let curvature = |a: Pt, b: Pt, c: Pt| {
        ((a[0] - 2 * b[0] + c[0]) as f64).hypot((a[1] - 2 * b[1] + c[1]) as f64)
    };
    let n = (0.00075 * curvature(*a, *b, *c).max(curvature(*b, *c, *d)))
        .sqrt()
        .ceil()
        .clamp(1., 512.) as usize;
    let mut prev = *a;
    for i in 1..=n {
        let t = i as f64 / n as f64;
        let u = 1. - t;
        let q = [0, 1].map(|j| {
            (u * u * u * a[j] as f64
                + 3. * t * u * u * b[j] as f64
                + 3. * t * t * u * c[j] as f64
                + t * t * t * d[j] as f64)
                .round() as i64
        });
        out.push(Shape::Stroke(prev, q, width));
        prev = q;
    }
    Some(())
}

pub(super) fn cross(a: Pt, b: Pt, c: Pt) -> i128 {
    (b[0] - a[0]) as i128 * (c[1] - a[1]) as i128 - (b[1] - a[1]) as i128 * (c[0] - a[0]) as i128
}

/// Centre, radius, start angle and signed sweep (through b, including major arcs).
pub(super) fn circle_through(a: Pt, b: Pt, c: Pt) -> Option<([f64; 2], f64, f64, f64)> {
    let det = 2. * cross(a, b, c) as f64;
    if det == 0. {
        return None;
    }
    let (u, v) = ((b[0] - a[0]) as f64, (b[1] - a[1]) as f64);
    let (w, h) = ((c[0] - a[0]) as f64, (c[1] - a[1]) as f64);
    let (l, m) = (u * u + v * v, w * w + h * h);
    let (x, y) = ((l * h - m * v) / det, (m * u - l * w) / det);
    let r = x.hypot(y);
    if r > 1e13 {
        return None;
    }
    let start = (-y).atan2(-x);
    let sign = det.signum();
    let sweep = (((h - y).atan2(w - x) - start) * sign).rem_euclid(TAU) * sign;
    Some(([a[0] as f64 + x, a[1] as f64 + y], r, start, sweep))
}

// Only arcs embedded in polygon contours need flattening. Keep all three
// exact vertices and choose the sweep through mid (including major arcs).
fn polygon_arc(out: &mut Vec<Pt>, a: Pt, b: Pt, c: Pt) -> Option<()> {
    let ([cx, cy], r, start, sweep) = circle_through(a, b, c)?;
    let sign = sweep.signum();
    let angle = (b[1] as f64 - cy).atan2(b[0] as f64 - cx);
    let half = ((angle - start) * sign).rem_euclid(TAU) * sign;
    if out.last() != Some(&a) {
        out.push(a);
    }
    for (theta, sweep, end) in [(start, half, b), (start + half, sweep - half, c)] {
        let n = (sweep.abs() * (r / 8000.).sqrt()).ceil().clamp(1., 512.) as usize;
        for i in 1..n {
            let (s, c) = (theta + sweep * i as f64 / n as f64).sin_cos();
            out.push([(cx + r * c).round() as i64, (cy + r * s).round() as i64]);
        }
        out.push(end);
    }
    Some(())
}

// KiCad draws three collinear points as the chord, and equal end points with
// a distinct middle as a full circle.
fn flat_arc(out: &mut Vec<Shape>, a: Pt, b: Pt, c: Pt, width: i64) {
    if a != c || a == b {
        out.push(Shape::Stroke(a, c, width));
        return;
    }
    let [x, y] = [0, 1].map(|j| (b[j] - a[j]) / 2);
    let center = [a[0] + x, a[1] + y];
    out.push(Shape::Arc(a, [center[0] - y, center[1] + x], b, width));
    out.push(Shape::Arc(b, [center[0] + y, center[1] - x], a, width));
}

fn collinear(p: &[Pt]) -> bool {
    p.windows(2).all(|e| cross(p[0], e[0], e[1]) == 0)
}

enum Fill {
    None,
    Solid,
    Hatch(&'static [i64]),
}

// The closed centre line of an outline, to clip a hatch against.
fn flatten(outline: &[Shape]) -> Vec<Pt> {
    let mut out = Vec::new();
    for shape in outline {
        match *shape {
            Shape::Stroke(a, b, _) => out.extend([a, b]),
            Shape::Arc(a, m, b, _) if polygon_arc(&mut out, a, m, b).is_none() => {
                out.extend([a, b])
            }
            _ => (),
        }
    }
    out
}

// Artwork shrinks stroke by stroke: a line gets thinner, not shorter.
fn thin(shapes: &[Shape], pen: i64, d: i64, budget: &mut usize) -> Vec<Shape> {
    let mut out = Vec::new();
    for shape in shapes {
        match *shape {
            Shape::Stroke(a, b, w) if w > 2 * d => out.push(Shape::Stroke(a, b, w - 2 * d)),
            Shape::Arc(a, m, b, w) if w > 2 * d => out.push(Shape::Arc(a, m, b, w - 2 * d)),
            Shape::Rect {
                center,
                size,
                angle,
                radius,
            } if size[0].min(size[1]) > 2 * d => out.push(Shape::Rect {
                center,
                size: size.map(|v| v - 2 * d),
                angle,
                radius: (radius - d).max(0),
            }),
            Shape::Polygon(_) if pen >= 2 * d => out.push(shape.clone()),
            Shape::Polygon(_) => {
                let inset = d - pen / 2;
                let rest = shrink(std::slice::from_ref(shape), inset, budget);
                // Keep an opening that is too complex to shrink.
                out.extend(rest.unwrap_or_else(|| vec![shape.clone()]));
            }
            _ => (),
        }
    }
    out
}

impl Reader<'_> {
    pub(super) fn points(&self, mut pts: Expr<'_>, xf: Transform) -> Option<Vec<Pt>> {
        let mut out = Vec::with_capacity((pts.len() / 26).min(65536));
        while let Some(run) = pts.run() {
            out.extend(run.iter().map(|&p| xf.apply(p)));
        }
        loop {
            if out.len() & 0x3ff == 0 && self.cancelled() {
                return None;
            }
            if let Some(p) = pts.pop_xy() {
                out.push(xf.apply(p));
                continue;
            }
            let Some(p) = pts.pop() else {
                break;
            };
            match p.key {
                "xy" => out.push(xf.apply(p.pair()?)),
                "arc" => polygon_arc(
                    &mut out,
                    xf.apply(p.field("start").pair()?),
                    xf.apply(p.field("mid").pair()?),
                    xf.apply(p.field("end").pair()?),
                )?,
                _ => return None, // Never bridge an unreadable point or hole.
            }
        }
        Some(out)
    }

    pub(super) fn graphic(
        &mut self,
        e: Expr<'_>,
        f: Fields<'_, '_>,
        xf: Transform,
        component: Option<usize>,
    ) -> Option<()> {
        let kind = match e.key {
            "segment" | "arc" => Kind::Track,
            _ if component.is_some() => Kind::Footprint,
            _ => Kind::Graphic,
        };
        let layers = self.layers(f)?;
        let net = self.net(f.get("net"), "");
        let mut item = object(kind, layers, net, component);
        item.width = self.draw(e, f, xf, false, &mut item.shapes)?;
        if item.shapes.is_empty() {
            return None;
        }
        let opening = self.artwork_opening(&mut item, f);
        self.board.objects.push(item);
        self.board.objects.extend(opening);
        Some(())
    }

    // Copper that also lists a mask layer has an opening there, expanded by
    // its own clearance or else the board's, but never by the footprint's.
    fn artwork_opening(&mut self, item: &mut Object, f: Fields<'_, '_>) -> Option<Object> {
        if item.layers.len() < 2 {
            return None;
        }
        let margin = f.get("solder_mask_margin").nm();
        let margin = margin.unwrap_or(self.setup.margins.mask);
        let has = |suffix| {
            let names = &self.board.layers;
            move |&id: &usize| names[id].ends_with(suffix)
        };
        if margin == 0 || !item.layers.iter().any(has(".Cu")) {
            return None;
        }
        let masks: Vec<_> = item.layers.iter().copied().filter(has(".Mask")).collect();
        if masks.is_empty() {
            return None;
        }
        item.layers.retain(|id| !masks.contains(id));
        let mut opening = object(item.kind, masks, item.net, item.component);
        opening.secondary = true;
        opening.width = (item.width + 2 * margin).max(0);
        if margin > 0 {
            opening.shapes.clone_from(&item.shapes);
            grow(&mut opening.shapes, margin);
        } else {
            opening.shapes = thin(&item.shapes, item.width, -margin, &mut self.budget);
        }
        (!opening.shapes.is_empty()).then_some(opening)
    }

    // Copper custom primitives, board graphics and footprint graphics use
    // the same path grammar. The caller supplies the coordinate frame.
    pub(super) fn draw(
        &mut self,
        e: Expr<'_>,
        f: Fields<'_, '_>,
        xf: Transform,
        custom: bool,
        out: &mut Vec<Shape>,
    ) -> Option<i64> {
        let tag = e
            .key
            .strip_prefix("gr_")
            .or_else(|| e.key.strip_prefix("fp_"))
            .unwrap_or(e.key);
        let stroke = f.get("stroke");
        let pen = if stroke.present() {
            stroke.field("width")
        } else {
            f.get("width")
        };
        let fill = match f.get("fill").first() {
            "solid" | "yes" | "true" => Fill::Solid,
            "" if custom && tag == "poly" => Fill::Solid,
            "" | "no" | "none" | "false" => Fill::None,
            "hatch" => Fill::Hatch(&[1]),
            "reverse_hatch" => Fill::Hatch(&[-1]),
            "cross_hatch" => Fill::Hatch(&[1, -1]),
            _ => {
                self.warn("Unrecognized graphic fill displayed as an outline");
                Fill::None
            }
        };
        let filled = matches!(fill, Fill::Solid);
        let mut width = if pen.present() { pen.nm()? } else { 0 };
        // KiCad artwork (including the RoyalBlue and One-Air demos) uses
        // -1 nm for a filled polygon without an additional outline stroke.
        if width == -1 && filled && tag == "poly" {
            width = 0;
        }
        if width < 0 || (width == 0 && matches!(e.key, "arc" | "segment")) {
            return None;
        }
        if width == 0 && !filled {
            width = 100_000;
        }
        let pattern = match stroke.field("type").first() {
            "" | "default" | "solid" => None,
            style => {
                let pattern = self.setup.dashes.pattern(style, width);
                if pattern.is_none() {
                    self.warn("Unrecognized line style displayed as solid");
                }
                pattern
            }
        };
        if pattern.is_none() && !matches!(fill, Fill::Hatch(_)) {
            self.trace(e, f, xf, tag, filled, width, out)?;
            return Some(width);
        }
        let mut outline = Vec::new();
        self.trace(e, f, xf, tag, false, width, &mut outline)?;
        match fill {
            Fill::Solid if matches!(tag, "poly" | "rect" | "circle") => {
                self.trace(e, f, xf, tag, true, 0, out)?
            }
            Fill::Hatch(slopes) => {
                let contour = flatten(&outline);
                if !hatched(out, &contour, slopes, width, &mut self.budget) {
                    self.warn("Very dense hatching is incomplete");
                }
            }
            _ => (),
        }
        if let Some(pattern) = pattern {
            let joined = matches!(tag, "circle" | "curve");
            if !dashed(&mut outline, &pattern, joined, &mut self.budget) {
                self.warn("Very dense dashed lines displayed as solid");
            }
        }
        out.append(&mut outline);
        Some(width)
    }

    // One solid outline or, for closed shapes, the interior including its pen.
    #[allow(clippy::too_many_arguments)]
    fn trace(
        &mut self,
        e: Expr<'_>,
        f: Fields<'_, '_>,
        xf: Transform,
        tag: &str,
        filled: bool,
        width: i64,
        out: &mut Vec<Shape>,
    ) -> Option<()> {
        match tag {
            "segment" | "line" => out.push(Shape::Stroke(
                xf.apply(f.get("start").pair()?),
                xf.apply(f.get("end").pair()?),
                width,
            )),
            "arc" => {
                let mut a = xf.apply(f.get("start").pair()?);
                let mut c = xf.apply(f.get("end").pair()?);
                let b = if f.get("mid").present() {
                    xf.apply(f.get("mid").pair()?)
                } else {
                    // Older generated graphics: (start center)(end first)(angle sweep).
                    let sweep = -f.get("angle").number()?;
                    let v = [c[0] - a[0], c[1] - a[1]];
                    let mid = Transform::new(a, sweep * 0.5).apply(v);
                    let end = Transform::new(a, sweep).apply(v);
                    a = c;
                    c = end;
                    mid
                };
                if cross(a, b, c) == 0 {
                    flat_arc(out, a, b, c, width);
                } else {
                    out.push(Shape::Arc(a, b, c, width));
                }
            }
            "circle" => {
                let center = f.get("center").pair()?;
                let end = f.get("end").pair()?;
                let r = ((center[0] - end[0]) as f64)
                    .hypot((center[1] - end[1]) as f64)
                    .round() as i64;
                circle(out, xf.apply(center), r, width, filled);
            }
            "rect" => rect(out, xf, f, width, filled)?,
            "poly" => {
                let p = self.points(f.get("pts"), xf)?;
                if p.len() < 3 {
                    return None;
                }
                stroke_path(out, &p, width);
                if filled && !collinear(&p) {
                    out.push(Shape::Polygon(p));
                } else if filled && width == 0 {
                    // Artwork generators emit such specks. They have no area.
                    let ends = (*p.iter().min()?, *p.iter().max()?);
                    out.push(Shape::Stroke(ends.0, ends.1, 1));
                }
            }
            "curve" => curve(out, &self.points(f.get("pts"), xf)?, width)?,
            "target" | "point" => {
                let pos = f.get("at").pair()?;
                let size = f.get("size").nm()?;
                if size <= 0 {
                    return None;
                }
                let (a, b, r) = if tag == "point" {
                    (size / 2, size / 2, size / 4)
                } else if e.first() == "x" {
                    let d = (size as f64 * (2. * FRAC_1_SQRT_2 / 3.)).round() as i64;
                    (d, d, size / 2)
                } else {
                    (size / 2, 0, size / 3)
                };
                let [x, y] = pos;
                out.push(Shape::Stroke([x - a, y - b], [x + a, y + b], width));
                out.push(Shape::Stroke([x + b, y - a], [x - b, y + a], width));
                circle(out, pos, r, width, false);
            }
            _ => return None,
        }
        Some(())
    }

    pub(super) fn zone(&mut self, f: Fields<'_, '_>, component: Option<usize>) -> Option<()> {
        // Even in a footprint, KiCad serializes zone contours in board space.
        let layers = self.layers(f).unwrap_or_default();
        let keepout = f.get("keepout").present();
        let net = if keepout {
            0
        } else {
            self.net(f.get("net"), f.get("net_name").first())
        };
        // Up to KiCad 9, contours are the centre line of a round pen as wide
        // as the minimum thickness, unless the zone says otherwise.
        let mut pen = 0;
        if self.board.version <= 20241229
            && !matches!(f.get("filled_areas_thickness").first(), "no" | "false")
        {
            pen = f.get("min_thickness").nm().unwrap_or(0).max(0);
        }
        let mut filled: Vec<Object> = Vec::new();
        // An external connectivity report may put two polygons of one zone
        // on *the same layer* in different islands. Give each its own draw ID.
        let mut contours = [0u32; 256];
        if !keepout {
            for &entry in f.0 {
                if self.cancelled() {
                    return None;
                }
                if !matches!(
                    entry.key,
                    "filled_polygon" | "fill_segments" | "filled_segments"
                ) {
                    continue;
                }
                let layer = entry.field("layer");
                let id = if layer.present() {
                    self.layer(layer.first())
                } else {
                    layers.first().copied()
                };
                let Some(id) = id else {
                    self.warn("Skipped zone fill without a layer");
                    continue;
                };
                contours[id] += 1;
                let mut item = object(Kind::Zone, vec![id], net, component);
                item.contour = contours[id];
                let out = &mut item.shapes;
                for pts in entry.entries().filter(|e| e.key == "pts") {
                    match self.points(pts, Transform::identity()) {
                        Some(p) if entry.key != "filled_polygon" => {
                            let w = f.get("min_thickness").nm()?.max(1);
                            for &[a, b] in p.as_chunks::<2>().0 {
                                out.push(Shape::Stroke(a, b, w));
                            }
                        }
                        // Fractured polygons encode holes with overlapping bridges.
                        // Keep order and duplicate vertices exactly as stored.
                        Some(p) if p.len() >= 3 && collinear(&p) => (),
                        Some(p) if p.len() >= 3 => {
                            stroke_path(out, &p, pen);
                            out.push(Shape::Polygon(p));
                        }
                        _ => self.warn("Skipped malformed stored zone contour"),
                    }
                }
                if !item.shapes.is_empty() {
                    filled.push(item);
                }
            }
        }
        use super::super::Fill;
        let partial = !filled.is_empty();
        let mut remaining = layers;
        if partial {
            for (i, item) in filled.iter_mut().enumerate() {
                item.fill = Fill::Stored;
                item.secondary = i != 0;
                remaining.retain(|id| !item.layers.contains(id));
            }
            self.board.objects.extend(filled);
            if remaining.is_empty() {
                return Some(());
            }
            self.warn("Zone missing stored fills on some layers; showing available outlines");
        }
        // Never turn an outline or rule area into made-up copper.
        if remaining.is_empty() {
            return None;
        }
        let mut outline = object(Kind::Zone, remaining, net, component);
        outline.secondary = partial;
        outline.fill = if keepout {
            Fill::Keepout
        } else {
            Fill::Outline
        };
        outline.width = 50_000;
        for polygon in f.0.iter().filter(|e| e.key == "polygon") {
            let points = self.points(polygon.field("pts"), Transform::identity())?;
            stroke_path(&mut outline.shapes, &points, outline.width);
        }
        if outline.shapes.is_empty() {
            return None;
        }
        if !keepout && !partial {
            self.warn("Zone without stored fill; showing outline only");
        }
        self.board.objects.push(outline);
        Some(())
    }
}
