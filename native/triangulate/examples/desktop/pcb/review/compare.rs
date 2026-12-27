//! Compare copper *items*, not pixels and not UUID sets. A re-save can
//! renumber nets, reverse tracks and replace every routing UUID. Cancel equal
//! artwork as a multiset, then pair remaining edits by source identity.
use super::super::Shape;
use super::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::{AtomicBool, Ordering},
};

pub struct Comparison {
    /// Current board followed by old geometry for the overlay only. Neither
    /// the loaded board nor the cached GPU scene is modified.
    pub board: Board,
    pub changes: Vec<Change>,
    pub unchanged: usize,
    pub marks: Marks,
}
impl Comparison {
    pub fn counts(&self) -> [usize; 3] {
        let mut counts = [0; 3];
        for c in &self.changes {
            counts[match (c.before, c.after) {
                (None, _) => 0,
                (_, None) => 1,
                _ => 2,
            }] += 1;
        }
        counts
    }

    /// Keep an edit if either endpoint matches. Old shapes are appended in
    /// change order; compact that suffix, never the current revision's IDs.
    pub fn restrict(&mut self, layer: Option<usize>, net: Option<usize>) {
        if layer.is_none() && net.is_none() {
            return;
        }
        let board = &mut self.board;
        let colors = Arc::make_mut(&mut self.marks);
        let mut end = colors
            .iter()
            .position(|m| m & OLD != 0)
            .unwrap_or(colors.len());
        self.changes.retain_mut(|c| {
            let keep = c.before.into_iter().chain(c.after).any(|id| {
                let o = &board.objects[id];
                net.is_none_or(|n| o.net == n) && copper(board, o, layer)
            });
            if keep {
                if let Some(i) = c.before {
                    board.objects.swap(end, i);
                    colors.swap(end, i);
                    c.before = Some(end);
                    end += 1;
                }
            } else if let Some(i) = c.after {
                colors[i] = 0;
            }
            keep
        });
        board.objects.truncate(end);
        colors.truncate(end);
    }
}

#[derive(Clone, Copy)]
pub struct Change {
    pub before: Option<usize>, // index in overlay, not in the original board
    pub after: Option<usize>,
}
impl Change {
    pub fn status(self) -> &'static str {
        match (self.before, self.after) {
            (None, _) => "added",
            (_, None) => "removed",
            _ => "changed",
        }
    }
}

#[derive(Hash, PartialEq, Eq, PartialOrd, Ord)]
enum Ink<'a> {
    Line(Pt, Pt, i64),
    Arc(Pt, Pt, Pt, i64),
    Rect(Pt, Pt, u64, i64),
    Polygon(Vec<Pt>),
    Text(Pt, Pt, u64, bool, [i8; 2], bool, u64, i64, &'a str),
}

// Lexicographically least cyclic shift, including repeated vertices along
// fracture bridges. Linear even for a contour of identical points.
fn rotate(path: &mut [Pt]) {
    let n = path.len();
    let (mut a, mut b, mut k) = (0, 1, 0);
    while a < n && b < n && k < n {
        let (x, y) = (path[(a + k) % n], path[(b + k) % n]);
        if x == y {
            k += 1;
            continue;
        }
        if x > y {
            a += k + 1;
            if a == b {
                a += 1;
            }
        } else {
            b += k + 1;
            if a == b {
                b += 1;
            }
        }
        k = 0;
    }
    path.rotate_left(a.min(b));
}
fn polygon(points: &[Pt]) -> Vec<Pt> {
    let mut p = points.to_vec();
    p.dedup();
    if p.len() > 1 && p.first() == p.last() {
        p.pop();
    }
    rotate(&mut p);
    let mut rev = p.clone();
    rev.reverse();
    rotate(&mut rev);
    p.min(rev)
}
#[derive(Hash, PartialEq, Eq)]
struct Key<'a> {
    kind: u32,
    net: &'a str,
    layers: Vec<&'a str>,
    drill: Option<(Pt, Pt, i64, bool)>,
    ink: Vec<Ink<'a>>,
}
fn key<'a>(b: &'a Board, o: &'a Object) -> Key<'a> {
    let mut layers: Vec<_> = o
        .layers
        .iter()
        .filter(|l| !o.bare().contains(l))
        .map(|&i| b.layers[i].as_str())
        .filter(|s| s.ends_with(".Cu"))
        .collect();
    layers.sort_unstable();
    let mut ink: Vec<_> = o
        .shapes
        .iter()
        .filter_map(|s| {
            Some(match *s {
                Shape::Stroke(a, b, w) => Ink::Line(a.min(b), a.max(b), w),
                Shape::Arc(a, m, b, w) => Ink::Arc(a.min(b), m, a.max(b), w),
                Shape::Rect {
                    center,
                    size,
                    angle,
                    radius,
                } => Ink::Rect(
                    center,
                    size,
                    (angle.rem_euclid(180.) + 0.).to_bits(),
                    radius,
                ),
                Shape::Polygon(ref points) => Ink::Polygon(polygon(points)),
                Shape::Text {
                    at,
                    size,
                    angle,
                    mirror,
                    style,
                    ref text,
                } => {
                    if style.outlined {
                        return None;
                    }
                    Ink::Text(
                        at,
                        size,
                        (angle.rem_euclid(360.) + 0.).to_bits(),
                        mirror,
                        style.align,
                        style.italic,
                        style.line_spacing.to_bits(),
                        o.width,
                        text,
                    )
                }
            })
        })
        .collect();
    ink.sort_unstable();
    Key {
        kind: o.kind as u32,
        net: &b.nets[o.net],
        layers,
        drill: o.drill.map(|(a, b, w)| (a.min(b), a.max(b), w, o.plated())),
        ink,
    }
}

