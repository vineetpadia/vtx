//! 3D component models: find the files a board names, import each once on the
//! CPU, and place every occurrence on the board.
//!
//! Board frame: millimetres, X = board x, Y = minus board y, Z up. Placement of
//! a model vertex `v`, checked against KiCad's STEP, GLB and VRML exports:
//!
//!   p = at + Rz(angle) . side . (offset + Rz(-rz) . Ry(-ry) . Rx(-rx) . scale . v)
//!
//! `angle` is the footprint's, counter-clockwise from above for both sides.
//! `side` is the identity on top and a half turn about X below. The model's own
//! angles are clockwise seen against their axis, and the offset is not rotated
//! by them.
#![allow(dead_code)] // until the 3D view calls `load`
mod guard;
mod import;
mod repair;
mod resolve;
#[cfg(test)]
mod tests;
mod vrml;

use super::{Board, Component, Model, MM};
use resolve::{Resolver, Roots, Source};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    convert::TryFrom,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
};

type Point = [f32; 3];

pub struct Shape3d {
    pub name: String,
    pub positions: Vec<Point>, // mm, the model's own frame
    pub colors: Vec<[u8; 4]>,  // per vertex, sRGB
    pub triangles: Vec<[u32; 3]>,
    /// Only for a single STEP body in millimetres. Then positions keep the
    /// importer's vertex order, which its spans refer to.
    pub analytic: Option<Arc<triangulate::analytic::Placement>>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub component: usize,
    pub shape: usize,
    pub transform: [[f32; 4]; 3], // rows, model mm to board mm
    pub mirrored: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Missing {
    pub path: String,
    pub reason: String,
    pub components: Vec<usize>,
}
#[derive(Default)]
pub struct Models {
    pub shapes: Vec<Shape3d>,
    pub placed: Vec<Placed>,
    pub missing: Vec<Missing>,
    pub warnings: Vec<String>,
}
/// Heights at which components on either side sit, mm.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seat {
    pub top: f32,
    pub bottom: f32,
}

/// Largest model file, compressed or not.
const MAX_FILE: usize = 256 << 20;
/// Input bytes being imported at any moment. A B-rep needs tens of times its
/// file size, so a few large files must not all be expanded together.
const IN_FLIGHT: usize = 192 << 20;
const HEAVY: usize = 1_000_000;

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Read a bounded regular file. A FIFO or device is refused before it is opened,
/// because opening one can block or have effects.
fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let size = |meta: fs::Metadata| {
        if !meta.is_file() {
            return Err("not a regular file".to_owned());
        }
        usize::try_from(meta.len())
            .ok()
            .filter(|&n| n <= limit)
            .ok_or_else(|| format!("larger than {} MB", limit >> 20))
    };
    size(fs::metadata(path).map_err(|e| e.to_string())?)?;
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let expected = size(file.metadata().map_err(|e| e.to_string())?)?;
    let mut bytes = Vec::with_capacity(expected + 1);
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err(format!("larger than {} MB", limit >> 20));
    }
    Ok(bytes)
}

/// Rows of the model-to-board matrix; see the module comment.
fn placement(c: &Component, m: &Model, bottom: bool, seat: Seat) -> [[f64; 4]; 3] {
    // sin_cos of a right angle is not exact; keep axis-aligned parts so.
    let turn = |degrees: f64| match degrees.rem_euclid(360.) {
        a if a == 0. => (0., 1.),
        a if a == 90. => (1., 0.),
        a if a == 180. => (0., -1.),
        a if a == 270. => (-1., 0.),
        a => a.to_radians().sin_cos(),
    };
    let [(sx, cx), (sy, cy), (sz, cz)] = m.rotate.map(|a| turn(-a));
    // Rz . Ry . Rx
    let r = [
        [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
        [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
        [-sy, cy * sx, cy * cx],
    ];
    let mut local = [0, 1, 2].map(|i| {
        let [a, b, c] = [0, 1, 2].map(|j| r[i][j] * m.scale[j]);
        [a, b, c, m.offset[i]]
    });
    if bottom {
        // A half turn about X, not a mirror image.
        for row in &mut local[1..] {
            *row = row.map(|v| -v);
        }
    }
    let (s, c0) = turn(c.angle);
    let mut out = [
        [0, 1, 2, 3].map(|j| c0 * local[0][j] - s * local[1][j]),
        [0, 1, 2, 3].map(|j| s * local[0][j] + c0 * local[1][j]),
        local[2],
    ];
    out[0][3] += c.at[0] as f64 / MM;
    out[1][3] -= c.at[1] as f64 / MM;
    out[2][3] += f64::from(if bottom { seat.bottom } else { seat.top });
    out
}

/// One distinct file and what became of it.
struct Job {
    source: Source,
    size: usize,
    result: Result<Shape3d, String>,
    notes: import::Notes,
}

fn display_name(source: &Source) -> String {
    match source {
        Source::Embedded(name) => name.clone(),
        Source::File(p) => p.file_name().unwrap_or_default().to_string_lossy().into(),
    }
}

/// Limits the input bytes under import; one file may always proceed.
struct Budget(Mutex<usize>, Condvar);
struct Lease<'a>(&'a Budget, usize);
impl Budget {
    fn take(&self, bytes: usize) -> Lease<'_> {
        let mut used = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while *used > 0 && *used + bytes > IN_FLIGHT {
            used = self.1.wait(used).unwrap_or_else(|e| e.into_inner());
        }
        *used += bytes;
        Lease(self, bytes)
    }
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        *self.0 .0.lock().unwrap_or_else(|e| e.into_inner()) -= self.1;
        self.0 .1.notify_all();
    }
}

