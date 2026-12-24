//! Disposable local STEP tessellations. Only the loader uses these; the source
//! bytes, never a path or timestamp, identify the model. No GPU or UI state.
use bytemuck::{bytes_of, bytes_of_mut, Pod};
use nalgebra_glm::{DMat4, DVec3, U32Vec3};
use blake3::Hasher;
use std::{
    collections::HashSet,
    convert::TryFrom,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use triangulate::{
    analytic::{ArcEdge, Cylinder, Edge, Face, Geometry, Line, Placement, Span},
    mesh::{Mesh, PlacedBody, Triangle, Vertex},
    stats::Stats,
    triangulate::{triangulate_step_with_geometry, Triangulated},
};

use std::sync::atomic::{AtomicBool, Ordering};
static ENABLED: AtomicBool = AtomicBool::new(true);
pub fn enable(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

const MIB: usize = 1024 * 1024;
const MAX_ENTRY: usize = 640 * MIB;
const MAX_STORE: u64 = 1536 * MIB as u64;
const MAX_BODIES: usize = 16_384;
const BUFFER: usize = 256 * 1024;

static WRITERS: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> = std::sync::Mutex::new(Vec::new());

/// Finish pending writes. A short command would otherwise exit before the
/// cache is complete, and every later command would import the model again.
pub fn finish_writes() {
    let writers = WRITERS.lock().map(|mut w| std::mem::take(&mut *w)).unwrap_or_default();
    for writer in writers {
        let _ = writer.join();
    }
}

fn directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let root = {
        use std::path::{Component, Prefix};
        let p = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        let Component::Prefix(prefix) = p.components().next()? else {
            return None;
        };
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return None;
        }
        p
    };
    #[cfg(target_os = "macos")]
    let root = PathBuf::from(std::env::var_os("HOME")?).join("Library/Caches");
    #[cfg(not(any(windows, target_os = "macos")))]
    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache")))?;
    root.is_absolute().then(|| root.join("VTX/step"))
}

// Bump this tag on changes to either the codec or STEP import semantics.
// Fixed-width scalar arrays use native byte order, never Rust struct layouts.
fn key(input: &[u8]) -> [u8; 32] {
    Hasher::new()
        .update(concat!("VTX-STEP-6\0", env!("VTX_VERSION"), "\0").as_bytes())
        .update(&[
            cfg!(target_endian = "big") as u8,
            cfg!(feature = "parallel") as u8,
            cfg!(debug_assertions) as u8,
        ])
        .update(input)
        .finalize()
        .into()
}

pub(super) struct Entry {
    root: PathBuf,
    key: [u8; 32],
    limit: usize,
}

pub(super) fn load(input: Vec<u8>) -> (Triangulated, Option<Entry>) {
    let start = std::time::Instant::now();
    if input.len() >= MIB
        && ENABLED.load(Ordering::Relaxed)
        && std::env::var_os("VTX_DISABLE_STEP_CACHE").is_none()
    {
        if let Some(root) = directory() {
            let hash_start = std::time::Instant::now();
            let key = key(&input);
            let hash_ms = hash_start.elapsed().as_secs_f64() * 1000.;
            let entry = Entry {
                root,
                key,
                limit: MAX_ENTRY.min(input.len().saturating_mul(64)),
            };
            let cached = entry.read();
            if std::env::var_os("STEPFLASH_PROFILE").is_some() {
                eprintln!(
                    "STEP cache_hit={} lookup_ms={:.2} key_hash_ms={hash_ms:.2}",
                    cached.is_some(),
                    start.elapsed().as_secs_f64() * 1000.
                );
            }
            return match cached {
                Some(model) => (model, None),
                None => (triangulate_step_with_geometry(input), Some(entry)),
            };
        }
    }
    (triangulate_step_with_geometry(input), None)
}

// A single OS lock serializes maintenance across processes. Never wait for
// another writer, never truncate a preexisting temp file or recurse on clear.
fn lock(root: &Path) -> io::Result<File> {
    fs::create_dir_all(root)?;
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("writer.lock"))?;
    file.try_lock().map_err(io::Error::from)?;
    match fs::remove_file(root.join("writing.tmp")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => (),
    }
    Ok(file)
}

