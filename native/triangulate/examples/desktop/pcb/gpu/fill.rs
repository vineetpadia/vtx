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

// Below 2 m, differences and their products fit 32 and 64 bits.
fn near(points: &[Pt]) -> Option<Pt> {
    let (mut lo, mut hi) = (points[0], points[0]);
    for p in points {
        for j in 0..2 {
            lo[j] = lo[j].min(p[j]);
            hi[j] = hi[j].max(p[j]);
        }
    }
    (0..2)
        .all(|j| hi[j].abs_diff(lo[j]) < 1 << 31)
        .then_some(lo)
}

fn near_cross(a: Pt, b: Pt, c: Pt) -> i64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn key([x, y]: Pt) -> (i64, i64) {
    (y, x)
}

// Row, column and index in one integer sort far faster than indices that
// look up their point for every comparison.
fn near_event(i: usize, p: Pt, lo: Pt) -> u128 {
    let [x, y] = [0, 1].map(|j| (p[j] - lo[j]) as u128);
    y << 64 | x << 32 | i as u128
}
fn sort(events: &mut [u128]) {
    events.sort_unstable_by_key(|e| e >> 32);
}

// The strip between two edges, or None if they are in the wrong order.
fn strip(l: Edge, r: Edge, y0: i64, y1: i64) -> Option<([f64; 3], [f64; 3], f64)> {
    let top = [l.x(y0), r.x(y0), y0 as f64];
    let bot = [l.x(y1), r.x(y1), y1 as f64];
    let (w0, w1) = (top[1] - top[0], bot[1] - bot[0]);
    (w0 >= -0.001 && w1 >= -0.001).then_some((top, bot, w0 + w1))
}

// Exact signed double area of the stored contour vs the actual sum
// of the emitted strips, before quantization to the GPU coordinate grid.
fn complete(area: f64, expected: i128) -> bool {
    let expected = expected.unsigned_abs() as f64;
    area > 0. && (area - expected).abs() <= expected * 1e-7 + 0.5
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
    let mut active = Vec::new();
    let mut area = 0.;
    let close = |l: Edge, r: Edge, y: i64| {
        let Some((top, bot, width)) = strip(l, r, l.opened, y) else {
            return false;
        };
        if width > 0. {
            area += width * (y - l.opened) as f64;
            emit(top, bot);
        }
        true
    };
    let expected = if let Some(lo) = near(points) {
        let all = points.iter().enumerate();
        let mut events: Vec<_> = all.map(|(i, &p)| near_event(i, p, lo)).collect();
        sort(&mut events);
        let event = |i: usize| events.get(i).map(|&e| e as u32 as usize);
        sweep(points, event, near_cross, &mut active, cancel, close)?
    } else {
        let mut events: Vec<u32> = (0..n as u32).collect();
        events.sort_unstable_by_key(|&i| key(points[i as usize]));
        let event = |i: usize| events.get(i).map(|&e| e as usize);
        sweep(points, event, cross, &mut active, cancel, close)?
    };
    Ok(expected.is_some_and(|expected| active.is_empty() && complete(area, expected)))
}

// `event` is the i-th point to visit, in key order. Returns the signed area
// of the contour if it is consistent.
fn sweep<N: Copy + Ord + Default + Into<i128>>(
    points: &[Pt],
    event: impl Fn(usize) -> Option<usize>,
    cross: impl Fn(Pt, Pt, Pt) -> N,
    active: &mut Vec<Edge>,
    cancel: &AtomicBool,
    mut close: impl FnMut(Edge, Edge, i64) -> bool,
) -> Result<Option<i128>, String> {
    let n = points.len();
    let zero = N::default();
    let mut outgoing = Vec::new();
    let mut expected = 0i128;
    let mut i = 0;
    while let Some(first) = event(i) {
        check(cancel)?;
        let p = points[first];
        // Lexicographic (y,x) includes horizontal edges. They exist only
        // between events at the same y, so never participate in interpolation.
        let left = active.partition_point(|e| cross(e.a, e.b, p) < zero);
        let mut right = left;
        let mut ending = 0;
        while right < active.len() && cross(active[right].a, active[right].b, p) == zero {
            let e = active[right];
            if e.b == p {
                ending += 1;
            } else if key(e.b) > key(p) {
                outgoing.push(e); // vertex lying on another edge
            } else {
                return Ok(None);
            }
            right += 1;
        }
        // Handle every occurrence of the same vertex at once, preserving
        // multiplicity. Two coincident edges toggle the inside bit twice.
        let mut incoming = 0;
        while let Some(j) = event(i).filter(|&j| points[j] == p) {
            if i & 4095 == 0 {
                check(cancel)?;
            }
            let next = points[if j + 1 == n { 0 } else { j + 1 }];
            expected += cross(points[0], p, next).into();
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
            return Ok(None); // crossing / inconsistent winding
        }
        // Round outward to complete even-odd pairs, including a span split
        // by insertion of a new hole between two otherwise untouched edges.
        let affected = (left & !1)..((right + 1) & !1);
        for pair in active[affected].chunks_exact_mut(2) {
            if pair[0].opened < p[1] && !close(pair[0], pair[1], p[1]) {
                return Ok(None);
            }
            pair[0].opened = p[1];
            pair[1].opened = p[1];
        }
        outgoing.sort_unstable_by(|a, b| cross(p, a.b, b.b).cmp(&zero));
        for e in &mut outgoing {
            e.opened = p[1];
        }
        if outgoing.len() == right - left {
            active[left..right].copy_from_slice(&outgoing);
            outgoing.clear();
        } else {
            active.splice(left..right, outgoing.drain(..));
        }
    }
    Ok(Some(expected))
}

