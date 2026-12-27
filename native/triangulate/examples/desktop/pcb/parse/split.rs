//! Items on several threads, with the result of reading them in file order.
//!
//! The header is complete by then: workers share its nets and start from its
//! layers. What else depends on the items before is the order in which nets
//! and warnings are first seen. Workers note those per task, and replaying the
//! notes in file order numbers nets, words and limits warnings as one reader
//! would. A task that adds a *layer* is simply read again: wildcards, via
//! spans and the layer limit depend on the whole list at that point.
use super::{
    super::Embedded,
    parallel,
    syntax::{Ahead, Piece},
    Board, Component, Expr, HashMap, Object, Reader, Transform, BUDGET, CANCELLED,
};

#[cfg(test)]
mod tests;

const GRAIN: usize = if cfg!(test) { 256 } else { 8 << 10 };

pub(super) struct Fork<'a> {
    base: &'a Reader<'a>,
    seen: Vec<usize>, // by new net: the last task (from 1) that noted it
    task: usize,
    notes: Vec<Note>,
}

enum Note {
    Warning(String),
    Name(usize),
    // An undeclared code may be named by any of its uses. The first one
    // *in the file* counts, which a worker cannot know.
    Code(usize, u32, String),
}

struct Part {
    objects: Vec<Object>,
    components: Vec<Component>,
    embedded: Vec<Embedded>,
    notes: Vec<Note>,
    grown: bool,  // needs a layer that is not in the header
    spent: usize, // of the budget for generated pieces
}

#[derive(Clone, Copy)]
enum Task<'t, 'a> {
    Files(Expr<'a>),
    Items(&'t [Expr<'a>]),
}

enum Step<'a> {
    Ahead(Piece<'a>),
    Read(usize), // a task
    Large(usize, Expr<'a>),
}

impl Fork<'_> {
    // Whether this task meets a net for the first time.
    fn first(&mut self, id: usize) -> bool {
        let last = &mut self.seen[id - self.base.board.nets.len()];
        std::mem::replace(last, self.task) != self.task
    }
}

