//! One model file to one mesh in millimetres.
use super::{
    super::{super::step_cache, Board, Embedded},
    cross, dot,
    guard::{Guard, Model},
    read_file, resolve,
    resolve::Source,
    sub, vrml, Shape3d, HEAVY, MAX_FILE,
};
use std::io::Read;
use triangulate::triangulate::Triangulated;

/// A cache entry to write once the mesh has been copied out.
pub type Pending = (step_cache::Entry, Triangulated);
/// What the user should know about an import that succeeded.
#[derive(Default)]
pub struct Notes {
    pub lost: usize, // faces that could not be converted
    pub text: Vec<String>,
}
type Outcome = (Result<Shape3d, String>, Notes, Option<Pending>);

pub fn embedded<'a>(board: &'a Board, name: &str) -> Option<&'a Embedded> {
    let list = &board.embedded;
    list.iter()
        .find(|e| e.name == name)
        .or_else(|| list.iter().find(|e| e.name.eq_ignore_ascii_case(name)))
}

/// Import one file. A panic becomes a reason.
pub fn run(source: &Source, board: &Board, bytes: &[u8], guard: &mut Guard<'_>) -> Outcome {
    let name = super::display_name(source);
    let mut notes = Notes::default();
    let mut pending = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let input = match source {
            Source::File(path) => read_file(path, MAX_FILE)?,
            Source::Embedded(name) => {
                let file = embedded(board, name).ok_or("embedded file not found")?;
                unpack(
                    bytes
                        .get(file.data.clone())
                        .ok_or("invalid embedded data")?,
                )?
            }
        };
        let identity = match source {
            Source::File(path) => path.to_string_lossy(),
            Source::Embedded(name) => name.into(),
        };
        let mut step = |input| guard.load(&identity, input);
        convert(name.clone(), input, &mut step, &mut notes, &mut pending)
    }))
    .unwrap_or_else(|_| Err("the file could not be interpreted".into()));
    if let Ok(shape) = &result {
        if shape.triangles.len() > HEAVY {
            notes.text.push(format!(
                "3D models: {name} is very detailed ({:.1} million triangles)",
                shape.triangles.len() as f64 / 1e6
            ));
        }
    }
    (result, notes, pending)
}

/// Base64, broken into lines, of one zstd frame.
pub fn unpack(text: &[u8]) -> Result<Vec<u8>, String> {
    let packed = base64_simd::forgiving_decode_to_vec(text)
        .map_err(|_| "the embedded file is not valid base64")?;
    let bad = "the embedded file is not a valid zstd stream";
    let stream = ruzstd::decoding::StreamingDecoder::new(&packed[..]).map_err(|_| bad)?;
    bounded(stream).map_err(|e| e.unwrap_or_else(|| bad.into()))
}
/// None when the stream itself is damaged.
fn bounded(stream: impl Read) -> Result<Vec<u8>, Option<String>> {
    let mut out = Vec::new();
    let mut limited = stream.take(MAX_FILE as u64 + 1);
    limited.read_to_end(&mut out).map_err(|_| None)?;
    if out.len() > MAX_FILE {
        return Err(Some(format!("expands to more than {} MB", MAX_FILE >> 20)));
    }
    Ok(out)
}

/// `.stpz` and `.wrz` are gzip streams, some `.stpz` are zip archives. Go by
/// content: compressed files under a plain extension exist too.
fn inflate(input: Vec<u8>) -> Result<Vec<u8>, String> {
    let bad = "the compressed file is damaged";
    if input.starts_with(b"\x1f\x8b") && input.len() >= 18 {
        let tail = &input[input.len() - 4..];
        let size = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as usize;
        // Deflate cannot expand further than this, so the length is a lie.
        if size > input.len().saturating_mul(1032) {
            return Err(bad.into());
        }
        if size > MAX_FILE {
            return Err(format!("expands to more than {} MB", MAX_FILE >> 20));
        }
        let mut out = vec![0; size];
        let n = libdeflater::Decompressor::new()
            .gzip_decompress(&input, &mut out)
            .map_err(|_| bad)?;
        out.truncate(n);
        return Ok(out);
    }
    if input.starts_with(b"PK\x03\x04") {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(input)).map_err(|_| bad)?;
        for i in 0..archive.len().min(64) {
            let file = archive.by_index(i).map_err(|_| bad)?;
            let known = file.name().is_ok_and(|n| resolve::supported(&n));
            if known && file.is_file() {
                return bounded(file).map_err(|e| e.unwrap_or_else(|| bad.into()));
            }
        }
        return Err("the archive contains no STEP or VRML file".into());
    }
    Ok(input)
}

