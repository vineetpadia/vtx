//! Local review sheets. Project against the captured camera on the UI thread;
//! everything after that (including font layout) belongs to the capture worker.
use super::{camera::Camera, model::Scene, ui::Tools, Result};
use egui::{
    epaint::{text::Row, AlphaFromCoverage, Fonts},
    pos2, vec2, Color32, FontId, Pos2, Rect,
};
use image::{imageops, Rgb, RgbImage, RgbaImage};
use std::{io::Write, path::Path};

// Letter at 160 dpi. Render one sheet at a time, even for very long reviews.
const WIDTH: u32 = 1360;
const HEIGHT: u32 = 1760;
const MARGIN: u32 = 64;
const BODY: u32 = WIDTH - 2 * MARGIN;
const LINE: u32 = 36;
const ATLAS: usize = 4096;
type Color = [u8; 3];
const INK: Color = [26, 43, 60];
const GRAY: Color = [75, 94, 111];
const NOTE: Color = [0, 97, 158];
const PIN: Color = [155, 61, 17];
const WHITE: Color = [255; 3];

pub(super) struct Report {
    size: [u32; 2],
    model: String,
    geometry: String,
    notes: Vec<String>,
    anchors: Vec<(usize, Pos2)>,
    pins: Vec<(String, Option<[Pos2; 2]>)>,
}

impl Report {
    pub(super) fn snapshot(
        scene: &Scene,
        camera: &Camera,
        size: [u32; 2],
        model_name: &str,
        tools: &Tools,
    ) -> Result<Self> {
        if size.contains(&0) || u64::from(size[0]) * u64::from(size[1]) > 32 * 1024 * 1024 {
            return Err("Choose a non-empty viewport of at most 32 megapixels for export".into());
        }
        let model = Path::new(model_name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Model")
            .replace(char::is_control, " ");
        let (scale, suffix) = tools.scale(scene);
        let geometry = if let Some([w, h]) = scene.raster_size {
            format!("Image   {w} × {h} px")
        } else {
            let [x, y, z] = [0, 1, 2]
                .map(|i| (f64::from(scene.bounds[1][i]) - f64::from(scene.bounds[0][i])) * scale);
            format!("{} triangles    /    {} lines    /    {} points       •       Bounds   {x:.3} × {y:.3} × {z:.3} {suffix}",
                scene.triangles, scene.lines, scene.points)
        };
        // Normalized coordinates survive fitting the view to the sheet. Off-camera
        // and unprojectable entries still belong in the full written review.
        let project = |p| {
            let [x, y] = camera.project(p, scene, size)?;
            let point = pos2(x / size[0] as f32, y / size[1] as f32);
            point.is_finite().then_some(point)
        };
        let anchors = tools
            .markup
            .report_anchors(camera)
            .into_iter()
            .filter_map(|(n, p)| Some((n, project(p)?)))
            .collect();
        let pins = tools
            .history
            .report_pins(camera, scale, suffix)
            .into_iter()
            .map(|(label, ends)| {
                (
                    label,
                    ends.and_then(|[a, b]| Some([project(a)?, project(b)?])),
                )
            })
            .collect();
        Ok(Self {
            size,
            model,
            geometry,
            notes: tools.markup.report_notes(),
            anchors,
            pins,
        })
    }

    pub(super) fn write(self, path: &Path, pdf: bool, pixels: Vec<u8>) -> Result<()> {
        let viewport = RgbaImage::from_raw(self.size[0], self.size[1], pixels)
            .ok_or("Invalid review image size")?;
        if pdf {
            let mut document = Pdf::new();
            self.compose(viewport, |sheet, _| document.page(sheet))?;
            std::fs::write(path, document.finish()?)?;
            Ok(())
        } else {
            // Stack sheets into one PNG, cropping unused space below the last row.
            let mut rgb = Vec::new();
            self.compose(viewport, |sheet, height| {
                let bytes = (WIDTH * height * 3) as usize;
                if rgb.len() + bytes > 64 * 1024 * 1024 {
                    return Err("Review is too long for a single PNG. Export a PDF instead.".into());
                }
                rgb.try_reserve_exact(bytes)?;
                rgb.extend_from_slice(&sheet.as_raw()[..bytes]);
                Ok(())
            })?;
            let height = rgb.len() as u32 / (WIDTH * 3);
            image::save_buffer_with_format(
                path,
                &rgb,
                WIDTH,
                height,
                image::ColorType::Rgb8,
                image::ImageFormat::Png,
            )?;
            Ok(())
        }
    }

    fn compose(
        &self,
        viewport: RgbaImage,
        mut emit: impl FnMut(&RgbImage, u32) -> Result<()>,
    ) -> Result<()> {
        let mut sheet = Sheet::new();
        let mut y = sheet.header(1);
        y = sheet.text(&self.model, y, 38., INK) + 8;
        y = sheet.text(&self.geometry, y, 24., GRAY) + 24;
        if y > HEIGHT - 600 {
            return Err("Model name is too long for the review header".into());
        }
        y = sheet.viewport(viewport, y, self) + 28;
        let mut page = 1;
        let pins: Vec<_> = self
            .pins
            .iter()
            .enumerate()
            .map(|(i, (text, _))| (format!("M{}", i + 1), text.as_str()))
            .collect();
        let notes: Vec<_> = self
            .notes
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let number = (i + 1).to_string();
                // The numbered badge replaces markup's plain-text number, not its status.
                let text = text.strip_prefix(&format!("#{number} ")).unwrap_or(text);
                (number, text)
            })
            .collect();
        for (title, color, mut entries) in [
            ("Pinned measurements", PIN, pins),
            ("Review notes", NOTE, notes),
        ] {
            let count = entries.len();
            if count == 0 {
                entries.push((String::new(), "None"));
            }
            let mut heading = true;
            for (number, text) in entries {
                // Release old galleys regularly so a large review doesn't retain
                // every glyph mesh. No layout from an old atlas is reused.
                sheet.fonts.begin_pass(1., ATLAS, AlphaFromCoverage::Linear);
                let layout = sheet.fonts.layout(
                    text.into(),
                    FontId::proportional(26.),
                    Color32::WHITE,
                    (BODY - 90) as f32,
                );
                for (line, row) in layout.rows.iter().enumerate() {
                    let mut continued = false;
                    let required = LINE + if heading { 48 } else { 0 };
                    if y + required > HEIGHT - MARGIN {
                        emit(&sheet.rgb, HEIGHT)?;
                        page += 1;
                        if page > 256 {
                            return Err("Review exceeds 256 pages".into());
                        }
                        y = sheet.header(page);
                        heading = true;
                        continued = line != 0;
                    }
                    if heading {
                        sheet.text(&format!("{title}   /   {count}"), y, 28., color);
                        y += 48;
                        heading = false;
                    }
                    if !number.is_empty() && (line == 0 || continued) {
                        sheet.badge(pos2(MARGIN as f32 + 32., y as f32 + 16.), &number, color);
                    }
                    sheet.row(row, MARGIN + 88, y, INK);
                    y += LINE;
                }
                y += 14;
            }
            y += 22;
        }
        emit(&sheet.rgb, (y + MARGIN).min(HEIGHT))
    }
}

