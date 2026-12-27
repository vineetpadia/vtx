//! Runs the shared STEP importer where it can be given up on. A few valid files,
//! two of KiCad's own library among them, keep it busy for many minutes, and it
//! cannot be interrupted. Without a limit one inductor would hold back a board.
//!
//! Each import has its own small thread pool. The files of a board already keep
//! every core busy, and a stuck file must not occupy the pool others wait for.
use super::super::super::step_cache;
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use triangulate::triangulate::Triangulated;

pub type Model = (Triangulated, Option<step_cache::Entry>);

const PATIENCE: Duration = Duration::from_secs(20);
const PER_MIB: Duration = Duration::from_secs(1);
/// Input that justifies another thread inside one file.
#[cfg(feature = "rayon")]
const PER_THREAD: usize = 512 << 10;
/// Threads for every other file. One is slower by half on a board with a single
/// intricate part; a pool shared by all files could be blocked by a stuck one.
#[cfg(feature = "rayon")]
const SMALL: usize = 4;
const STACK: usize = 16 << 20;

enum Slot {
    Running,
    Done(Option<Model>), // None after a panic
    Abandoned,
}

/// Imports still running after their limit, so that reopening a board does not
/// start the same one again.
static ABANDONED: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Guard<'a> {
    cancel: &'a AtomicBool,
    patience: Duration,
    #[cfg(feature = "rayon")]
    pool: Option<rayon::ThreadPool>,
}

impl<'a> Guard<'a> {
    pub fn new(cancel: &'a AtomicBool) -> Self {
        Self {
            cancel,
            patience: PATIENCE,
            #[cfg(feature = "rayon")]
            pool: None,
        }
    }

    pub fn load(&mut self, identity: &str, input: Vec<u8>) -> Result<Model, String> {
        let limit = self.patience + PER_MIB * (input.len() >> 20) as u32;
        self.run(identity, input.len(), limit, move || {
            step_cache::load(input)
        })
    }

    fn run(
        &mut self,
        identity: &str,
        size: usize,
        limit: Duration,
        work: impl FnOnce() -> Model + Send + 'static,
    ) -> Result<Model, String> {
        let key = (identity.to_owned(), size);
        let slow = || format!("conversion takes longer than {} s", limit.as_secs());
        if lock(&ABANDONED).contains(&key) {
            return Err(slow());
        }
        let shared = Arc::new((Mutex::new(Slot::Running), Condvar::new()));
        let theirs = (shared.clone(), key.clone());
        self.spawn(size, move || {
            let (shared, key) = theirs;
            let result = catch_unwind(AssertUnwindSafe(work)).ok();
            let mut slot = lock(&shared.0);
            if matches!(*slot, Slot::Abandoned) {
                drop(slot);
                // Too late for this view, but the next one finds it cached.
                if let Some((model, Some(entry))) = result {
                    entry.save_async(model);
                }
                lock(&ABANDONED).retain(|k| *k != key);
            } else {
                *slot = Slot::Done(result);
                shared.1.notify_one();
            }
        })?;
        let start = Instant::now();
        let mut slot = lock(&shared.0);
        loop {
            if matches!(*slot, Slot::Done(_)) {
                let Slot::Done(result) = std::mem::replace(&mut *slot, Slot::Running) else {
                    unreachable!()
                };
                return result.ok_or_else(|| "the file could not be interpreted".into());
            }
            let cancelled = self.cancel.load(Ordering::Relaxed);
            if cancelled || start.elapsed() > limit {
                lock(&ABANDONED).push(key);
                *slot = Slot::Abandoned;
                #[cfg(feature = "rayon")]
                self.pool.take(); // its thread ends with the import
                return Err(if cancelled {
                    "cancelled".into()
                } else {
                    slow()
                });
            }
            slot = shared
                .1
                .wait_timeout(slot, Duration::from_millis(50))
                .map_or_else(|e| e.into_inner().0, |r| r.0);
        }
    }

    #[cfg(feature = "rayon")]
    fn spawn(&mut self, size: usize, job: impl FnOnce() + Send + 'static) -> Result<(), String> {
        let build = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .stack_size(STACK)
                .thread_name(|_| "vtx model import".into())
                .build()
                .map_err(|e| e.to_string())
        };
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let threads = (size / PER_THREAD).min(cores);
        if threads > SMALL {
            build(threads)?.spawn(job); // the pool finishes its work after the drop
        } else {
            if self.pool.is_none() {
                self.pool = Some(build(SMALL)?);
            }
            if let Some(pool) = &self.pool {
                pool.spawn(job);
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "rayon"))]
    fn spawn(&mut self, _: usize, job: impl FnOnce() + Send + 'static) -> Result<(), String> {
        std::thread::Builder::new()
            .name("vtx model import".into())
            .stack_size(STACK)
            .spawn(job)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn nothing() -> Model {
        let model = Triangulated {
            mesh: Default::default(),
            stats: Default::default(),
            meters_per_unit: None,
            phases: Default::default(),
        };
        (model, None)
    }

    #[test]
    fn stuck_failed_and_cancelled_imports_let_the_rest_proceed() {
        let cancel = AtomicBool::new(false);
        let mut guard = Guard::new(&cancel);
        let second = Duration::from_secs(1);
        assert!(guard.run("ok", 1, second, nothing).is_ok());
        assert!(guard
            .run("bad", 1, second, || panic!("expected by this test"))
            .is_err());
        let (release, wait) = mpsc::channel::<()>();
        let short = Duration::from_millis(1);
        let stuck = move || {
            let _ = wait.recv();
            nothing()
        };
        assert!(guard.run("stuck", 1, short, stuck).is_err());
        // Not started again while it runs; others are not affected.
        assert!(guard
            .run("stuck", 1, short, || panic!("started twice"))
            .is_err());
        assert!(guard.run("ok", 1, second, nothing).is_ok());
        release.send(()).unwrap();
        let start = Instant::now();
        while lock(&ABANDONED).iter().any(|k| k.0 == "stuck") {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(short);
        }
        cancel.store(true, Ordering::Relaxed);
        let (_hold, wait) = mpsc::channel::<()>();
        let slow = move || {
            let _ = wait.recv_timeout(Duration::from_millis(200));
            nothing()
        };
        let error = guard.run("late", 1, second, slow).err();
        assert_eq!(error.as_deref(), Some("cancelled"));
    }
}