/// Resolve, import and place every visible model. Problems with individual
/// models are reported in the result; only cancellation is an error.
pub fn load(
    board: &Board,
    board_path: &Path,
    source: &[u8],
    seat: Seat,
    cancel: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<Models, String> {
    if board.components.iter().all(|c| c.models.is_empty()) {
        return Ok(Models::default());
    }
    let mut resolver = Resolver::new(Roots::detect(board_path));
    load_with(board, &mut resolver, source, seat, cancel, progress)
}

fn load_with(
    board: &Board,
    resolver: &mut Resolver,
    source: &[u8],
    seat: Seat,
    cancel: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<Models, String> {
    let stopped = || cancel.load(Ordering::Relaxed);
    let mut jobs: Vec<Job> = Vec::new();
    let mut known: HashMap<Source, usize> = HashMap::new();
    let mut references: HashMap<&str, Result<usize, String>> = HashMap::new();
    let mut substituted = 0usize;
    let mut redirected: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    let visible = || {
        board.components.iter().enumerate().flat_map(|(i, c)| {
            let shown = |m: &&Model| !m.hidden && m.scale.iter().all(|&s| s != 0.);
            c.models.iter().filter(shown).map(move |m| (i, c, m))
        })
    };
    for (_, _, m) in visible() {
        if references.contains_key(&*m.path) {
            continue;
        }
        if stopped() {
            return Err("cancelled".into());
        }
        let found = resolver.resolve(&m.path).and_then(|found| {
            let (source, size) = locate(board, found.source)?;
            substituted += usize::from(found.substituted);
            if let Some((name, dir)) = found.redirected {
                redirected.entry(dir).or_default().insert(name);
            }
            Ok(*known.entry(source.clone()).or_insert_with(|| {
                jobs.push(Job {
                    source,
                    size,
                    result: Err("not loaded".into()),
                    notes: Default::default(),
                });
                jobs.len() - 1
            }))
        });
        references.insert(&m.path, found);
    }
    import_all(&mut jobs, board, source, cancel, progress)?;

    let mut models = Models::default();
    for (dir, names) in redirected {
        let names: Vec<_> = names.into_iter().collect();
        models.warnings.push(format!(
            "3D models: {} unavailable or incomplete; used {}",
            names.join(", "),
            dir.display()
        ));
    }
    if substituted > 0 {
        models.warnings.push(format!(
            "3D models: {substituted} missing files were replaced by the same model in another format"
        ));
    }
    let damaged = jobs.iter().filter(|j| j.notes.lost > 0 && j.result.is_ok());
    if let Some(worst) = damaged.clone().max_by_key(|j| j.notes.lost) {
        models.warnings.push(format!(
            "3D models: {} faces in {} files could not be converted and are not shown (most in {}: {})",
            damaged.clone().map(|j| j.notes.lost).sum::<usize>(),
            damaged.count(),
            display_name(&worst.source),
            worst.notes.lost
        ));
    }
    let shapes: Vec<_> = jobs
        .into_iter()
        .map(|mut job| {
            models.warnings.append(&mut job.notes.text);
            job.result.map(|shape| {
                models.shapes.push(shape);
                models.shapes.len() - 1
            })
        })
        .collect();
    let mut missing: HashMap<&str, usize> = HashMap::new();
    for (component, c, m) in visible() {
        let shape = match &references[&*m.path] {
            Ok(job) => shapes[*job].as_ref().map(|&s| s),
            Err(reason) => Err(reason),
        };
        match shape {
            Ok(shape) => {
                let layer = board.layers.get(c.layer).map_or("", |l| l);
                let rows = placement(c, m, layer.starts_with("B."), seat);
                if !rows.iter().flatten().all(|v| (*v as f32).is_finite()) {
                    models.warnings.push(format!(
                        "3D models: {} has an invalid placement and is not shown",
                        c.reference
                    ));
                    continue;
                }
                models.placed.push(Placed {
                    component,
                    shape,
                    transform: rows.map(|r| r.map(|v| v as f32)),
                    mirrored: m.scale.iter().filter(|&&s| s < 0.).count() % 2 == 1,
                });
            }
            Err(reason) => {
                let list = &mut models.missing;
                let id = *missing.entry(&m.path).or_insert_with(|| {
                    list.push(Missing {
                        path: m.path.clone(),
                        reason: reason.clone(),
                        components: Vec::new(),
                    });
                    list.len() - 1
                });
                if list[id].components.last() != Some(&component) {
                    list[id].components.push(component);
                }
            }
        }
    }
    Ok(models)
}

/// Canonical identity and input size, so that two spellings share one import.
fn locate(board: &Board, source: Source) -> Result<(Source, usize), String> {
    match source {
        Source::Embedded(name) => {
            let file = import::embedded(board, &name)
                .ok_or("the board does not contain this embedded file")?;
            Ok((Source::Embedded(file.name.clone()), file.data.len()))
        }
        Source::File(path) => {
            let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
            if meta.len() > MAX_FILE as u64 {
                return Err(format!("larger than {} MB", MAX_FILE >> 20));
            }
            let path = path.canonicalize().unwrap_or(path);
            Ok((Source::File(path), meta.len() as usize))
        }
    }
}

fn import_all(
    jobs: &mut [Job],
    board: &Board,
    source: &[u8],
    cancel: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<(), String> {
    let total = jobs.len();
    progress(0, total);
    // Largest first: a big file started last would run alone at the end.
    let mut order: Vec<&mut Job> = jobs.iter_mut().collect();
    order.sort_by_key(|job| std::cmp::Reverse(job.size));
    let queue: Vec<_> = order.into_iter().map(|j| Mutex::new(Some(j))).collect();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let budget = Budget(Mutex::new(0), Condvar::new());
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let work = |send: mpsc::SyncSender<import::Pending>| {
        let mut guard = guard::Guard::new(cancel);
        while !cancel.load(Ordering::Relaxed) {
            let Some(slot) = queue.get(next.fetch_add(1, Ordering::Relaxed)) else {
                break;
            };
            let Some(job) = slot.lock().ok().and_then(|mut j| j.take()) else {
                continue;
            };
            let _lease = budget.take(job.size);
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let (result, notes, pending) = import::run(&job.source, board, source, &mut guard);
            job.result = result;
            job.notes = notes;
            if let Some(pending) = pending {
                let _ = send.send(pending);
            }
            progress(done.fetch_add(1, Ordering::Relaxed) + 1, total);
        }
    };
    let work = &work;
    std::thread::scope(|scope| {
        // The STEP cache admits one writer and drops entries that find it busy.
        // Queue them here; the bound makes importers wait instead of piling up.
        let (send, receive) = mpsc::sync_channel::<import::Pending>(1);
        let writer = std::thread::Builder::new().name("vtx model cache".into());
        let _ = writer.spawn_scoped(scope, move || {
            for (entry, model) in receive {
                super::super::step_cache::finish_writes();
                entry.save_async(model);
            }
        });
        for _ in 1..cores.min(total) {
            let send = send.clone();
            // Deeply nested files recurse; do not depend on the default stack.
            let thread = std::thread::Builder::new()
                .name("vtx model import".into())
                .stack_size(16 << 20);
            if thread.spawn_scoped(scope, move || work(send)).is_err() {
                break; // the calling thread still does all the work
            }
        }
        work(send);
    });
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    Ok(())
}
