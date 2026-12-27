//! Triangulate the interior of any set of contours in one upward sweep.
//!
//! Outer contours run counterclockwise, holes clockwise, and nothing crosses,
//! which is what the boolean step guarantees. Contours may touch themselves and
//! each other. Every vertex keeps its own index even then, so caps share the
//! exact vertices of the side walls, and no vertex is ever inserted: n vertices
//! give n - 2 + 2 * holes triangles, some of zero area next to such a contact.
//!
//! Between two boundary edges the sweep keeps the part of the interior that is
//! still open below: a chain of vertices, left to right, with no convex corner
//! left to cut. A new vertex cuts corners from an end of the chain, splits it
//! where a hole begins, or joins two chains where a hole ends.
use super::{
    check,
    flat::{cross, P},
    AtomicBool,
};

const NONE: u32 = u32::MAX;

struct Span {
    left: [P; 2], // lower, upper
    right: [P; 2],
    ends: [u32; 2],  // vertices at the upper ends of these edges
    chain: [u32; 2], // first and last node
}
#[derive(Clone, Copy)]
struct Node {
    vertex: u32,
    prev: u32,
    next: u32,
}

struct Sweep<'a> {
    points: &'a [P],
    nodes: Vec<Node>,
    out: Vec<[u32; 3]>,
}

fn key([x, y]: P) -> u64 {
    let bits = |v: i32| (v as u32 ^ 1 << 31) as u64;
    bits(y) << 32 | bits(x)
}

impl Sweep<'_> {
    fn node(&mut self, vertex: u32) -> u32 {
        self.nodes.push(Node {
            vertex,
            prev: NONE,
            next: NONE,
        });
        self.nodes.len() as u32 - 1
    }
    fn at(&self, node: u32) -> P {
        self.points[self.nodes[node as usize].vertex as usize]
    }
    fn link(&mut self, a: u32, b: u32) {
        self.nodes[a as usize].next = b;
        self.nodes[b as usize].prev = a;
    }
    fn emit(&mut self, a: u32, b: u32, vertex: u32) {
        let [a, b] = [a, b].map(|n| self.nodes[n as usize].vertex);
        self.out.push([a, b, vertex]);
    }
    // Is `mid` a corner to cut between chain neighbour `far` and new vertex p?
    // Collinear vertices wait for a vertex that sees both sides, except where
    // the chain folds back on itself (a contact of two contours).
    fn cuts(&self, turn: i64, far: u32, mid: u32, p: P) -> bool {
        turn > 0
            || turn == 0 && {
                let [f, m] = [far, mid].map(|n| self.at(n));
                let dot = |j: usize| (f[j] - m[j]) as i64 * (p[j] - m[j]) as i64;
                dot(0) + dot(1) >= 0
            }
    }
    fn push_right(&mut self, chain: &mut [u32; 2], vertex: u32) {
        let p = self.points[vertex as usize];
        let mut mid = chain[1];
        loop {
            let far = self.nodes[mid as usize].prev;
            if far == NONE || !self.cuts(cross(self.at(far), self.at(mid), p), far, mid, p) {
                break;
            }
            self.emit(far, mid, vertex);
            mid = far;
        }
        chain[1] = self.node(vertex);
        self.link(mid, chain[1]);
    }
    fn push_left(&mut self, chain: &mut [u32; 2], vertex: u32) {
        let p = self.points[vertex as usize];
        let mut mid = chain[0];
        loop {
            let far = self.nodes[mid as usize].next;
            if far == NONE || !self.cuts(cross(self.at(mid), self.at(far), p), far, mid, p) {
                break;
            }
            self.emit(mid, far, vertex);
            mid = far;
        }
        chain[0] = self.node(vertex);
        self.link(chain[0], mid);
    }
    // Connect a vertex above the middle of a chain. The corners it sees are
    // contiguous, since the chain only ever turns right.
    fn split(&mut self, [head, tail]: [u32; 2], vertex: u32) -> [[u32; 2]; 2] {
        let p = self.points[vertex as usize];
        let next = |s: &Self, n: u32| s.nodes[n as usize].next;
        let sees = |s: &Self, n: u32| {
            let m = next(s, n);
            m != NONE && cross(s.at(n), s.at(m), p) > 0
        };
        let mut a = head;
        while a != tail && !sees(self, a) {
            a = next(self, a);
        }
        let mut b = a;
        while sees(self, b) {
            let m = next(self, b);
            self.emit(b, m, vertex);
            b = m;
        }
        if a == b {
            // No area below (contact, or a chain of one): the nearest vertex.
            let away = |s: &Self, n: u32| {
                let q = s.at(n);
                [0, 1]
                    .map(|j| (q[j] as i64 - p[j] as i64).pow(2))
                    .iter()
                    .sum::<i64>()
            };
            let (mut n, mut best) = (head, (away(self, head), head));
            while n != tail {
                n = next(self, n);
                best = best.min((away(self, n), n));
            }
            a = best.1;
            // Shared by both sides from here on.
            b = self.node(self.nodes[a as usize].vertex);
            let after = next(self, a);
            if after != NONE {
                self.link(b, after);
            }
        }
        let tail = if next(self, b) == NONE { b } else { tail };
        let (l, r) = (self.node(vertex), self.node(vertex));
        self.link(a, l);
        self.link(r, b);
        [[head, l], [r, tail]]
    }
}

