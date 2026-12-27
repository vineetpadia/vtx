//! Packed binary bounds hierarchy. Leaves are ranges of a permutation, not
//! copies of the board's objects. Large objects occur only once, regardless
//! of how many small neighbours (or layers) they span.
use super::{
    check,
    parallel::{concat, threads, Jobs},
    AtomicBool, Bounds, Pt,
};
use std::sync::Mutex;

pub(super) const EMPTY: Bounds = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
pub(super) const LEAF: usize = 8;

pub(super) fn include(b: &mut Bounds, p: Bounds) {
    for j in 0..2 {
        b[j] = b[j].min(p[j]);
        b[j + 2] = b[j + 2].max(p[j + 2]);
    }
}

pub(super) fn span(a: Pt, b: Pt, pad: i64) -> Bounds {
    [
        a[0].min(b[0]).saturating_sub(pad),
        a[1].min(b[1]).saturating_sub(pad),
        a[0].max(b[0]).saturating_add(pad),
        a[1].max(b[1]).saturating_add(pad),
    ]
}

pub(super) fn overlaps(a: Bounds, b: Bounds) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

pub(super) struct Tree {
    pub boxes: Vec<Bounds>,
    ids: Vec<u32>,
    nodes: Vec<Bounds>,
}

// Left subtrees always have full leaves. Their node count is therefore
// 2 * (mid / LEAF) - 1, so a preorder array needs no child pointers.
fn split(n: usize) -> usize {
    n.div_ceil(LEAF) / 2 * LEAF
}

impl Tree {
    pub fn build(boxes: Vec<Bounds>, cancel: &AtomicBool) -> Result<Self, String> {
        if boxes.len() > u32::MAX as usize {
            return Err("PCB exceeds 32-bit spatial index space".into());
        }
        let items = items(0, &boxes);
        Self::sort(boxes, items, cancel)
    }

    /// The tree of consecutive `boxes`, with their `items`.
    pub fn join(
        count: usize,
        parts: Vec<(Vec<Bounds>, Vec<Item>)>,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let (boxes, items): (Vec<_>, Vec<_>) = parts
            .into_iter()
            .map(|(b, i)| ((b.len(), b), (i.len(), i)))
            .unzip();
        let boxes = concat(count, boxes, cancel, Vec::into_iter)?;
        let items = concat(count, items, cancel, Vec::into_iter)?;
        Self::sort(boxes, items, cancel)
    }

    fn sort(boxes: Vec<Bounds>, mut items: Vec<Item>, cancel: &AtomicBool) -> Result<Self, String> {
        let leaves = items.len().div_ceil(LEAF);
        let mut nodes = vec![EMPTY; (2 * leaves).saturating_sub(1)];
        if items.len() > ALONE {
            // Nodes above those of the last jobs, which nobody else fills.
            let above = Mutex::new(Vec::new());
            let jobs = Jobs::new();
            let root = Branch {
                items: &mut items,
                nodes: &mut nodes,
                node: 0,
            };
            let count = root.items.len();
            let (boxes, list) = (&boxes[..], &above);
            jobs.push(count, move |jobs| root.fork(boxes, list, cancel, jobs));
            jobs.run(threads(count, ALONE), cancel)?;
            let mut above = above.into_inner().unwrap();
            // Preorder: children come after their parent.
            above.sort_unstable();
            for (node, right) in above.into_iter().rev() {
                let mut bounds = nodes[node + 1];
                include(&mut bounds, nodes[right]);
                nodes[node] = bounds;
            }
        } else if !items.is_empty() {
            partition(&mut items, &boxes, &mut nodes, cancel)?;
        }
        let ids = items.iter().map(|item| item.id).collect();
        Ok(Self { boxes, ids, nodes })
    }

    pub fn visit(&self, query: Bounds, mut visit: impl FnMut(usize)) {
        if !self.ids.is_empty() {
            self.walk(&self.ids, 0, query, &mut visit);
        }
    }

    fn walk(&self, ids: &[u32], node: usize, query: Bounds, visit: &mut impl FnMut(usize)) {
        if !overlaps(self.nodes[node], query) {
            return;
        }
        if ids.len() <= LEAF {
            for &id in ids {
                if overlaps(self.boxes[id as usize], query) {
                    visit(id as usize);
                }
            }
        } else {
            let mid = split(ids.len());
            self.walk(&ids[..mid], node + 1, query, visit);
            self.walk(&ids[mid..], node + 2 * (mid / LEAF), query, visit);
        }
    }
}

// What an item is sorted by, next to it: no lookups of far away boxes.
#[derive(Clone, Copy)]
pub(super) struct Item {
    center: Pt,
    id: u32,
}

pub(super) fn items(first: usize, boxes: &[Bounds]) -> Vec<Item> {
    let mut items = Vec::with_capacity(boxes.len());
    items.extend(
        (first..)
            .zip(boxes)
            .filter(|(_, b)| **b != EMPTY)
            .map(|(id, &[x, y, u, v])| Item {
                center: [x.midpoint(u), y.midpoint(v)],
                id: id as u32,
            }),
    );
    items
}

// Subtrees of fewer items than this are not worth another thread.
const ALONE: usize = 16384;

struct Branch<'a> {
    items: &'a mut [Item],
    nodes: &'a mut [Bounds],
    node: usize, // the number of the first of `nodes`
}

impl<'a> Branch<'a> {
    fn fork(
        mut self,
        boxes: &'a [Bounds],
        above: &'a Mutex<Vec<(usize, usize)>>,
        cancel: &'a AtomicBool,
        jobs: &Jobs<'a>,
    ) -> Result<(), String> {
        while self.items.len() > ALONE {
            check(cancel)?;
            let mid = halve(self.items);
            let (left, right) = self.items.split_at_mut(mid);
            let (first, last) = self.nodes.split_at_mut(2 * (mid / LEAF));
            let last = Branch {
                items: right,
                nodes: last,
                node: self.node + first.len(),
            };
            above.lock().unwrap().push((self.node, last.node));
            jobs.push(last.items.len(), move |jobs| {
                last.fork(boxes, above, cancel, jobs)
            });
            self = Branch {
                items: left,
                nodes: &mut first[1..],
                node: self.node + 1,
            };
        }
        partition(self.items, boxes, self.nodes, cancel)
    }
}

// Split the widest spread of centres, not extents: a stack of long,
// horizontal traces should split on Y even if the board is very wide.
fn halve(items: &mut [Item]) -> usize {
    let mut bounds = EMPTY;
    for item in items.iter() {
        include(&mut bounds, span(item.center, item.center, 0));
    }
    let axis = usize::from(bounds[1].abs_diff(bounds[3]) > bounds[0].abs_diff(bounds[2]));
    let mid = split(items.len());
    items.select_nth_unstable_by_key(mid, |item| item.center[axis]);
    mid
}

// Fill the nodes of a subtree in preorder.
fn partition(
    items: &mut [Item],
    boxes: &[Bounds],
    nodes: &mut [Bounds],
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut bounds = EMPTY;
    if items.len() <= LEAF {
        for item in items.iter() {
            include(&mut bounds, boxes[item.id as usize]);
        }
    } else {
        check(cancel)?;
        let mid = halve(items);
        let (left, right) = items.split_at_mut(mid);
        let (first, last) = nodes[1..].split_at_mut(2 * (mid / LEAF) - 1);
        partition(left, boxes, first, cancel)?;
        partition(right, boxes, last, cancel)?;
        bounds = first[0];
        include(&mut bounds, last[0]);
    }
    nodes[0] = bounds;
    Ok(())
}