// The sweep of a big pour takes longer than everything else on many boards.
// Cut it into bands of rows, each of which starts from the edges that cross
// its first row. `join` accepts the result only if these are, one by one, the
// edges at the end of the band before: then a single sweep, being in the same
// state there, would have emitted the same strips.
const BAND: usize = 16384;

/// Where to cut a contour, if it is worth it.
#[derive(Clone)]
pub(super) struct Rows {
    lo: Pt,
    pub first: Vec<i64>, // of all bands but one
}

pub(super) fn rows(points: &[Pt]) -> Option<Rows> {
    let n = points.len();
    if n < 2 * BAND || n > u32::MAX as usize {
        return None;
    }
    let lo = near(points)?;
    let mut sample: Vec<_> = points.iter().step_by(n / 1024).map(|p| p[1]).collect();
    sample.sort_unstable();
    let bands = (n / BAND).min(32);
    let mut first: Vec<_> = (1..bands)
        .map(|i| sample[i * sample.len() / bands])
        .collect();
    first.dedup();
    // Many points on one row leave bands of unequal height.
    (first.len() + 1 == bands).then_some(Rows { lo, first })
}

pub(super) struct Band<T> {
    strips: Vec<T>,
    areas: Vec<f64>,
    late: Vec<(usize, Edge, Edge, i64)>, // strips opened in an earlier band
    before: Vec<Edge>,
    after: Vec<Edge>,
    expected: Option<i128>,
}

// While a band does not know the first row of a strip, it notes the place of
// the edge in `before` instead, as a row above all others.
const EARLIER: i64 = i64::MIN;
fn earlier(row: i64) -> Option<usize> {
    (row < EARLIER / 2).then(|| (row - EARLIER) as usize)
}

/// None if so many edges cross its first row that a band cannot pay off.
pub(super) fn band<T>(
    points: &[Pt],
    rows: &Rows,
    index: usize,
    cancel: &AtomicBool,
    mut emit: impl FnMut([f64; 3], [f64; 3]) -> T,
) -> Result<Option<Band<T>>, String> {
    let start = index.checked_sub(1).map_or(i64::MIN, |i| rows.first[i]);
    let end = rows.first.get(index).copied().unwrap_or(i64::MAX);
    let mut events = Vec::with_capacity(2 * BAND);
    let mut before = Vec::new();
    let mut p = points[points.len() - 1];
    for (i, &q) in points.iter().enumerate() {
        if (p[1] < start) != (q[1] < start) {
            let (a, b) = if p[1] < q[1] { (p, q) } else { (q, p) };
            before.push(Edge { a, b, opened: 0 });
            if before.len() > BAND {
                return Ok(None);
            }
        }
        if start <= q[1] && q[1] < end {
            events.push(near_event(i, q, rows.lo));
        }
        p = q;
    }
    sort(&mut events);
    // In their order just above the first row.
    let slope = |e: &Edge| (e.b[0] - e.a[0]) as f64 / (e.b[1] - e.a[1]) as f64;
    before.sort_unstable_by(|e, f| {
        e.x(start)
            .total_cmp(&f.x(start))
            .then(slope(f).total_cmp(&slope(e)))
            .then((e.a, e.b).cmp(&(f.a, f.b)))
    });
    for (row, e) in (EARLIER..).zip(&mut before) {
        e.opened = row;
    }
    let mut after = before.clone();
    let mut strips = Vec::with_capacity(events.len());
    let mut areas = Vec::with_capacity(events.len());
    let mut late = Vec::new();
    let expected = sweep(
        points,
        |i| events.get(i).map(|&e| e as u32 as usize),
        near_cross,
        &mut after,
        cancel,
        |l, r, y| {
            let known = if earlier(l.opened).is_some() {
                late.push((strips.len(), l, r, y));
                y
            } else {
                l.opened
            };
            let Some((top, bot, width)) = strip(l, r, known, y) else {
                return false;
            };
            if width > 0. || known == y {
                areas.push(width * (y - known) as f64);
                strips.push(emit(top, bot));
            }
            true
        },
    )?;
    Ok(Some(Band {
        strips,
        areas,
        late,
        before,
        after,
        expected,
    }))
}

/// The strips `triangulate` would emit, and what it would return. None if
/// this cannot be told from the bands.
pub(super) fn join<T>(
    bands: impl IntoIterator<Item = Option<Band<T>>>,
    mut emit: impl FnMut([f64; 3], [f64; 3]) -> T,
) -> Option<(Vec<Vec<T>>, bool)> {
    let mut active: Vec<Edge> = Vec::new();
    let mut area = 0.;
    let mut expected = 0;
    let mut strips = Vec::new();
    for band in bands {
        let mut band = band?;
        if active.len() != band.before.len()
            || !active
                .iter()
                .zip(&band.before)
                .all(|(e, f)| (e.a, e.b) == (f.a, f.b))
        {
            return None;
        }
        let Some(part) = band.expected else {
            return Some((strips, false));
        };
        expected += part;
        // Backwards, since strips without any width have to go.
        for (i, l, r, y) in band.late.into_iter().rev() {
            let opened = active[earlier(l.opened)?].opened;
            let Some((top, bot, width)) = strip(l, r, opened, y) else {
                return Some((strips, false));
            };
            if width > 0. {
                band.areas[i] = width * (y - opened) as f64;
                band.strips[i] = emit(top, bot);
            } else {
                band.areas.remove(i);
                band.strips.remove(i);
            }
        }
        // Add up in the order of a single sweep, for the same rounding.
        area = band.areas.iter().fold(area, |sum, a| sum + a);
        for e in &mut band.after {
            if let Some(i) = earlier(e.opened) {
                e.opened = active[i].opened;
            }
        }
        active = band.after;
        strips.push(band.strips);
    }
    let whole = active.is_empty() && complete(area, expected);
    Some((strips, whole))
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
