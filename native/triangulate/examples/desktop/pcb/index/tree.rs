//! Packed binary bounds hierarchy. Leaves are ranges of a permutation, not
//! copies of the board's objects. Large objects occur only once, regardless
//! of how many small neighbours (or layers) they span.
use super::{check, AtomicBool, Bounds, Pt};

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
        let mut ids = Vec::with_capacity(boxes.len());
        ids.extend((0..boxes.len() as u32).filter(|&id| boxes[id as usize] != EMPTY));
        let mut nodes = Vec::with_capacity(2 * ids.len().div_ceil(LEAF));
        if !ids.is_empty() {
            partition(&mut ids, &boxes, &mut nodes, cancel)?;
        }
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

fn partition(
    ids: &mut [u32],
    boxes: &[Bounds],
    nodes: &mut Vec<Bounds>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    check(cancel)?;
    let mut bounds = EMPTY;
    if ids.len() <= LEAF {
        for &id in ids.iter() {
            include(&mut bounds, boxes[id as usize]);
        }
        nodes.push(bounds);
        return Ok(());
    }
    // Split the widest spread of centres, not extents: a stack of long,
    // horizontal traces should split on Y even if the board is very wide.
    for &id in ids.iter() {
        let [x, y, u, v] = boxes[id as usize];
        let center = [x.midpoint(u), y.midpoint(v)];
        include(&mut bounds, span(center, center, 0));
    }
    let axis = usize::from(bounds[1].abs_diff(bounds[3]) > bounds[0].abs_diff(bounds[2]));
    let mid = split(ids.len());
    ids.select_nth_unstable_by_key(mid, |&id| {
        let b = boxes[id as usize];
        b[axis].midpoint(b[axis + 2])
    });
    let node = nodes.len();
    nodes.push(EMPTY);
    let (left, right) = ids.split_at_mut(mid);
    partition(left, boxes, nodes, cancel)?;
    let right_node = nodes.len();
    partition(right, boxes, nodes, cancel)?;
    bounds = nodes[node + 1];
    include(&mut bounds, nodes[right_node]);
    nodes[node] = bounds;
    Ok(())
}