struct Sheet {
    rgb: RgbImage,
    fonts: Fonts,
}

impl Sheet {
    fn new() -> Self {
        Self {
            rgb: RgbImage::new(WIDTH, HEIGHT),
            fonts: Fonts::new(1., ATLAS, AlphaFromCoverage::Linear, Default::default()),
        }
    }

    fn header(&mut self, page: usize) -> u32 {
        self.rgb.fill(255);
        self.text("VTX     /     MODEL REVIEW", MARGIN, 22., NOTE);
        let label = self.fonts.layout_no_wrap(
            format!("SHEET   {page:02}"),
            FontId::proportional(22.),
            Color32::WHITE,
        );
        self.row(
            &label.rows[0],
            WIDTH - MARGIN - label.size().x.ceil() as u32,
            MARGIN,
            GRAY,
        );
        self.rect(MARGIN, MARGIN + 40, BODY, 3, NOTE);
        MARGIN + 66
    }

    fn text(&mut self, text: &str, mut y: u32, size: f32, color: Color) -> u32 {
        let layout = self.fonts.layout(
            text.into(),
            FontId::proportional(size),
            Color32::WHITE,
            BODY as f32,
        );
        for row in &layout.rows {
            self.row(row, MARGIN, y, color);
            y += row.size.y.ceil() as u32 + 4;
        }
        y
    }

    // At one pixel per point, egui glyphs map 1:1 onto the atlas. Blit coverage
    // directly, using the same bundled fonts as the UI, without a second GPU pass.
    fn row(&mut self, row: &Row, x: u32, y: u32, color: Color) {
        let atlas = self.fonts.texture_atlas();
        let atlas = atlas.lock();
        for glyph in &row.glyphs {
            let uv = glyph.uv_rect;
            let p = glyph.pos + uv.offset;
            let left = x as i32 + p.x.round() as i32;
            let top = y as i32 + p.y.round() as i32;
            for v in uv.min[1]..uv.max[1] {
                for u in uv.min[0]..uv.max[0] {
                    let x = (left + i32::from(u - uv.min[0])) as u32;
                    let y = (top + i32::from(v - uv.min[1])) as u32;
                    if let Some(pixel) = self.rgb.get_pixel_mut_checked(x, y) {
                        let a = u16::from(atlas.image()[(u as usize, v as usize)].a());
                        for (dst, src) in pixel.0.iter_mut().zip(color) {
                            *dst = ((u16::from(*dst) * (255 - a) + u16::from(src) * a + 127) / 255)
                                as u8;
                        }
                    }
                }
            }
        }
    }