fn convert(
    name: String,
    input: Vec<u8>,
    load: &mut dyn FnMut(Vec<u8>) -> Result<Model, String>,
    notes: &mut Notes,
    pending: &mut Option<Pending>,
) -> Result<Shape3d, String> {
    let input = inflate(input)?;
    let head = &input[..input.len().min(4096)];
    let has = |word: &[u8]| head.windows(word.len()).any(|w| w == word);
    if has(b"ISO-10303-21") {
        let (model, entry) = load(super::repair::step(input))?;
        let shape = step(name, &model, notes);
        *pending = entry.filter(|_| shape.is_ok()).map(|e| (e, model));
        return shape;
    }
    if !has(b"#VRML") {
        return Err(if resolve::supported(&name) {
            "neither a STEP nor a VRML file".into()
        } else {
            let ext = name.rsplit('.').next().unwrap_or("");
            format!(".{ext} models are not supported")
        });
    }
    let mesh = vrml::read(&input)?;
    drop(input);
    if !mesh.skipped.is_empty() {
        let kinds: Vec<_> = mesh.skipped.iter().map(|s| &**s).collect();
        notes.text.push(format!(
            "3D models: {name} has unsupported {} parts that are not shown",
            kinds.join(", ")
        ));
    }
    notes.lost = mesh.bad_faces;
    let mut triangles = mesh.triangles;
    let (mut positions, mut colors) = (mesh.positions, mesh.colors);
    solid(&mut triangles, &positions);
    if let Some(keep) = used(&triangles, positions.len()) {
        compact(&mut positions, &keep);
        compact(&mut colors, &keep);
        renumber(&mut triangles, &keep);
    }
    finish(Shape3d {
        name,
        positions,
        colors,
        triangles,
        analytic: None,
    })
}

fn step(name: String, model: &Triangulated, notes: &mut Notes) -> Result<Shape3d, String> {
    let mesh = &model.mesh;
    notes.lost = model.stats.num_errors + model.stats.num_panics;
    // A STEP file without a readable unit is in millimetres in practice.
    let scale = model.meters_per_unit.map_or(1., |m| m * 1000.);
    let scale = if (scale - 1.).abs() < 1e-9 { 1. } else { scale };
    let mut positions: Vec<_> = mesh
        .verts
        .iter()
        .map(|v| [v.pos.x, v.pos.y, v.pos.z].map(|p| (p * scale) as f32))
        .collect();
    let mut colors: Vec<_> = mesh
        .verts
        .iter()
        .map(|v| {
            let [r, g, b] = [v.color.x, v.color.y, v.color.z].map(|c| (c * 255.).round() as u8);
            [r, g, b, 255]
        })
        .collect();
    let mut triangles: Vec<_> = mesh
        .triangles
        .iter()
        .map(|t| [t.verts.x, t.verts.y, t.verts.z])
        .collect();
    solid(&mut triangles, &positions);
    let mut analytic = match &mesh.bodies[..] {
        [body] if scale == 1. && body.vertices == (0..positions.len()) => body.analytic.clone(),
        _ => None,
    };
    // Trimming leaves construction points that no triangle uses. They would
    // stretch the bounds, but dropping them would shift the analytic spans.
    if let Some(keep) = used(&triangles, positions.len()) {
        analytic = None;
        compact(&mut positions, &keep);
        compact(&mut colors, &keep);
        renumber(&mut triangles, &keep);
    }
    finish(Shape3d {
        name,
        positions,
        colors,
        triangles,
        analytic,
    })
}

fn finish(shape: Shape3d) -> Result<Shape3d, String> {
    if shape.triangles.is_empty() {
        return Err("the file contains no surfaces".into());
    }
    Ok(shape)
}

/// Drop triangles without area or with a non-finite corner.
fn solid(triangles: &mut Vec<[u32; 3]>, points: &[super::Point]) {
    triangles.retain(|t| {
        let [a, b, c] = t.map(|i| points[i as usize].map(f64::from));
        let n = cross(sub(b, a), sub(c, a));
        let area = dot(n, n);
        area > 0. && area.is_finite()
    });
}

/// New number of each used vertex, u32::MAX for the others. None if all are used.
fn used(triangles: &[[u32; 3]], count: usize) -> Option<Vec<u32>> {
    let mut keep = vec![u32::MAX; count];
    for &i in triangles.iter().flatten() {
        keep[i as usize] = 0;
    }
    let mut next = 0;
    for slot in keep.iter_mut().filter(|k| **k == 0) {
        *slot = next;
        next += 1;
    }
    ((next as usize) < count).then_some(keep)
}
fn compact<T>(list: &mut Vec<T>, keep: &[u32]) {
    let mut slots = keep.iter();
    list.retain(|_| slots.next().is_some_and(|&k| k != u32::MAX));
}
fn renumber(triangles: &mut [[u32; 3]], keep: &[u32]) {
    for i in triangles.iter_mut().flatten() {
        *i = keep[*i as usize];
    }
}