/// None: the contours are not what they should be, and there is no output.
pub fn triangulate(
    points: &[P],
    ends: &[u32],
    cancel: &AtomicBool,
) -> Result<Option<Vec<[u32; 3]>>, String> {
    let n = points.len();
    let mut around = vec![[0u32; 2]; n]; // previous, next
    let mut start = 0;
    for &end in ends {
        for i in start..end {
            around[i as usize] = [
                if i == start { end - 1 } else { i - 1 },
                if i + 1 == end { start } else { i + 1 },
            ];
        }
        start = end;
    }
    let mut order: Vec<_> = points
        .iter()
        .zip(0u32..)
        .map(|(&p, i)| (key(p), i))
        .collect();
    order.sort_unstable();
    check(cancel)?;
    let mut sweep = Sweep {
        points,
        nodes: Vec::with_capacity(n + n / 4),
        out: Vec::with_capacity(n + 2 * ends.len()),
    };
    let mut spans: Vec<Span> = Vec::new();
    let mut opening: Vec<u32> = Vec::new(); // vertices with both edges upward
    let mut closing: Vec<u32> = Vec::new(); // vertices ending an edge or two
    let mut i = 0;
    let mut events = 0u32;
    while i < n {
        events += 1;
        if events & 4095 == 0 {
            check(cancel)?;
        }
        let (at, first) = order[i];
        let p = points[first as usize];
        while i < n && order[i].0 == at {
            let v = order[i].1;
            let [below, above] = around[v as usize].map(|q| {
                let k = key(points[q as usize]);
                [k < at, k > at]
            });
            if below[0] || above[0] {
                closing.push(v);
            } else if below[1] && above[1] {
                opening.push(v);
            } else {
                return Ok(None);
            }
            i += 1;
        }
        // Innermost first where several contours meet; usually one round of one.
        while !closing.is_empty() {
            let pending = closing.len();
            let mut from = spans.partition_point(|s| cross(s.right[0], s.right[1], p) < 0);
            let lowest = from;
            let mut j = 0;
            while j < closing.len() {
                let v = closing[j];
                let [prev, next] = around[v as usize];
                let [up_prev, up_next] = [prev, next].map(|q| key(points[q as usize]) > at);
                from = lowest;
                let mut done = false;
                while from < spans.len() {
                    let s = &mut spans[from];
                    if cross(s.left[0], s.left[1], p) > 0 {
                        break;
                    }
                    if up_next && s.ends[1] == v {
                        s.right = [p, points[next as usize]];
                        s.ends[1] = next;
                        sweep.push_right(&mut s.chain, v);
                        done = true;
                    } else if up_prev && s.ends[0] == v {
                        s.left = [p, points[prev as usize]];
                        s.ends[0] = prev;
                        sweep.push_left(&mut s.chain, v);
                        done = true;
                    } else if !up_prev && !up_next && s.ends[1] == v {
                        if s.ends[0] == v {
                            let mut a = s.chain[0];
                            while a != s.chain[1] {
                                let b = sweep.nodes[a as usize].next;
                                sweep.emit(a, b, v);
                                a = b;
                            }
                            spans.remove(from);
                            done = true;
                        } else if spans.get(from + 1).is_some_and(|t| t.ends[0] == v) {
                            let mut t = spans.remove(from + 1);
                            let s = &mut spans[from];
                            sweep.push_right(&mut s.chain, v);
                            sweep.push_left(&mut t.chain, v);
                            let after = sweep.nodes[t.chain[0] as usize].next;
                            sweep.link(s.chain[1], after);
                            s.chain[1] = t.chain[1];
                            s.right = t.right;
                            s.ends[1] = t.ends[1];
                            done = true;
                        }
                    }
                    if done {
                        break;
                    }
                    from += 1;
                }
                if done {
                    closing.swap_remove(j);
                } else {
                    j += 1;
                }
            }
            if closing.len() == pending {
                return Ok(None);
            }
        }
        // Outermost first, by the direction of the edge on the left.
        let fork = |v: u32| {
            let [prev, next] = around[v as usize].map(|q| points[q as usize]);
            let turn = cross(prev, p, next);
            (if turn > 0 { [prev, next] } else { [next, prev] }, turn)
        };
        if opening.len() > 1 {
            opening.sort_by(|&a, &b| cross(p, fork(b).0[0], fork(a).0[0]).cmp(&0).reverse());
        }
        for v in opening.drain(..) {
            let ([l, r], turn) = fork(v);
            // On an edge through or from p, the new edges tell which side.
            let side = |e: &[P; 2]| {
                let mut c = cross(e[0], e[1], p);
                for q in [l, r] {
                    if c == 0 {
                        c = cross(e[0], e[1], q);
                    }
                }
                c
            };
            let index = spans.partition_point(|s| side(&s.left) < 0);
            let inside = index > 0 && side(&spans[index - 1].right) > 0;
            let [prev, next] = around[v as usize];
            if turn > 0 && !inside {
                let node = sweep.node(v);
                spans.insert(
                    index,
                    Span {
                        left: [p, l],
                        right: [p, r],
                        ends: [prev, next],
                        chain: [node; 2],
                    },
                );
            } else if turn < 0 && inside {
                let host = &mut spans[index - 1];
                let [a, b] = sweep.split(host.chain, v);
                let other = Span {
                    left: [p, r],
                    right: host.right,
                    ends: [prev, host.ends[1]],
                    chain: b,
                };
                host.chain = a;
                host.right = [p, l];
                host.ends[1] = next;
                spans.insert(index, other);
            } else {
                return Ok(None);
            }
        }
    }
    Ok(spans.is_empty().then_some(sweep.out))
}
