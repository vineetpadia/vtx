//! Triangulate weakly simple contours (including KiCad's doubled bridges).
//!
//! Sweep the *endpoints*, not every span on every scanline. Only a span touched
//! by the current event closes. The output is pairs of triangles sharing a
//! horizontal base, encoded as one strip instance (a tip may be degenerate).
//! This avoids searching a huge fractured pour for ears, artificial diagonals
//! across holes, recursion and uninterruptible calls into a tessellator.
use super::{check, AtomicBool, Pt};

#[derive(Clone, Copy)]
struct Edge {
    a: Pt,
    b: Pt,
    opened: i64,
}

pub(super) fn cross(a: Pt, b: Pt, c: Pt) -> i128 {
    let [x, y] = a.map(i128::from);
    (b[0] as i128 - x) * (c[1] as i128 - y) - (b[1] as i128 - y) * (c[0] as i128 - x)
}

impl Edge {
    fn x(self, y: i64) -> f64 {
        if y == self.b[1] {
            return self.b[0] as f64;
        }
        self.a[0] as f64
            + (self.b[0] - self.a[0]) as f64 * (y - self.a[1]) as f64
                / (self.b[1] - self.a[1]) as f64
    }
}

// false means the fill is unreliable; the caller rolls it back and warns.
pub(super) fn triangulate(
    points: &[Pt],
    cancel: &AtomicBool,
    mut emit: impl FnMut([f64; 3], [f64; 3]),
) -> Result<bool, String> {
    check(cancel)?;
    let n = points.len();
    if n < 3 || n > u32::MAX as usize {
        return Ok(false);
    }
    let key = |[x, y]: Pt| (y, x);
    let mut events: Vec<u32> = (0..n as u32).collect();
    events.sort_unstable_by_key(|&i| key(points[i as usize]));
    let mut active: Vec<Edge> = Vec::new();
    let mut outgoing = Vec::new();
    let mut expected = 0i128;
    let mut area = 0.;
    let mut i = 0;
    while i < n {
        check(cancel)?;
        let p = points[events[i] as usize];
        // Lexicographic (y,x) includes horizontal edges. They exist only
        // between events at the same y, so never participate in interpolation.
        let left = active.partition_point(|e| cross(e.a, e.b, p) < 0);
        let mut right = left;
        let mut ending = 0;
        while right < active.len() && cross(active[right].a, active[right].b, p) == 0 {
            let e = active[right];
            if e.b == p {
                ending += 1;
            } else if key(e.b) > key(p) {
                outgoing.push(e); // vertex lying on another edge
            } else {
                return Ok(false);
            }
            right += 1;
        }
        // Handle every occurrence of the same vertex at once, preserving
        // multiplicity. Two coincident edges toggle the inside bit twice.
        let mut incoming = 0;
        while i < n && points[events[i] as usize] == p {
            if i & 4095 == 0 {
                check(cancel)?;
            }
            let j = events[i] as usize;
            let next = points[if j + 1 == n { 0 } else { j + 1 }];
            expected += cross(points[0], p, next);
            for q in [points[if j == 0 { n - 1 } else { j - 1 }], next] {
                if key(q) > key(p) {
                    outgoing.push(Edge {
                        a: p,
                        b: q,
                        opened: p[1],
                    });
                } else if q != p {
                    incoming += 1;
                }
            }
            i += 1;
        }
        if incoming != ending || (outgoing.len() ^ (right - left)) & 1 != 0 {
            return Ok(false); // crossing / inconsistent winding
        }
        // Round outward to complete even-odd pairs, including a span split
        // by insertion of a new hole between two otherwise untouched edges.
        let affected = (left & !1)..((right + 1) & !1);
        for pair in active[affected].chunks_exact_mut(2) {
            let (l, r) = (pair[0], pair[1]);
            let (y0, y1) = (l.opened, p[1]);
            if y0 < y1 {
                let top = [l.x(y0), r.x(y0), y0 as f64];
                let bot = [l.x(y1), r.x(y1), y1 as f64];
                let (w0, w1) = (top[1] - top[0], bot[1] - bot[0]);
                if w0 < -0.001 || w1 < -0.001 {
                    return Ok(false);
                }
                if w0 + w1 > 0. {
                    area += (w0 + w1) * (y1 - y0) as f64;
                    emit(top, bot);
                }
            }
            pair[0].opened = y1;
            pair[1].opened = y1;
        }
        outgoing.sort_unstable_by(|a, b| cross(p, a.b, b.b).cmp(&0));
        for e in &mut outgoing {
            e.opened = p[1];
        }
        active.splice(left..right, outgoing.drain(..));
    }
    // Exact signed double area of the stored contour vs the actual sum
    // of the emitted strips, before quantization to the GPU coordinate grid.
    let expected = expected.unsigned_abs() as f64;
    Ok(active.is_empty() && area > 0. && (area - expected).abs() <= expected * 1e-7 + 0.5)
}

// Some old boards contain small genuinely self-crossing islands. The fast
// sweep above deliberately rejects them. Split at every crossing and use the
// even-odd rule as a *reported* approximation. Bound the quadratic fallback
// so that even a corrupt pour cannot force unbounded scratch/output growth.
pub(super) fn crossing_fill(points: &[Pt], mut emit: impl FnMut([f64; 3], [f64; 3])) -> bool {
    if points.len() > 128 {
        return false;
    }
    let edges: Vec<_> = points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(&a, &b)| (a, b))
        .collect();
    let mut levels: Vec<_> = points.iter().map(|p| p[1] as f64).collect();
    let opposite = |u: i128, v: i128| u.signum() * v.signum() == -1;
    for (i, &(a, b)) in edges.iter().enumerate() {
        for &(c, d) in &edges[..i] {
            let (u, v) = (cross(a, b, c), cross(a, b, d));
            if opposite(u, v) && opposite(cross(c, d, a), cross(c, d, b)) {
                levels.push(c[1] as f64 + (d[1] - c[1]) as f64 * u as f64 / (u - v) as f64);
                if levels.len() > points.len() + 64 {
                    return false;
                }
            }
        }
    }
    if levels.len() == points.len() {
        return false;
    }
    levels.sort_unstable_by(f64::total_cmp);
    levels.dedup();
    let mut spans = Vec::new();
    let mut painted = false;
    for ys in levels.windows(2) {
        spans.clear();
        let mid = (ys[0] + ys[1]) * 0.5;
        for &(a, b) in &edges {
            if (a[1] as f64 > mid) != (b[1] as f64 > mid) {
                let x = |y: f64| {
                    a[0] as f64 + (b[0] - a[0]) as f64 * (y - a[1] as f64) / (b[1] - a[1]) as f64
                };
                spans.push((x(mid), x(ys[0]), x(ys[1])));
            }
        }
        spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        for pair in spans.chunks_exact(2) {
            let (l, r) = (pair[0], pair[1]);
            if r.0 > l.0 {
                emit([l.1, r.1, ys[0]], [l.2, r.2, ys[1]]);
                painted = true;
            }
        }
    }
    painted
}