    fn rect(&mut self, x: u32, y: u32, w: u32, h: u32, color: Color) {
        for j in y..(y + h).min(HEIGHT) {
            for i in x..(x + w).min(WIDTH) {
                self.rgb.put_pixel(i, j, Rgb(color));
            }
        }
    }

    fn badge(&mut self, center: Pos2, text: &str, color: Color) {
        let x = center.x.round() as u32;
        let y = center.y.round() as u32;
        self.rect(x - 34, y - 20, 68, 40, WHITE);
        self.rect(x - 32, y - 18, 64, 36, color);
        let label =
            self.fonts
                .layout_no_wrap(text.into(), FontId::proportional(24.), Color32::WHITE);
        let size = label.size() * 0.5;
        self.row(
            &label.rows[0],
            x - size.x.round() as u32,
            y - size.y.round() as u32,
            WHITE,
        );
    }

    fn viewport(&mut self, pixels: RgbaImage, y: u32, report: &Report) -> u32 {
        let scale = (BODY as f32 / pixels.width() as f32)
            .min((HEIGHT - y - 420) as f32 / pixels.height() as f32);
        let [w, h] = report
            .size
            .map(|n| (n as f32 * scale).round().max(1.) as u32);
        let view = if scale < 1. {
            imageops::thumbnail(&pixels, w, h)
        } else {
            imageops::resize(&pixels, w, h, imageops::Triangle)
        };
        let x = (WIDTH - w) / 2;
        self.rect(x - 2, y - 2, w + 4, h + 4, [208, 218, 226]);
        for (i, j, pixel) in view.enumerate_pixels() {
            self.rgb
                .put_pixel(x + i, y + j, Rgb([pixel[0], pixel[1], pixel[2]]));
        }
        let bounds = Rect::from_min_size(pos2(x as f32, y as f32), vec2(w as f32, h as f32));
        let map = |p: Pos2| bounds.min + bounds.size() * p.to_vec2();
        let mut labels = Vec::new();
        for (i, (_, ends)) in report.pins.iter().enumerate() {
            let Some([a, b]) = *ends else { continue };
            let [a, b] = [a, b].map(map);
            let mid = a.lerp(b, 0.5);
            if !bounds.contains(mid) {
                continue;
            }
            // Clip around the midpoint before stepping so a heavily zoomed span
            // can never cause work proportional to off-screen coordinates.
            for p in [a, b] {
                let d = p - mid;
                let q = mid + d * (bounds.size().length() / d.length()).min(1.);
                self.line(mid, q, bounds, PIN);
                if bounds.contains(p) {
                    self.dot(p, PIN);
                }
            }
            labels.push((mid, format!("M{}", i + 1), PIN));
        }
        for &(number, p) in &report.anchors {
            let p = map(p);
            if bounds.contains(p) {
                labels.push((p, number.to_string(), NOTE));
            }
        }
        // Place nearby badges on separate tracks, with leaders back to the exact
        // anchor. Draw all leaders first so lines don't obscure label text.
        let mut placed: Vec<(Pos2, String, Color)> = Vec::new();
        let space = Rect::from_center_size(
            bounds.center(),
            (bounds.size() - vec2(72., 44.)).max(vec2(0., 0.)),
        );
        for (p, text, color) in labels {
            let center = (0..12)
                .flat_map(|i| {
                    let dy = (i / 2) as f32 * 46. + 32.;
                    let dy = if i % 2 == 0 { -dy } else { dy };
                    [vec2(52., dy), vec2(-52., dy)]
                })
                .map(|v| space.clamp(p + v))
                .find(|q| {
                    ((p.x - q.x).abs() > 42. || (p.y - q.y).abs() > 28.)
                        && !placed.iter().any(|(other, _, _)| {
                            (q.x - other.x).abs() < 72. && (q.y - other.y).abs() < 44.
                        })
                })
                .unwrap_or_else(|| space.clamp(p));
            self.line(p, center, bounds, color);
            self.dot(p, color);
            placed.push((center, text, color));
        }
        for (center, text, color) in placed {
            self.badge(center, &text, color);
        }
        y + h
    }

    fn dot(&mut self, p: Pos2, color: Color) {
        let [x, y] = [p.x, p.y].map(|n| n.round() as u32);
        self.rect(x - 7, y - 7, 14, 14, WHITE);
        self.rect(x - 5, y - 5, 10, 10, color);
    }