impl Reader<'_> {
    pub(super) fn new_net(&mut self, name: &str) -> usize {
        let id = self.board.nets.len();
        self.board.nets.push(name.to_owned());
        let Some(fork) = &mut self.fork else {
            return id;
        };
        fork.seen.push(fork.task);
        let id = fork.base.board.nets.len() + id;
        fork.notes.push(Note::Name(id));
        id
    }

    pub(super) fn known_name(&mut self, name: &str) -> Option<usize> {
        let Some(fork) = &mut self.fork else {
            return self.names.get(name).copied();
        };
        if let Some(&id) = fork.base.names.get(name) {
            return Some(id);
        }
        let id = *self.names.get(name)?;
        if fork.first(id) {
            fork.notes.push(Note::Name(id));
        }
        Some(id)
    }

    /// The net of a code from the header, or one this reader resolved itself.
    pub(super) fn declared(&self, code: u32) -> Option<usize> {
        match &self.fork {
            Some(fork) => fork.base.codes.get(&code).copied(),
            None => self.codes.get(&code).copied(),
        }
    }

    pub(super) fn coded_net(&mut self, code: u32, name: &str) -> usize {
        if let Some(fork) = &mut self.fork {
            let nets = &mut self.board.nets;
            let id = *self.codes.entry(code).or_insert_with(|| {
                nets.push(String::new());
                fork.seen.push(0);
                fork.base.board.nets.len() + nets.len() - 1
            });
            if fork.first(id) {
                fork.notes.push(Note::Code(id, code, name.to_owned()));
            }
            return id;
        }
        let id = if name.is_empty() {
            self.warn("Undeclared numeric net; using its code");
            self.named_net(&format!("Net {code}"))
        } else {
            self.named_net(name)
        };
        self.codes.insert(code, id);
        id
    }

    /// The last warning is new.
    pub(super) fn note_warning(&mut self) {
        if let (Some(fork), Some(text)) = (&mut self.fork, self.board.warnings.last()) {
            fork.notes.push(Note::Warning(text.clone()));
        }
    }

    fn fork(&self) -> Reader<'_> {
        Reader {
            board: Board {
                layers: self.board.layers.clone(),
                ..Board::default()
            },
            names: HashMap::new(),
            codes: HashMap::new(),
            source: self.source,
            setup: self.setup.clone(),
            margins: Default::default(),
            budget: BUDGET,
            vars: self.vars.clone(),
            cancel: self.cancel,
            recent: 0,
            fork: Some(Fork {
                base: self,
                seen: Vec::new(),
                task: 0,
                notes: Vec::new(),
            }),
        }
    }

    fn task(&mut self, task: Task<'_, '_>) {
        match task {
            Task::Files(e) => self.embedded(e),
            Task::Items(items) => self.items(items, Transform::identity(), None),
        }
    }

    // Read a task as if it were the first one after the header.
    fn part(&mut self, task: Task<'_, '_>) -> Result<Part, String> {
        let layers = self.board.layers.len();
        if let Some(fork) = &mut self.fork {
            fork.task += 1;
        }
        self.budget = BUDGET;
        // Components are numbered from zero again: forget whose fields these were.
        self.vars.forget();
        self.task(task);
        let spent = BUDGET - self.budget;
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        let grown = self.board.layers.len() > layers;
        self.board.layers.truncate(layers);
        // Spelled out so that no future result of an item gets lost here.
        let Board {
            version: _,
            thickness: _,
            layers: _,
            nets: _, // kept: `names`, `codes` and `seen` refer to them
            components,
            objects,
            warnings,
            stackup: _,
            embedded,
        } = &mut self.board;
        warnings.clear();
        Ok(Part {
            objects: std::mem::take(objects),
            components: std::mem::take(components),
            embedded: std::mem::take(embedded),
            notes: self
                .fork
                .as_mut()
                .map(|fork| std::mem::take(&mut fork.notes))
                .unwrap_or_default(),
            grown,
            spent,
        })
    }

    /// Everything after the header. Embedded files of the board come first.
    pub(super) fn sections<'e>(
        &mut self,
        threads: usize,
        files: &[Expr<'e>],
        items: &[Vec<Expr<'e>>],
    ) -> Result<(), String> {
        let mut tasks: Vec<_> = files.iter().map(|&e| Task::Files(e)).collect();
        if threads == 1 {
            tasks.extend(items.iter().map(|items| Task::Items(items)));
            tasks.into_iter().for_each(|task| self.task(task));
            return Ok(());
        }
        // Balance bytes, not items: one zone can be megabytes.
        let total: usize = items.iter().flatten().map(|e| e.len()).sum();
        let grain = (total / (16 * threads)).max(GRAIN);
        let large = |e: &Expr<'_>| e.key == "zone" && e.len() >= 2 * grain;
        for items in items {
            for items in items.chunk_by(|a, b| !large(a) && !large(b)) {
                let mut size = 0;
                let full = |e: &Expr<'_>| {
                    size += e.len() + 16;
                    let full = size >= grain;
                    if full {
                        size = 0;
                    }
                    full
                };
                tasks.extend(items.split_inclusive(full).map(Task::Items));
            }
        }

        // Large zones wait until all threads have read their points.
        let mut first = Vec::new();
        let mut last = Vec::new();
        for (i, task) in tasks.iter().enumerate() {
            match task {
                Task::Items([zone]) if large(zone) => {
                    first.extend(
                        zone.pieces(grain)
                            .into_iter()
                            .map(|p| (grain, Step::Ahead(p))),
                    );
                    last.push((zone.len(), Step::Large(i, *zone)));
                }
                Task::Items(items) => {
                    first.push((items.iter().map(|e| e.len()).sum(), Step::Read(i)));
                }
                Task::Files(e) => first.push((e.len(), Step::Read(i))),
            }
        }
        let base = self.board.nets.len();
        let layers = self.board.layers.len();
        let mut parts: Vec<_> = tasks.iter().map(|_| None).collect();
        let mut names = Vec::new();
        let mut ahead = Ahead::default();
        for steps in [first, last] {
            let mut runs = Vec::new();
            let this = &*self;
            let shares = parallel::share(
                threads,
                steps,
                |(size, _)| size / (2 * grain),
                self.cancel,
                || this.fork(),
                |reader, (_, step)| {
                    Ok(match step {
                        Step::Ahead(piece) => Err(piece.read(reader.cancel)?),
                        Step::Read(i) => Ok((i, reader.part(tasks[i])?)),
                        Step::Large(i, zone) => {
                            let zone = zone.with(&ahead);
                            Ok((i, reader.part(Task::Items(&[zone]))?))
                        }
                    })
                },
            )?;
            for (reader, found) in shares {
                for (_, found) in found {
                    match found {
                        Err(found) => runs.push(found),
                        Ok((i, part)) => parts[i] = Some((names.len(), part)),
                    }
                }
                names.push(reader.board.nets);
            }
            ahead = Ahead::new(runs);
        }

        const UNKNOWN: usize = usize::MAX;
        let mut nets: Vec<_> = names.iter().map(|n| vec![UNKNOWN; n.len()]).collect();
        let mut objects = Vec::with_capacity(parts.len());
        for (part, &task) in parts.into_iter().zip(&tasks) {
            let (worker, mut part) = part.ok_or("PCB worker lost a task")?;
            // One reader has only what the tasks before left of the budget.
            if part.grown || part.spent > self.budget || self.board.layers.len() != layers {
                self.task(task);
                let read = std::mem::take(&mut self.board.objects);
                objects.push((read.len(), (read, None)));
                continue;
            }
            self.budget -= part.spent;
            for note in part.notes {
                match note {
                    Note::Warning(text) => self.warn(&text),
                    Note::Name(id) => {
                        let net = &mut nets[worker][id - base];
                        if *net == UNKNOWN {
                            *net = self.named_net(&names[worker][id - base]);
                        }
                    }
                    Note::Code(id, code, name) => {
                        nets[worker][id - base] = match self.declared(code) {
                            Some(net) => net,
                            None => self.coded_net(code, &name),
                        };
                    }
                }
            }
            let first = self.board.components.len();
            self.board.components.append(&mut part.components);
            self.board.embedded.append(&mut part.embedded);
            objects.push((part.objects.len(), (part.objects, Some((worker, first)))));
        }
        self.board.objects = parallel::concat(threads, objects, self.cancel, |(part, from)| {
            let nets = &nets;
            part.into_iter().map(move |mut object| {
                if let Some((worker, first)) = from {
                    if object.net >= base {
                        object.net = nets[worker][object.net - base];
                    }
                    if let Some(id) = &mut object.component {
                        *id += first;
                    }
                }
                object
            })
        })?;
        Ok(())
    }
}
