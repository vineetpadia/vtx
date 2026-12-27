//! Scoped worker threads for the loader. Small boards never leave the calling
//! thread; on large ones it is one of the workers. Work is claimed in order,
//! results keep that order, and a panic is reported instead of propagated.
use std::{
    mem::MaybeUninit,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Condvar, Mutex, OnceLock,
    },
    thread::{available_parallelism, scope, Builder},
};

#[cfg(test)]
mod tests;

/// How many threads `work` keeps busy, if one is worth starting per `grain`.
pub(super) fn threads(work: usize, grain: usize) -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    let cores = *CORES.get_or_init(|| available_parallelism().map_or(1, |n| n.get()));
    (work / grain).clamp(1, cores)
}

// Run the same closure on every thread, including this one.
fn team<T: Send>(threads: usize, work: impl Fn() -> T + Sync) -> Result<Vec<T>, String> {
    let work = || catch_unwind(AssertUnwindSafe(&work)).map_err(|_| "PCB worker failed");
    let results: Result<Vec<T>, _> = scope(|s| {
        // Fewer threads than asked for only take longer.
        let helpers: Vec<_> = (1..threads)
            .map_while(|_| {
                Builder::new()
                    .name("vtx pcb worker".into())
                    .spawn_scoped(s, work)
                    .ok()
            })
            .collect();
        let own = work();
        helpers
            .into_iter()
            .map(|h| h.join().unwrap_or(Err("PCB worker failed")))
            .chain([own])
            .collect()
    });
    Ok(results?)
}

/// Everything one worker produced: its private state and (task, result) pairs.
pub(super) type Share<S, T> = (S, Vec<(usize, T)>);

/// Hand out `tasks` one by one, those of the largest `size` first: nobody
/// should start on them when the others are done. Reports the first error in
/// the order of `tasks`, as a plain loop would.
pub(super) fn share<I: Send, S: Send, T: Send>(
    threads: usize,
    tasks: impl IntoIterator<Item = I>,
    size: impl Fn(&I) -> usize,
    cancel: &AtomicBool,
    init: impl Fn() -> S + Sync,
    run: impl Fn(&mut S, I) -> Result<T, String> + Sync,
) -> Result<Vec<Share<S, T>>, String> {
    let mut tasks: Vec<_> = tasks.into_iter().enumerate().collect();
    let threads = threads.min(tasks.len()).max(1);
    if threads > 1 {
        tasks.sort_by_key(|(_, task)| std::cmp::Reverse(size(task)));
    }
    let queue = Mutex::new(tasks.into_iter());
    let failed = AtomicUsize::new(usize::MAX);
    let shares = team(threads, || {
        let mut state = init();
        let mut done = Vec::new();
        let mut error = None;
        loop {
            let Some((i, task)) = queue.lock().unwrap().next() else {
                break (state, done, error);
            };
            if i > failed.load(Ordering::Relaxed) {
                continue;
            }
            let result = if cancel.load(Ordering::Relaxed) {
                Err("Cancelled".into())
            } else {
                run(&mut state, task)
            };
            match result {
                Ok(value) => done.push((i, value)),
                Err(e) => {
                    failed.fetch_min(i, Ordering::Relaxed);
                    if error.as_ref().is_none_or(|&(old, _)| i < old) {
                        error = Some((i, e));
                    }
                }
            }
        }
    })?;
    let mut errors = Vec::new();
    let mut out = Vec::with_capacity(shares.len());
    for (state, done, error) in shares {
        errors.extend(error);
        out.push((state, done));
    }
    match errors.into_iter().min_by_key(|&(i, _)| i) {
        Some((_, e)) => Err(e),
        None => Ok(out),
    }
}

/// `share` without private state, and with the results in task order.
pub(super) fn map<I: Send, T: Send>(
    threads: usize,
    tasks: impl IntoIterator<Item = I>,
    size: impl Fn(&I) -> usize,
    cancel: &AtomicBool,
    run: impl Fn(I) -> Result<T, String> + Sync,
) -> Result<Vec<T>, String> {
    let mut all = Vec::new();
    for ((), done) in share(threads, tasks, size, cancel, || (), |_, task| run(task))? {
        all.extend(done);
    }
    all.sort_unstable_by_key(|&(i, _)| i);
    Ok(all.into_iter().map(|(_, value)| value).collect())
}