    fn line(&mut self, a: Pos2, b: Pos2, bounds: Rect, color: Color) {
        let steps = a.distance(b).ceil().max(1.) as u32;
        for (radius, ink) in [(3, WHITE), (1, color)] {
            for i in 0..=steps {
                let p = a.lerp(b, i as f32 / steps as f32);
                if !bounds.contains(p) {
                    break;
                }
                let [x, y] = [p.x, p.y].map(|n| n.round() as u32);
                self.rect(x - radius, y - radius, 2 * radius + 1, 2 * radius + 1, ink);
            }
        }
    }
}

// One lossless RGB image per page. No annotation or filename is interpreted as
// PDF syntax. Object 1 is the catalog, 2 the page tree, then triples per sheet.
struct Pdf {
    data: Vec<u8>,
    offsets: Vec<usize>,
}

impl Pdf {
    fn new() -> Self {
        Self {
            data: b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec(),
            offsets: vec![0, 0],
        }
    }

    fn page(&mut self, sheet: &RgbImage) -> Result<()> {
        let mut compressor = libdeflater::Compressor::default();
        let mut compressed = vec![0; compressor.zlib_compress_bound(sheet.len())];
        let length = compressor
            .zlib_compress(sheet.as_raw(), &mut compressed)
            .map_err(|_| "Failed to compress PDF page")?;
        if self.data.len() + length > 64 * 1024 * 1024 {
            return Err("Review PDF exceeds 64 MiB".into());
        }
        let page = self.offsets.len() + 1;
        let image = page + 1;
        let content = page + 2;
        self.offsets.push(self.data.len());
        writeln!(self.data, "{page} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Review {image} 0 R >> >> /Contents {content} 0 R >>\nendobj")?;
        self.offsets.push(self.data.len());
        writeln!(self.data, "{image} 0 obj\n<< /Type /XObject /Subtype /Image /Width {WIDTH} /Height {HEIGHT} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {length} >>\nstream")?;
        self.data.extend_from_slice(&compressed[..length]);
        self.data.extend_from_slice(b"\nendstream\nendobj\n");
        self.offsets.push(self.data.len());
        let draw = "q 612 0 0 792 0 0 cm /Review Do Q\n";
        writeln!(
            self.data,
            "{content} 0 obj\n<< /Length {} >>\nstream\n{draw}endstream\nendobj",
            draw.len()
        )?;
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        self.offsets[0] = self.data.len();
        writeln!(
            self.data,
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj"
        )?;
        self.offsets[1] = self.data.len();
        let count = (self.offsets.len() - 2) / 3;
        write!(self.data, "2 0 obj\n<< /Type /Pages /Count {count} /Kids [")?;
        for i in 0..count {
            write!(self.data, "{} 0 R ", i * 3 + 3)?;
        }
        writeln!(self.data, "] >>\nendobj")?;
        let xref = self.data.len();
        let size = self.offsets.len() + 1;
        writeln!(self.data, "xref\n0 {size}\n0000000000 65535 f ")?;
        for offset in self.offsets {
            writeln!(self.data, "{offset:010} 00000 n ")?;
        }
        writeln!(
            self.data,
            "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        )?;
        Ok(self.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_wraps_and_indexes_each_pdf_object() -> Result<()> {
        let report = Report {
            size: [2, 1],
            model: "Test (Ø).step".into(),
            geometry: "20 triangles".into(),
            notes: vec!["#1 [Open] Check fit\n".to_owned() + &"more\n".repeat(45)],
            anchors: vec![(1, pos2(0.5, 0.5))],
            pins: vec![(
                "Angle 45.00°".into(),
                Some([pos2(0.2, 0.2), pos2(0.8, 0.2)]),
            )],
        };
        let mut pdf = Pdf::new();
        let mut pages = 0;
        report.compose(RgbaImage::new(2, 1), |rgb, _| {
            if pages == 0 {
                // Both marker colors occur within the viewport, not just the legend.
                let view = imageops::crop_imm(rgb, MARGIN, 260, BODY, 550);
                let pixels = view.to_image();
                for color in [NOTE, PIN] {
                    assert!(pixels.pixels().any(|p| p.0 == color));
                }
            }
            pages += 1;
            pdf.page(rgb)
        })?;
        assert!(pages > 1);
        let bytes = pdf.finish()?;
        let tail = std::str::from_utf8(&bytes[bytes.len() - 32..])?;
        let xref: usize = tail
            .split("startxref\n")
            .nth(1)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()?;
        let mut lines = std::str::from_utf8(&bytes[xref..])?.lines();
        assert_eq!(lines.next(), Some("xref"));
        assert_eq!(lines.next().unwrap(), format!("0 {}", pages * 3 + 3));
        assert_eq!(lines.next(), Some("0000000000 65535 f "));
        for id in 1..=pages * 3 + 2 {
            let offset: usize = lines.next().unwrap()[..10].parse()?;
            assert!(bytes[offset..].starts_with(format!("{id} 0 obj\n").as_bytes()));
        }
        Ok(())
    }
}