fn trim(root: &Path, keep: Option<&Path>, budget: u64) -> io::Result<()> {
    let mut files = Vec::new();
    let mut total = 0u64;
    for item in fs::read_dir(root)? {
        let item = item?;
        let path = item.path();
        if Some(path.as_path()) == keep || !item.file_type()?.is_file() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".vtxstep"))
        else {
            continue;
        };
        if name.len() != 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if budget == 0 {
            fs::remove_file(path)?;
            continue;
        }
        if files.len() >= 4096 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let meta = item.metadata()?;
        total = total
            .checked_add(meta.len())
            .ok_or(io::ErrorKind::InvalidData)?;
        files.push((meta.modified()?, meta.len(), path));
    }
    files.sort_unstable_by_key(|f| f.0);
    let mut count = files.len();
    for (_, size, path) in files {
        if total <= budget && count < 128 {
            break;
        }
        fs::remove_file(path)?;
        total -= size;
        count -= 1;
    }
    Ok(())
}

/// Call from a worker. A concurrent writer returns WouldBlock; retry later.
pub fn clear() -> io::Result<()> {
    let root = directory().ok_or(io::ErrorKind::NotFound)?;
    let _lock = lock(&root)?;
    trim(&root, None, 0)
}

impl Entry {
    fn path(&self) -> PathBuf {
        let hash = blake3::Hash::from(self.key).to_hex();
        self.root.join(format!("{hash}.vtxstep"))
    }

    fn read(&self) -> Option<Triangulated> {
        let path = self.path();
        if !fs::symlink_metadata(&self.root).ok()?.is_dir()
            || !fs::symlink_metadata(&path).ok()?.is_file()
        {
            return None;
        }
        let file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        let size = usize::try_from(meta.len()).ok()?;
        if !meta.is_file() || size > self.limit {
            return None;
        }
        let stream = Checked {
            file,
            remaining: size.checked_sub(32)?,
            hash_time: profile_time(),
            hash: Hasher::new(),
        };
        let mut r = Decoder {
            reader: BufReader::with_capacity(BUFFER, stream),
            allocation: MAX_ENTRY,
        };
        if r.get::<[u8; 32]>()? != self.key {
            return None;
        }
        let model = r.model()?;
        if r.left() != 0 {
            return None;
        }
        let mut stream = r.reader.into_inner();
        let mut digest = [0; 32];
        stream.file.read_exact(&mut digest).ok()?;
        let actual = stream.digest("read");
        (stream.file.read(&mut [0]).ok()? == 0 && actual == digest)
            .then_some(model)
    }

    // Hand ownership to the writer only after upload. No second copy of the
    // mesh, no unbounded queue and no serialization or disk writes on startup.
    pub(super) fn save_async(self, model: Triangulated) {
        let writer = std::thread::Builder::new()
            .name("VTX STEP cache".into())
            .spawn(move || {
                let result = self.save(model);
                if std::env::var_os("STEPFLASH_PROFILE").is_some() {
                    eprintln!("STEP cache write: {result:?}");
                }
            });
        if let (Ok(writer), Ok(mut writers)) = (writer, WRITERS.lock()) {
            writers.retain(|w| !w.is_finished());
            writers.push(writer);
        }
    }