/// Concatenate `parts` of known length. Fresh memory is first touched, and
/// the parts' own memory released, by the threads that copy.
pub(super) fn concat<I: Send, T: Send, J: Iterator<Item = T>>(
    threads: usize,
    parts: Vec<(usize, I)>,
    cancel: &AtomicBool,
    items: impl Fn(I) -> J + Sync,
) -> Result<Vec<T>, String> {
    let total = parts.iter().map(|p| p.0).sum();
    let mut out = Vec::with_capacity(total);
    let mut room = &mut out.spare_capacity_mut()[..total];
    let mut tasks = Vec::with_capacity(parts.len());
    for (len, part) in parts {
        let (slot, rest) = room.split_at_mut(len);
        room = rest;
        tasks.push((slot, part));
    }
    map(
        threads,
        tasks,
        |_| 0,
        cancel,
        |(slot, part)| fill(slot, items(part)),
    )?;
    // SAFETY: `slot`s partition the first `total` places, and every one of
    // them was completely initialized or reported as an error above.
    unsafe { out.set_len(total) };
    Ok(out)
}

fn fill<T>(slot: &mut [MaybeUninit<T>], mut items: impl Iterator<Item = T>) -> Result<(), String> {
    for place in slot {
        place.write(items.next().ok_or("PCB worker lost an item")?);
    }
    Ok(())
}

/// Run `helper` on another thread meanwhile, if there may be more than one.
pub(super) fn join<A: Send, B>(
    threads: usize,
    helper: impl FnOnce() -> Result<A, String> + Send,
    own: impl FnOnce() -> Result<B, String>,
) -> Result<(A, B), String> {
    if threads == 1 {
        return Ok((helper()?, own()?));
    }
    scope(|s| {
        let helper = Builder::new()
            .name("vtx pcb worker".into())
            .spawn_scoped(s, helper)
            .map_err(|e| e.to_string())?;
        let own = own();
        let helper = helper.join().map_err(|_| "PCB worker failed")?;
        Ok((helper?, own?))
    })
}

type Job<'a> = Box<dyn FnOnce(&Jobs<'a>) -> Result<(), String> + Send + 'a>;

/// Jobs that can split off other jobs. The largest one runs first, so that
/// the end of the queue consists of small change.
pub(super) struct Jobs<'a> {
    state: Mutex<(Vec<(usize, Job<'a>)>, usize)>, // waiting, running
    changed: Condvar,
}

impl<'a> Jobs<'a> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new((Vec::new(), 0)),
            changed: Condvar::new(),
        }
    }

    pub fn push(&self, size: usize, job: impl FnOnce(&Jobs<'a>) -> Result<(), String> + Send + 'a) {
        self.state.lock().unwrap().0.push((size, Box::new(job)));
        self.changed.notify_one();
    }

    pub fn run(self, threads: usize, cancel: &AtomicBool) -> Result<(), String> {
        let failed = team(threads, || self.work(cancel))?;
        failed.into_iter().collect()
    }

    fn work(&self, cancel: &AtomicBool) -> Result<(), String> {
        // Also counts a job that panicked as finished: nobody may wait for it.
        struct Running<'q, 'a>(&'q Jobs<'a>);
        impl Drop for Running<'_, '_> {
            fn drop(&mut self) {
                let mut state = self.0.state.lock().unwrap();
                state.1 -= 1;
                if state.1 == 0 {
                    self.0.changed.notify_all();
                }
            }
        }
        loop {
            let mut state = self.state.lock().unwrap();
            let job = loop {
                let largest = (0..state.0.len()).max_by_key(|&i| state.0[i].0);
                if let Some(i) = largest {
                    state.1 += 1;
                    break state.0.swap_remove(i).1;
                }
                if state.1 == 0 {
                    return Ok(());
                }
                state = self.changed.wait(state).unwrap();
            };
            drop(state);
            let _running = Running(self);
            let result = if cancel.load(Ordering::Relaxed) {
                Err("Cancelled".into())
            } else {
                job(self)
            };
            if result.is_err() {
                self.state.lock().unwrap().0.clear();
                return result;
            }
        }
    }
}