// Equal artwork first. Only use a UUID to call something a change if
// there is a counterpart; a missing ID is never a shared identity.
fn pair(
    before: &Board,
    after: &Board,
    cancel: &AtomicBool,
) -> Result<(Vec<Change>, usize), String> {
    let mut pool: HashMap<Key<'_>, VecDeque<usize>> = HashMap::new();
    let mut old = Vec::new();
    for (i, o) in before.objects.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        if copper(before, o, None) {
            old.push(i);
            pool.entry(key(before, o)).or_default().push_back(i);
        }
    }
    let mut used = vec![false; before.objects.len()];
    let mut new = Vec::new();
    let mut unchanged = 0;
    for (j, o) in after.objects.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        if !copper(after, o, None) {
            continue;
        }
        let equal = pool.get_mut(&key(after, o)).and_then(|ids| {
            // With coincident duplicate tracks, preserve a stable UUID match
            // so an edit of the *other* track remains a change, not +/-.
            if ids.len() > 1 && o.uuid.is_some() {
                if let Some(k) = ids.iter().position(|&i| before.objects[i].uuid == o.uuid) {
                    return ids.remove(k);
                }
            }
            ids.pop_front()
        });
        if let Some(i) = equal {
            used[i] = true;
            unchanged += 1;
        } else {
            new.push(j);
        }
    }
    drop(pool);
    let mut by_id: HashMap<_, VecDeque<usize>> = HashMap::new();
    for &i in &old {
        let o = &before.objects[i];
        if !used[i] {
            if let Some(id) = o.uuid.as_deref() {
                by_id.entry((o.kind as u32, id)).or_default().push_back(i);
            }
        }
    }
    let mut changes = Vec::new();
    for j in new {
        let o = &after.objects[j];
        let was = o
            .uuid
            .as_deref()
            .and_then(|id| by_id.get_mut(&(o.kind as u32, id)))
            .and_then(VecDeque::pop_front);
        if let Some(i) = was {
            used[i] = true;
        }
        changes.push(Change {
            before: was,
            after: Some(j),
        });
    }
    changes.extend(old.into_iter().filter(|&i| !used[i]).map(|i| Change {
        before: Some(i),
        after: None,
    }));
    Ok((changes, unchanged))
}

fn remap(names: &mut Vec<String>, old: &[String]) -> Vec<usize> {
    let mut index: HashMap<_, _> = names
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, s)| (s, i))
        .collect();
    old.iter()
        .map(|s| {
            *index.entry(s.clone()).or_insert_with(|| {
                names.push(s.clone());
                names.len() - 1
            })
        })
        .collect()
}

pub fn compare(after: &Board, path: &Path, cancel: &AtomicBool) -> Result<Comparison, String> {
    let before = super::super::parse(
        &std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?,
        cancel,
    )?;
    overlay(after, before, cancel)
}
pub(super) fn overlay(
    after: &Board,
    mut before: Board,
    cancel: &AtomicBool,
) -> Result<Comparison, String> {
    let (mut changes, unchanged) = pair(&before, after, cancel)?;
    let mut board = after.clone();
    let mut marks = vec![0; board.objects.len()];
    board
        .warnings
        .extend(before.warnings.into_iter().map(|s| format!("Before: {s}")));
    let layers = remap(&mut board.layers, &before.layers);
    let nets = remap(&mut board.nets, &before.nets);
    let mut parts = HashMap::new();
    let old_components = &before.components;
    let old_layers = &before.layers;
    for c in &mut changes {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        if let Some(i) = c.after {
            marks[i] = if c.before.is_some() { CHANGED } else { ADDED };
        }
        if let Some(i) = c.before {
            let o = &mut before.objects[i];
            o.net = nets[o.net];
            o.component = o.component.map(|j| {
                *parts.entry(j).or_insert_with(|| {
                    let mut part = old_components[j].clone();
                    part.layer = layers[part.layer];
                    board.components.push(part);
                    board.components.len() - 1
                })
            });
            o.layers.retain(|&l| old_layers[l].ends_with(".Cu"));
            for l in &mut o.layers {
                *l = layers[*l];
            }
            if let Some(contact) = &mut o.contact {
                for l in &mut Arc::make_mut(contact).bare {
                    *l = layers[*l];
                }
            }
            c.before = Some(board.objects.len());
            board.objects.push(o.clone());
            marks.push(if c.after.is_some() { PREVIOUS } else { REMOVED });
        }
    }
    Ok(Comparison {
        board,
        changes,
        unchanged,
        marks: Arc::new(marks),
    })
}