    fn save(&self, mut model: Triangulated) -> io::Result<()> {
        let _lock = lock(&self.root)?;
        let tmp = self.root.join("writing.tmp");
        let path = self.path();
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&tmp)?;
        let result = (|| {
            let stream = Checked {
                file,
                remaining: self.limit - 32,
                hash_time: profile_time(),
                hash: Hasher::new(),
            };
            let mut w = BufWriter::with_capacity(BUFFER, stream);
            w.write_all(&self.key)?;
            encode(&mut w, &mut model)?;
            let mut stream = w.into_inner().map_err(|e| e.into_error())?;
            let digest = stream.digest("write");
            stream.file.write_all(&digest)?;
            let size = (self.limit - stream.remaining) as u64;
            if stream.file.metadata()?.len() != size {
                return Err(io::ErrorKind::InvalidData.into());
            }
            drop(stream.file);
            trim(&self.root, Some(&path), MAX_STORE - size)?;
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

// Hash buffered blocks (not individual fields). A checksum detects accidental
// damage, not forgery: all counts, indices and values still require validation.
struct Checked {
    file: File,
    remaining: usize,
    hash: Hasher,
    hash_time: Option<std::time::Duration>,
}

fn profile_time() -> Option<std::time::Duration> {
    std::env::var_os("STEPFLASH_PROFILE").map(|_| std::time::Duration::ZERO)
}

impl Checked {
    fn update(&mut self, bytes: &[u8]) {
        let start = self.hash_time.map(|_| std::time::Instant::now());
        self.hash.update(bytes);
        if let Some(start) = start {
            *self.hash_time.as_mut().unwrap() += start.elapsed();
        }
    }

    fn digest(&mut self, phase: &str) -> [u8; 32] {
        let start = std::time::Instant::now();
        let digest = self.hash.finalize().into();
        if let Some(time) = self.hash_time {
            eprintln!("STEP {phase}_hash_ms={:.2}", (time + start.elapsed()).as_secs_f64() * 1000.);
        }
        digest
    }
}
impl Read for Checked {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let limit = self.remaining.min(buf.len());
        let n = self.file.read(&mut buf[..limit])?;
        self.update(&buf[..n]);
        self.remaining -= n;
        Ok(n)
    }
}
impl Write for Checked {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.remaining {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let n = self.file.write(buf)?;
        self.update(&buf[..n]);
        self.remaining -= n;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn counts(w: &mut impl Write, values: &[usize]) -> io::Result<()> {
    for &value in values {
        w.write_all(bytes_of(
            &u32::try_from(value).map_err(|_| io::ErrorKind::InvalidData)?,
        ))?;
    }
    Ok(())
}

fn fits(nv: usize, nt: usize, nb: usize) -> bool {
    nv >= 3
        && (1..=16_000_000).contains(&nt)
        && (1..=MAX_BODIES).contains(&nb)
        && nv <= (MAX_ENTRY - 12 * nt) / 48
}

fn encode(w: &mut impl Write, model: &mut Triangulated) -> io::Result<()> {
    let m = &mut model.mesh;
    let s = &model.stats;
    if !fits(m.verts.len(), m.triangles.len(), m.bodies.len()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    counts(
        w,
        &[
            s.num_shells,
            s.num_faces,
            s.num_errors,
            s.num_panics,
            m.has_colors as usize,
            m.verts.len(),
            m.triangles.len(),
            m.bodies.len(),
        ],
    )?;
    w.write_all(bytes_of(&model.meters_per_unit.unwrap_or(0.)))?;
    // STEP color is normally constant for at least a whole face. Losslessly
    // run-code just that attribute, keeping even the original f64 bit patterns.
    let rgb = |v: &Vertex| [v.color.x, v.color.y, v.color.z].map(f64::to_bits);
    for run in m.verts.chunk_by(|a, b| rgb(a) == rgb(b)) {
        counts(w, &[run.len()])?;
        w.write_all(bytes_of(&rgb(&run[0])))?;
        for v in run {
            w.write_all(bytes_of(&[v.pos.x, v.pos.y, v.pos.z]))?;
        }
    }
    for t in &m.triangles {
        w.write_all(bytes_of(&[t.verts.x, t.verts.y, t.verts.z]))?;
    }
    // A solid's placements are consecutive in physical vertex order, even
    // when traversal, parallel reduction and UI component order differ.
    m.bodies.sort_unstable_by_key(|b| b.vertices.start);
    let (mut v, mut t) = (0, 0);
    for b in &m.bodies {
        if b.vertices.start != v || b.triangles.start != t {
            return Err(io::ErrorKind::InvalidData.into());
        }
        v = b.vertices.end;
        t = b.triangles.end;
        counts(
            w,
            &[
                b.entity,
                b.placement,
                b.vertices.len(),
                b.triangles.len(),
                b.name.len(),
            ],
        )?;
        w.write_all(b.name.as_bytes())?;
        let p = b.analytic.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        w.write_all(bytemuck::cast_slice(p.matrix.as_slice()))?;
        if b.placement == 0 {
            encode_geometry(w, &p.geometry)?;
        }
    }
    if (v, t) != (m.verts.len(), m.triangles.len()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

fn encode_geometry(w: &mut impl Write, g: &Geometry) -> io::Result<()> {
    counts(
        w,
        &[
            g.lines.len(),
            g.arcs.len(),
            g.boundaries.len(),
            g.planes.len(),
            g.cylinders.len(),
        ],
    )?;
    let span = |s: Span| [s.first, s.last, s.segments];
    for l in &g.lines {
        w.write_all(bytes_of(&span(l.span)))?;
        w.write_all(bytes_of(&l.ends))?;
    }
    for a in &g.arcs {
        w.write_all(bytes_of(&span(a.span)))?;
        w.write_all(bytes_of(&[a.center, a.axis]))?;
        w.write_all(bytes_of(&a.ends))?;
        w.write_all(bytes_of(&[a.radius, a.sweep]))?;
    }
    for edge in &g.boundaries {
        let pair = match *edge {
            Edge::Line(id) => [0, id],
            Edge::Arc(id) => [1, id],
        };
        w.write_all(bytes_of(&pair))?;
    }
    for f in g.planes.iter().chain(g.cylinders.iter().map(|c| &c.face)) {
        w.write_all(bytes_of(&[f.origin, f.axis]))?;
        counts(w, &[f.edges.start, f.edges.end, f.bounds])?;
    }
    for c in &g.cylinders {
        w.write_all(bytes_of(&c.radius))?;
        counts(w, &[usize::from(c.outward)])?;
    }
    Ok(())
}

struct Decoder {
    reader: BufReader<Checked>,
    allocation: usize,
}
impl Decoder {
    fn left(&self) -> usize {
        self.reader.buffer().len() + self.reader.get_ref().remaining
    }

    fn charge<T>(&mut self, count: usize) -> Option<()> {
        self.allocation = self
            .allocation
            .checked_sub(count.checked_mul(std::mem::size_of::<T>())?)?;
        Some(())
    }

    fn get<T: Pod + Default>(&mut self) -> Option<T> {
        let mut value = T::default();
        self.reader.read_exact(bytes_of_mut(&mut value)).ok()?;
        Some(value)
    }

    // Each allocation is backed by at least count * stride bytes in this
    // bounded stream, including all XYZ triples even on a uniform-color mesh.
    fn items<T>(
        &mut self,
        count: usize,
        stride: usize,
        mut read: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<Vec<T>> {
        if count > self.left() / stride {
            return None;
        }
        self.charge::<T>(count)?;
        let mut out = Vec::new();
        out.try_reserve_exact(count).ok()?;
        for _ in 0..count {
            out.push(read(self)?);
        }
        Some(out)
    }

    fn model(&mut self) -> Option<Triangulated> {
        let [shells, faces, errors, panics, colors, nv, nt, nb] =
            self.get::<[u32; 8]>()?.map(|n| n as usize);
        if shells == 0
            || shells > 100_000_000
            || !(1..=100_000_000).contains(&faces)
            || errors.checked_add(panics)? >= faces
            || colors > 1
            || !fits(nv, nt, nb)
        {
            return None;
        }
        let scale: f64 = self.get()?;
        if ![0., 1e-9, 1e-6, 0.001, 0.01, 0.0254, 0.1, 0.3048, 1., 1e3].contains(&scale) {
            return None;
        }
        let mut mesh = Mesh::default();
        mesh.has_colors = colors == 1;
        let mut run = 0;
        let mut color = DVec3::zeros();
        mesh.verts = self.items(nv, 24, |r| {
            if run == 0 {
                run = r.get::<u32>()?;
                let rgb = r.get::<[f64; 3]>()?;
                if run == 0 || !rgb.iter().all(|v| (0.0..=1.0).contains(v)) {
                    return None;
                }
                color = DVec3::from_column_slice(&rgb);
            }
            run -= 1;
            let p = r.get::<[f64; 3]>()?;
            point(p).then(|| Vertex {
                pos: DVec3::from_column_slice(&p),
                color,
            })
        })?;
        if run != 0 {
            return None;
        }
        mesh.triangles = self.items(nt, 12, |r| {
            let [a, b, c] = r.get::<[u32; 3]>()?;
            Some(Triangle {
                verts: U32Vec3::new(a, b, c),
            })
        })?;
        let mut entities = HashSet::new();
        let (mut v, mut t) = (0usize, 0usize);
        if nb > self.left() / 148 {
            return None;
        }
        self.charge::<(PlacedBody, Placement, Geometry)>(nb)?;
        mesh.bodies.try_reserve_exact(nb).ok()?;
        for _ in 0..nb {
            let [entity, placement, n, m, len] = self.get::<[u32; 5]>()?.map(|n| n as usize);
            let vertices = v..v.checked_add(n)?;
            let triangles = t..t.checked_add(m)?;
            if n < 3 || m == 0 || vertices.end > nv || len > 4096 {
                return None;
            }
            for tri in mesh.triangles.get(triangles.clone())? {
                if !tri
                    .verts
                    .iter()
                    .all(|&id| vertices.contains(&(id as usize)))
                {
                    return None;
                }
            }
            v = vertices.end;
            t = triangles.end;
            self.charge::<u8>(len)?;
            let mut bytes = vec![0; len];
            self.reader.read_exact(&mut bytes).ok()?;
            let name = String::from_utf8(bytes).ok()?;
            let matrix = DMat4::from_column_slice(&self.get::<[f64; 16]>()?);
            if !rigid(&matrix) {
                return None;
            }
            let geometry = if placement == 0 {
                if !entities.insert(entity) {
                    return None;
                }
                Arc::new(self.geometry(n)?)
            } else {
                let prev = mesh.bodies.last()?;
                if prev.entity != entity
                    || prev.placement + 1 != placement
                    || prev.vertices.len() != n
                    || prev.triangles.len() != m
                {
                    return None;
                }
                prev.analytic.as_ref()?.geometry.clone()
            };
            mesh.bodies.push(PlacedBody {
                entity,
                placement,
                vertices,
                triangles,
                name,
                analytic: Some(Arc::new(Placement { matrix, geometry })),
            });
        }
        if (v, t) != (nv, nt) {
            return None;
        }
        let mut stats = Stats::default();
        stats.num_shells = shells;
        stats.num_faces = faces;
        stats.num_errors = errors;
        stats.num_panics = panics;
        Some(Triangulated {
            mesh,
            stats,
            meters_per_unit: (scale > 0.).then_some(scale),
            phases: Default::default(),
        })
    }

    fn geometry(&mut self, nv: usize) -> Option<Geometry> {
        let [nl, na, ne, np, nc] = self.get::<[u32; 5]>()?.map(|n| n as usize);
        if nl.checked_add(na)? > nv || ne > nv || np.checked_add(nc)? > ne {
            return None;
        }
        let mut budget = nv;
        let mut span = |r: &mut Self| {
            let [first, last, segments] = r.get::<[u32; 3]>()?;
            budget = budget.checked_sub(segments as usize)?;
            let end = first.checked_add(segments)?;
            (segments > 0
                && end as usize <= nv
                && (last as usize) < nv
                && (last == end || last <= first))
                .then_some(Span {
                    first,
                    last,
                    segments,
                })
        };
        let lines = self.items(nl, 60, |r| {
            let span = span(r)?;
            let ends = r.get::<[[f64; 3]; 2]>()?;
            (span.segments == 1 && point(ends[0]) && point(ends[1])).then_some(Line { span, ends })
        })?;
        let arcs = self.items(na, 124, |r| {
            let span = span(r)?;
            let [center, axis] = r.get::<[[f64; 3]; 2]>()?;
            let ends = r.get::<[[f64; 3]; 2]>()?;
            let [radius, sweep] = r.get::<[f64; 2]>()?;
            (point(center)
                && unit(axis)
                && point(ends[0])
                && point(ends[1])
                && positive(radius)
                && sweep > 0.
                && sweep <= std::f64::consts::TAU)
                .then_some(ArcEdge {
                    span,
                    center,
                    axis,
                    ends,
                    radius,
                    sweep,
                })
        })?;
        let boundaries = self.items(ne, 8, |r| match r.get::<[u32; 2]>()? {
            [0, i] if (i as usize) < nl => Some(Edge::Line(i)),
            [1, i] if (i as usize) < na => Some(Edge::Arc(i)),
            _ => None,
        })?;
        let face = |r: &mut Self| {
            let [origin, axis] = r.get::<[[f64; 3]; 2]>()?;
            let [start, end, bounds] = r.get::<[u32; 3]>()?.map(|n| n as usize);
            (point(origin) && unit(axis) && start < end && end <= ne && (1..=nv).contains(&bounds))
                .then_some(Face {
                    origin,
                    axis,
                    edges: start..end,
                    bounds,
                })
        };
        let planes = self.items(np, 60, face)?;
        let mut cylinders = self.items(nc, 72, |r| {
            Some(Cylinder {
                face: face(r)?,
                radius: 0.,
                outward: false,
            })
        })?;
        for c in &mut cylinders {
            c.radius = self.get()?;
            if !positive(c.radius) {
                return None;
            }
            c.outward = match self.get::<u32>()? {
                0 => false,
                1 => true,
                _ => return None,
            };
        }
        // Each boundary range occurs exactly once across the two face lists.
        let mut p = planes.iter().peekable();
        let mut c = cylinders.iter();
        let mut next = 0;
        while next < ne {
            let f = if p.peek().is_some_and(|f| f.edges.start == next) {
                p.next()?
            } else {
                &c.next()?.face
            };
            if f.edges.start != next {
                return None;
            }
            next = f.edges.end;
        }
        if p.next().is_some() || c.next().is_some() {
            return None;
        }
        Some(Geometry {
            lines,
            arcs,
            boundaries,
            planes,
            cylinders,
        })
    }
}

fn point(p: [f64; 3]) -> bool {
    p.iter().all(|&x| (x as f32).is_finite())
}
fn positive(v: f64) -> bool {
    v > 0. && (v as f32).is_finite()
}
fn unit(p: [f64; 3]) -> bool {
    (p.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < 1e-6
}
fn rigid(m: &DMat4) -> bool {
    if !m.iter().all(|&v| (v as f32).is_finite()) {
        return false;
    }
    let rotation = m.fixed_slice::<3, 3>(0, 0);
    (0..4).all(|i| (m[(3, i)] - if i == 3 { 1. } else { 0. }).abs() < 1e-8)
        && (rotation.transpose() * rotation).is_identity(1e-6)
        && (rotation.determinant() - 1.).abs() < 1e-6
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &[u8] = include_bytes!("../../../../sample.step");

    fn entry(case: &str) -> Entry {
        let root = std::env::temp_dir().join(format!(
            "vtx-step-{}-{}-{case}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Entry {
            root,
            key: key(SAMPLE),
            limit: MIB,
        }
    }

    #[test]
    fn placed_analytic_color_and_issues_round_trip() -> io::Result<()> {
        let e = entry("placed");
        let (mut model, pending) = load(SAMPLE.to_vec());
        assert!(pending.is_none()); // Small inputs never populate the cache.
        model.stats.num_errors += 1;
        model.stats.num_faces += 1;
        let issues = model.stats.num_errors;
        let m = &mut model.mesh;
        let (nv, nt) = (m.verts.len(), m.triangles.len());
        m.bodies[0].name = "Body/ピン".into();
        let mut p = (**m.bodies[0].analytic.as_ref().unwrap()).clone();
        p.matrix[(0, 3)] += 17.;
        m.bodies.push(PlacedBody {
            entity: m.bodies[0].entity,
            placement: 1,
            name: m.bodies[0].name.clone(),
            vertices: nv..2 * nv,
            triangles: nt..2 * nt,
            analytic: Some(Arc::new(p)),
        });
        m.verts.extend_from_within(..);
        m.triangles.extend_from_within(..);
        for t in &mut m.triangles[nt..] {
            t.verts.add_scalar_mut(nv as u32);
        }
        for v in &mut m.verts[nv..] {
            v.pos.x += 17.;
        }
        m.has_colors = true;
        m.verts[nv].color = DVec3::new(0.1, 0.123456789, 1.);
        let mut expected = Vec::new();
        encode(&mut expected, &mut model)?;
        e.save(model)?;
        let mut hit = e.read().unwrap();
        assert_eq!(hit.meters_per_unit, Some(0.001));
        assert_eq!(hit.stats.num_errors, issues);
        let bodies = &hit.mesh.bodies;
        let a = bodies[0].analytic.as_ref().unwrap();
        let b = bodies[1].analytic.as_ref().unwrap();
        assert!(Arc::ptr_eq(&a.geometry, &b.geometry));
        assert_eq!(a.geometry.cylinders.len(), 2);
        assert_eq!(a.point([0.; 3])[0] + 17., b.point([0.; 3])[0]);
        let mut actual = Vec::new();
        encode(&mut actual, &mut hit)?;
        assert_eq!(actual, expected);
        fs::remove_dir_all(e.root)
    }

    #[test]
    fn damaged_stale_or_forged_entries_are_misses() -> io::Result<()> {
        let mut e = entry("invalid");
        e.save(triangulate_step_with_geometry(SAMPLE))?;
        let path = e.path();
        let bytes = fs::read(&path)?;
        let mut changed = SAMPLE.to_vec();
        changed[0] ^= 1;
        e.key = key(&changed);
        assert_ne!(path, e.path());
        fs::copy(&path, e.path())?;
        assert!(e.read().is_none());
        e.key = key(SAMPLE);
        fs::write(&path, &bytes[..bytes.len() - 1])?;
        assert!(e.read().is_none());
        let mut bad = bytes.clone();
        *bad.last_mut().unwrap() ^= 1;
        fs::write(&path, bad)?;
        assert!(e.read().is_none());
        // Correct digest, impossible counts or invalid floating point fields.
        for (offset, value) in [
            (32 + 5 * 4, bytes_of(&u32::MAX)),
            (72, bytes_of(&0u32)),
            (76, bytes_of(&f64::NAN)),
        ]
        .iter()
        .copied()
        {
            let mut bad = bytes[..bytes.len() - 32].to_vec();
            bad[offset..offset + value.len()].copy_from_slice(value);
            let digest = blake3::hash(&bad);
            bad.extend_from_slice(digest.as_bytes());
            fs::write(&path, bad)?;
            assert!(e.read().is_none());
        }
        let mut model = triangulate_step_with_geometry(SAMPLE);
        model.mesh.triangles[0].verts.x = model.mesh.verts.len() as u32;
        e.save(model)?;
        assert!(e.read().is_none());
        let mut model = triangulate_step_with_geometry(SAMPLE);
        let p = Arc::get_mut(model.mesh.bodies[0].analytic.as_mut().unwrap()).unwrap();
        Arc::get_mut(&mut p.geometry).unwrap().arcs[0].span.segments = u32::MAX;
        e.save(model)?;
        assert!(e.read().is_none());
        e.save(triangulate_step_with_geometry(SAMPLE))?;
        assert!(e.read().is_some());
        fs::write(e.root.join("unrelated.vtxstep"), b"keep")?;
        trim(&e.root, Some(&path), 1)?;
        assert!(e.read().is_some());
        trim(&e.root, None, 0)?;
        assert!(e.root.join("unrelated.vtxstep").exists());
        assert!(!path.exists());
        fs::remove_dir_all(e.root)
    }
}
