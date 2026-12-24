//! Static, world-space surface queries. The caller retains the original triangle
//! slice, in its original order. Neither winding nor closed solids are assumed.
use super::geometry::Triangle;
use super::vec3::{add, cross, dot, mul, sub, P};
use std::sync::atomic::{AtomicBool, Ordering};

type Bounds = [P; 2];
const LEAF: usize = 4;
// Pathological overlapping bounds can defeat every spatial cull. Fail explicitly
// instead of returning a partial result or doing a trillion primitive tests.
const MAX_PAIR_TESTS: usize = 20_000_000;

#[derive(Default, Debug)]
struct Node {
    bounds: Bounds,
    // count == 0: first and first + 1 are children. Otherwise an index range.
    first: usize,
    count: usize,
}

#[derive(Debug)]
pub struct Bvh {
    nodes: Vec<Node>,
    indices: Vec<usize>,
}

fn check(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Relaxed) {
        Err("Surface analysis cancelled.".into())
    } else {
        Ok(())
    }
}

fn widest(v: P) -> usize {
    let i = if v[1] > v[0] { 1 } else { 0 };
    if v[2] > v[i] {
        2
    } else {
        i
    }
}

fn union([a, b]: Bounds, [c, d]: Bounds) -> Bounds {
    [
        [0, 1, 2].map(|i| a[i].min(c[i])),
        [0, 1, 2].map(|i| b[i].max(d[i])),
    ]
}

fn bounds_of([a, b, c]: Triangle) -> Bounds {
    union(union([a, a], [b, b]), [c, c])
}

fn gap2([a, b]: Bounds, [c, d]: Bounds) -> f64 {
    let gap = [0, 1, 2].map(|i| (a[i] - d[i]).max(c[i] - b[i]).max(0.));
    dot(gap, gap)
}

fn size2([a, b]: Bounds) -> f64 {
    let d = sub(b, a);
    dot(d, d)
}

impl Bvh {
    pub fn build(triangles: &[Triangle], stop: &AtomicBool) -> Result<Self, String> {
        check(stop)?;
        let n = triangles.len();
        if n == 0 {
            return Err("Cannot index an empty surface.".into());
        }
        let mut centers = Vec::with_capacity(n);
        for (i, &[a, b, c]) in triangles.iter().enumerate() {
            if i % 4096 == 0 {
                check(stop)?;
            }
            if ![a, b, c].iter().flatten().all(|v| v.is_finite()) {
                return Err("Non-finite surface coordinate.".into());
            }
            // A common scale on all centroids doesn't affect partitioning.
            centers.push([0, 1, 2].map(|k| a[k] * 0.25 + b[k] * 0.25 + c[k] * 0.25));
        }
        let leaves = n.div_ceil(LEAF).next_power_of_two();
        let mut tree = Self {
            nodes: Vec::with_capacity(2 * leaves - 1),
            indices: (0..n).collect(),
        };
        tree.nodes.push(Node::default());
        tree.split(0, 0, n, &centers, triangles, stop)?;
        check(stop)?;
        Ok(tree)
    }

    fn split(
        &mut self,
        node: usize,
        start: usize,
        count: usize,
        centers: &[P],
        triangles: &[Triangle],
        stop: &AtomicBool,
    ) -> Result<(), String> {
        check(stop)?;
        let ids = &mut self.indices[start..start + count];
        if count <= LEAF {
            let mut bounds = bounds_of(triangles[ids[0]]);
            for &i in &ids[1..] {
                bounds = union(bounds, bounds_of(triangles[i]));
            }
            self.nodes[node] = Node {
                bounds,
                first: start,
                count,
            };
            return Ok(());
        }
        let mut span = [centers[ids[0]]; 2];
        for (pos, &i) in ids[1..].iter().enumerate() {
            if pos % 8192 == 0 {
                check(stop)?;
            }
            span = union(span, [centers[i]; 2]);
        }
        let axis = widest(sub(span[1], span[0]));
        let mid = count / 2;
        // Median selection keeps depth logarithmic, even for coincident centers.
        ids.select_nth_unstable_by(mid, |&i, &j| {
            centers[i][axis]
                .total_cmp(&centers[j][axis])
                .then(i.cmp(&j))
        });
        let first = self.nodes.len();
        self.nodes.push(Node::default());
        self.nodes.push(Node::default());
        self.split(first, start, mid, centers, triangles, stop)?;
        self.split(
            first + 1,
            start + mid,
            count - mid,
            centers,
            triangles,
            stop,
        )?;
        let bounds = union(self.nodes[first].bounds, self.nodes[first + 1].bounds);
        self.nodes[node] = Node {
            bounds,
            first,
            count: 0,
        };
        Ok(())
    }

    pub fn bounds(&self) -> [P; 2] {
        self.nodes[0].bounds
    }

    fn leaf(&self, node: &Node) -> &[usize] {
        &self.indices[node.first..node.first + node.count]
    }

    // Both single-tree queries visit the nearer child first. A median split
    // leaves at most one deferred sibling per bit of the triangle count.
    fn search<T>(
        &self,
        stop: &AtomicBool,
        lower: impl Fn(Bounds) -> f64,
        test: impl Fn(usize) -> Option<(T, f64)>,
    ) -> Option<(usize, T, f64)> {
        let mut stack = [(0, 0.); usize::BITS as usize];
        stack[0] = (0, lower(self.bounds()));
        let mut len = 1;
        let mut best: Option<(usize, T, f64)> = None;
        let mut limit = f64::INFINITY;
        while len != 0 {
            if stop.load(Ordering::Relaxed) {
                return None; // never return a partial nearest hit
            }
            len -= 1;
            let (id, bound) = stack[len];
            if !bound.is_finite() || bound > limit {
                continue;
            }
            let node = &self.nodes[id];
            if node.count == 0 {
                let mut children =
                    [node.first, node.first + 1].map(|i| (i, lower(self.nodes[i].bounds)));
                if children[0].1 < children[1].1 {
                    children.swap(0, 1);
                }
                for &child in &children {
                    if child.1 <= limit && child.1.is_finite() {
                        stack[len] = child;
                        len += 1;
                    }
                }
            } else {
                for &i in self.leaf(node) {
                    if let Some((value, d)) = test(i) {
                        if d < limit
                            || (d == limit && best.as_ref().is_some_and(|&(j, _, _)| i < j))
                        {
                            best = Some((i, value, d));
                            limit = d;
                        }
                    }
                }
            }
        }
        best
    }

    pub fn nearest(&self, triangles: &[Triangle], p: P) -> Option<(usize, P, f64)> {
        self.nearest_until(triangles, p, &AtomicBool::new(false))
    }

    pub(super) fn nearest_until(
        &self,
        triangles: &[Triangle],
        p: P,
        stop: &AtomicBool,
    ) -> Option<(usize, P, f64)> {
        if triangles.len() != self.indices.len() || !p.iter().all(|v| v.is_finite()) {
            return None;
        }
        self.search(
            stop,
            |bounds| gap2(bounds, [p; 2]),
            |i| {
                let face = Face::new(triangles[i]);
                let q = face.closest(p, face.offset(p));
                let d = sub(p, q);
                Some((q, dot(d, d)))
            },
        )
        .map(|(i, q, d2)| (i, q, d2.sqrt()))
    }

    /// Two-sided. The direction must be unit length; hits must be strictly
    /// beyond both the origin and the requested minimum distance.
    pub fn ray(
        &self,
        triangles: &[Triangle],
        origin: P,
        unit_dir: P,
        min_distance: f64,
        ignore: Option<usize>,
    ) -> Option<(usize, f64)> {
        self.ray_until(
            triangles,
            origin,
            unit_dir,
            min_distance,
            ignore,
            &AtomicBool::new(false),
        )
    }

    pub(super) fn ray_until(
        &self,
        triangles: &[Triangle],
        origin: P,
        unit_dir: P,
        min_distance: f64,
        ignore: Option<usize>,
        stop: &AtomicBool,
    ) -> Option<(usize, f64)> {
        if triangles.len() != self.indices.len()
            || !min_distance.is_finite()
            || !origin.iter().chain(unit_dir.iter()).all(|v| v.is_finite())
        {
            return None;
        }
        let ray = Ray::new(origin, unit_dir, min_distance.max(0.))?;
        self.search(
            stop,
            |bounds| ray.entry(bounds),
            |i| {
                if Some(i) == ignore {
                    return None;
                }
                ray.hit(triangles[i]).map(|t| ((), t))
            },
        )
        .map(|(i, (), t)| (i, t))
    }

    /// Health only. Share one work budget across bodies, charging both node
    /// pairs and leaf triangle pairs (even those rejected by bounds). False
    /// means the budget stopped the search; keep any witnesses already found.
    pub(super) fn self_crossings(
        &self,
        triangles: &[Triangle],
        remaining: &mut usize,
        stop: &AtomicBool,
        mut record: impl FnMut([P; 2]),
    ) -> Result<bool, String> {
        check(stop)?;
        if triangles.len() != self.indices.len() {
            return Err("Triangle count does not match the surface index.".into());
        }
        let mut stack = vec![(0usize, 0usize)];
        while let Some((i, j)) = stack.pop() {
            check(stop)?;
            if *remaining == 0 {
                return Ok(false);
            }
            *remaining -= 1;
            let (a, b) = (&self.nodes[i], &self.nodes[j]);
            if i == j && a.count == 0 {
                // The diagonal splits into two diagonals and ONE cross term.
                let (l, r) = (a.first, a.first + 1);
                stack.extend([(r, r), (l, r), (l, l)]);
            } else if gap2(a.bounds, b.bounds) > 0. {
                continue;
            } else if a.count == 0 && (b.count != 0 || size2(a.bounds) >= size2(b.bounds)) {
                stack.extend([(a.first, j), (a.first + 1, j)]);
            } else if b.count == 0 {
                stack.extend([(i, b.first), (i, b.first + 1)]);
            } else {
                for &s in self.leaf(a) {
                    let bounds = bounds_of(triangles[s]);
                    for &t in self.leaf(b) {
                        if i == j && s >= t {
                            continue;
                        }
                        if *remaining == 0 {
                            return Ok(false);
                        }
                        *remaining -= 1;
                        let other = bounds_of(triangles[t]);
                        if gap2(bounds, other) == 0. {
                            if let Some(line) =
                                transverse(triangles[s], triangles[t], union(bounds, other))
                            {
                                record(line);
                            }
                        }
                    }
                }
            }
        }
        Ok(true)
    }

    /// Best-first within each pair of siblings, with memory bounded by the sum
    /// of the two tree depths. Witnesses follow the order of the two inputs.
    pub fn closest_pair(
        &self,
        triangles: &[Triangle],
        other: &Bvh,
        other_triangles: &[Triangle],
        stop: &AtomicBool,
    ) -> Result<Option<(P, P, f64)>, String> {
        check(stop)?;
        if triangles.len() != self.indices.len() || other_triangles.len() != other.indices.len() {
            return Err("Triangle count does not match the surface index.".into());
        }
        let mut best = Pair {
            a: [0.; 3],
            b: [0.; 3],
            d2: f64::INFINITY,
        };
        let mut tests = 0;
        let mut stack = vec![(0usize, 0usize, 0.)];
        while let Some((i, j, lower)) = stack.pop() {
            check(stop)?;
            if lower >= best.d2 {
                continue;
            }
            let a = &self.nodes[i];
            let b = &other.nodes[j];
            if a.count != 0 && b.count != 0 {
                for &s in self.leaf(a) {
                    let bounds = bounds_of(triangles[s]);
                    for &t in other.leaf(b) {
                        tests += 1;
                        if tests > MAX_PAIR_TESTS {
                            return Err(
                                "Too many overlapping triangle bounds for a distance query.".into(),
                            );
                        }
                        if gap2(bounds, bounds_of(other_triangles[t])) < best.d2 {
                            best.consider(triangles[s], other_triangles[t]);
                            if best.d2 == 0. {
                                return Ok(Some((best.a, best.b, 0.)));
                            }
                        }
                    }
                }
                continue;
            }
            let split_a = b.count != 0 || (a.count == 0 && size2(a.bounds) >= size2(b.bounds));
            let mut next = [0, 1].map(|k| {
                let (x, y) = if split_a {
                    (a.first + k, j)
                } else {
                    (i, b.first + k)
                };
                (x, y, gap2(self.nodes[x].bounds, other.nodes[y].bounds))
            });
            if next[0].2 < next[1].2 {
                next.swap(0, 1);
            }
            for &child in &next {
                if child.2 < best.d2 {
                    stack.push(child);
                }
            }
        }
        Ok(best
            .d2
            .is_finite()
            .then(|| (best.a, best.b, best.d2.sqrt())))
    }
}

struct Ray {
    origin: P,
    dir: P,
    min: f64,
    axes: [usize; 3],
    shear: [f64; 2],
}

impl Ray {
    fn new(origin: P, dir: P, min: f64) -> Option<Self> {
        let z = widest(dir.map(f64::abs));
        if dir[z] == 0. {
            return None;
        }
        let (x, y) = ((z + 1) % 3, (z + 2) % 3);
        Some(Self {
            origin,
            dir,
            min,
            axes: [x, y, z],
            shear: [dir[x] / dir[z], dir[y] / dir[z]],
        })
    }

    fn entry(&self, [lo, hi]: Bounds) -> f64 {
        let mut enter = self.min;
        let mut exit = f64::INFINITY;
        for k in 0..3 {
            let (p, d) = (self.origin[k], self.dir[k]);
            if d == 0. {
                if p < lo[k] || p > hi[k] {
                    return f64::INFINITY;
                }
            } else {
                let a = (lo[k] - p) / d;
                let b = (hi[k] - p) / d;
                enter = enter.max(a.min(b));
                exit = exit.min(a.max(b));
            }
        }
        // Round the positive lower bound outwards at grazing edges/corners.
        enter *= 1. - 8. * f64::EPSILON;
        if enter <= exit {
            enter
        } else {
            f64::INFINITY
        }
    }

    fn hit(&self, tri: Triangle) -> Option<f64> {
        // Shear into ray space. Each shared edge uses the same two projected
        // endpoints in either triangle, so a ray through a seam can't fall out
        // of both triangles due to independently rounded barycentrics.
        let [x, y, z] = self.axes;
        let [a, b, c] = tri.map(|p| {
            let r = sub(p, self.origin);
            [
                r[x] - self.shear[0] * r[z],
                r[y] - self.shear[1] * r[z],
                r[z],
            ]
        });
        let edge = |p: P, q: P| p[0] * q[1] - p[1] * q[0];
        let (u, v, w) = (edge(b, c), edge(c, a), edge(a, b));
        if u.min(v).min(w) < 0. && u.max(v).max(w) > 0. {
            return None;
        }
        let det = u + v + w;
        if det == 0. {
            return None;
        }
        let n = cross(sub(tri[1], tri[0]), sub(tri[2], tri[0]));
        if signed_dot(n, self.dir) == 0. {
            return None;
        }
        let t = (u * a[2] + v * b[2] + w * c[2]) / (det * self.dir[z]);
        (t > self.min && t.is_finite()).then_some(t)
    }
}

// Relative cancellation check, not an absolute weld tolerance. In particular,
// an arbitrarily small nonzero gap normal to an axis-aligned plane survives.
fn signed_dot(n: P, d: P) -> f64 {
    let h = dot(n, d);
    let scale = dot(n.map(f64::abs), d.map(f64::abs));
    if h.abs() <= 8. * f64::EPSILON * scale {
        0.
    } else {
        h
    }
}

fn scaled(n: P) -> P {
    let m = n[widest(n.map(f64::abs))].abs();
    if m == 0. {
        [0.; 3]
    } else {
        n.map(|v| v / m)
    }
}

fn along(a: P, b: P, t: f64) -> P {
    if t <= 0. {
        a
    } else if t >= 1. {
        b
    } else if t < 0.5 {
        add(a, mul(sub(b, a), t))
    } else {
        add(b, mul(sub(a, b), 1. - t))
    }
}

fn segment(a: P, b: P, p: P) -> P {
    let edge = sub(b, a);
    let denom = dot(edge, edge);
    if denom == 0. {
        return a;
    }
    let ap = sub(p, a);
    let t = dot(ap, edge) / denom;
    if (0.0..=1.0).contains(&t) && cross(ap, edge) == [0.; 3] {
        return p;
    }
    along(a, b, t)
}

const EDGES: [(usize, usize); 3] = [(0, 1), (1, 2), (2, 0)];

struct Face {
    tri: Triangle,
    n: P,
}

impl Face {
    fn plane(tri: Triangle) -> Self {
        let [a, b, c] = tri;
        Self {
            tri,
            n: cross(sub(b, a), sub(c, a)),
        }
    }

    fn new(tri: Triangle) -> Self {
        // Rescale before squaring; do not discard small or thin triangles
        // based on an absolute area threshold in unknown model units.
        let mut face = Self::plane(tri);
        face.n = scaled(face.n);
        face
    }

    fn offset(&self, p: P) -> f64 {
        signed_dot(self.n, sub(p, self.tri[0]))
    }

    fn inside(&self, q: P) -> bool {
        EDGES.iter().all(|&(i, j)| {
            let a = self.tri[i];
            dot(cross(sub(self.tri[j], a), sub(q, a)), self.n) >= 0.
        })
    }

    fn closest(&self, p: P, h: f64) -> P {
        let n2 = dot(self.n, self.n);
        if n2 > 0. {
            // Project locally to preserve the plane's position even for a
            // query far along its normal. Preserve exact coplanar witnesses.
            let a = self.tri[0];
            let q = if h == 0. {
                p
            } else {
                add(a, sub(sub(p, a), mul(self.n, h / n2)))
            };
            if self.inside(q) {
                return q;
            }
        }
        // Outside the face or degenerate: the boundary includes every segment
        // and vertex, including when all three vertices coincide.
        let mut best = self.tri[0];
        let mut limit = f64::INFINITY;
        for &(i, j) in &EDGES {
            let q = segment(self.tri[i], self.tri[j], p);
            let d = sub(p, q);
            let d2 = dot(d, d);
            if d2 < limit {
                best = q;
                limit = d2;
            }
        }
        best
    }
}

/// Strict edge / plane crossing. Measure from the closer endpoint so a small
/// fraction doesn't get lost by rounding the opposite one to 1.
fn edge_cut(source: &Triangle, h: &[f64; 3], i: usize, j: usize) -> Option<P> {
    if h[i].min(h[j]) < 0. && h[i].max(h[j]) > 0. {
        let (s, t) = if h[i].abs() < h[j].abs() {
            (i, j)
        } else {
            (j, i)
        };
        Some(along(source[s], source[t], h[s] / (h[s] - h[t])))
    } else {
        None
    }
}

/// Intersect each triangle with the other's plane. Only a strict straddle of
/// BOTH planes and positive overlap of the two open intervals on their common
/// line is a transverse crossing. Point contacts and edges on a plane fail.
fn transverse(a: Triangle, b: Triangle, [lo, hi]: Bounds) -> Option<[P; 2]> {
    if a.iter().any(|p| b.contains(p)) {
        return None; // nonadjacent faces only, using Health's exact weld rule
    }
    // Local unit box: use unscaled normals so small signed volumes reject
    // ill-conditioned cuts instead of amplifying noise on sliver triangles.
    const EPS: f64 = 1e-12;
    let span = sub(hi, lo);
    let scale = span[widest(span)];
    if scale <= 0. || !scale.is_finite() {
        return None;
    }
    let local = |t: Triangle| Face::plane(t.map(|p| sub(p, lo).map(|x| x / scale)));
    let (a, b) = (local(a), local(b));
    let dir = cross(a.n, b.n).map(f64::abs);
    let axis = widest(dir);
    if dir[axis] <= EPS {
        return None;
    }
    let cut = |source: &Face, target: &Face| {
        let h = source.tri.map(|p| target.offset(p));
        let low = h[0].min(h[1]).min(h[2]);
        let high = h[0].max(h[1]).max(h[2]);
        let depth = high.min(-low);
        if depth <= EPS {
            return None;
        }
        let mut hits = EDGES.iter().filter_map(|&(i, j)| {
            if h[i] == 0. {
                Some(source.tri[i]) // one corner on the plane, opposite edge crosses
            } else {
                edge_cut(&source.tri, &h, i, j)
            }
        });
        let (p, q) = (hits.next()?, hits.next()?);
        let interval = if p[axis] <= q[axis] { [p, q] } else { [q, p] };
        // Every cut edge spans at least `depth` in signed volume. Allow for
        // interpolation uncertainty, especially for nearly parallel edges.
        Some((interval, EPS / depth))
    };
    let ([p, q], da) = cut(&a, &b)?;
    let ([r, s], db) = cut(&b, &a)?;
    let start = if p[axis] > r[axis] { p } else { r };
    let end = if q[axis] < s[axis] { q } else { s };
    if end[axis] - start[axis] <= da + db {
        return None;
    }
    Some([start, end].map(|p| add(lo, mul(p, scale))))
}

struct Pair {
    a: P,
    b: P,
    d2: f64,
}

impl Pair {
    fn update(&mut self, a: P, b: P) {
        let d = sub(a, b);
        let d2 = dot(d, d);
        if d2 < self.d2 {
            *self = Self { a, b, d2 };
        }
    }

    fn consider(&mut self, a: Triangle, b: Triangle) {
        // Vertices against finite faces (also covers endpoint/edge and
        // coplanar containment), plus edges piercing the OTHER face interior.
        for &(source, target, reverse) in &[(a, b, false), (b, a, true)] {
            let face = Face::new(target);
            let h = source.map(|p| face.offset(p));
            for &(i, j) in &EDGES {
                let p = source[i];
                if let Some(hit) = edge_cut(&source, &h, i, j) {
                    if face.inside(hit) {
                        self.update(hit, hit);
                        return;
                    }
                }
                let q = face.closest(p, h[i]);
                if reverse {
                    self.update(q, p);
                } else {
                    self.update(p, q);
                }
                if self.d2 == 0. {
                    return;
                }
            }
        }
        // Remaining minima have both witnesses interior to their edges. For
        // parallel lines an endpoint projection already realizes the minimum.
        for &(i, j) in &EDGES {
            let u = sub(a[j], a[i]);
            for &(k, l) in &EDGES {
                let v = sub(b[l], b[k]);
                let normal = cross(u, v);
                let n = scaled(normal);
                let denom = dot(normal, n);
                if denom == 0. {
                    continue;
                }
                let delta = sub(b[k], a[i]);
                let s = dot(cross(delta, v), n) / denom;
                let t = dot(cross(delta, u), n) / denom;
                if (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t) {
                    let p = along(a[i], a[j], s);
                    if signed_dot(n, delta) == 0. {
                        // Coplanar crossing: don't turn interpolation roundoff
                        // between two representations of a hit into clearance.
                        self.update(p, p);
                        return;
                    }
                    self.update(p, along(b[k], b[l], t));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::vec3::length;
    use super::*;

    const BASE: Triangle = [[0., 0., 0.], [4., 0., 0.], [0., 4., 0.]];
    const UP: P = [0., 0., 1.];
    static RUN: AtomicBool = AtomicBool::new(false);

    fn tree(tris: &[Triangle]) -> Bvh {
        Bvh::build(tris, &RUN).unwrap()
    }

    fn pair(a: &[Triangle], b: &[Triangle]) -> (P, P, f64) {
        tree(a).closest_pair(a, &tree(b), b, &RUN).unwrap().unwrap()
    }

    fn close(x: f64, y: f64) {
        assert!((x - y).abs() < 1e-11, "{} != {}", x, y);
    }

    #[test]
    fn bounds_and_projection_preserve_world_precision() {
        let origin = [1e12, -1e12, 1e12];
        let tris = [BASE.map(|p| add(p, origin))];
        let bvh = tree(&tris);
        assert_eq!(bvh.bounds(), [origin, add(origin, [4., 4., 0.])]);
        for &(p, expected) in &[
            ([1., 1., 2.], [1., 1., 0.]),
            ([3., 3., 2.], [2., 2., 0.]),
            ([-3., -4., 0.], [0.; 3]),
        ] {
            let (i, q, d) = bvh.nearest(&tris, add(origin, p)).unwrap();
            assert_eq!((i, q), (0, add(origin, expected)));
            close(d, length(sub(p, expected)));
        }
        let thin = [[[0.; 3], [1., 0., 0.], [1., 1e-14, 0.]]];
        let (_, q, _) = tree(&thin).nearest(&thin, [0.5, 2e-15, 1.]).unwrap();
        assert_eq!(q, [0.5, 2e-15, 0.]);
    }

    #[test]
    fn ray_seams_parallel_slabs_winding_and_strict_minimum() {
        let mut tris = vec![BASE, [[4., 4., 0.], [4., 0., 0.], [0., 4., 0.]]];
        tris.extend((1..12).map(|i| BASE.map(|p| add(p, mul(UP, i as f64)))));
        let bvh = tree(&tris);
        let origin = [2., 2., -1.];
        assert_eq!(bvh.ray(&tris, origin, UP, 0., None), Some((0, 1.)));
        assert_eq!(bvh.ray(&tris, origin, UP, 0., Some(0)), Some((1, 1.)));
        assert_eq!(bvh.ray(&tris, origin, UP, 1., None), Some((2, 2.)));
        assert_eq!(bvh.ray(&tris, [0.; 3], UP, 0., Some(2)), Some((3, 2.)));
        assert_eq!(
            bvh.ray(&tris, [3., 3., 1.], mul(UP, -1.), 0., None),
            Some((1, 1.))
        );
        assert_eq!(bvh.ray(&tris, [-1., 0., 0.], UP, 0., None), None);
        assert_eq!(bvh.ray(&tris, origin, [0.; 3], 0., None), None);
        assert_eq!(bvh.ray(&tris, [1., 1., 0.], [1., 0., 0.], 0., None), None);
        let (_, t) = bvh
            .ray(&tris, [-2., 1., -3.], [0.8, 0., 0.6], 0., None)
            .unwrap();
        close(t, 5.);
    }

    #[test]
    fn proper_piercing_coplanar_crossing_containment_and_tiny_gap() {
        // Neither endpoint nor any edge of BASE touches the piercing edge.
        let piercing = [[1., 1., -2.], [1., 1., 2.], [2., 1., 2.]];
        let crossing = [[-1., 1., 0.], [5., 1., 0.], [5., 2., 0.]];
        let contained = [[1., 1., 0.], [2., 1., 0.], [1., 2., 0.]];
        for &tri in &[piercing, crossing, contained] {
            for &(a, b) in &[(BASE, tri), (tri, BASE)] {
                let (p, q, d) = pair(&[a], &[b]);
                assert_eq!((q, d), (p, 0.));
                close(tree(&[a]).nearest(&[a], p).unwrap().2, 0.);
                close(tree(&[b]).nearest(&[b], p).unwrap().2, 0.);
            }
        }
        let tilt = |[x, y, _]: P| [x, y, 3. * x - 2. * y];
        let tilted = [BASE.map(tilt)];
        assert_eq!(pair(&tilted, &[crossing.map(tilt)]).2, 0.);
        let foot = tilt([1., 1., 0.]);
        let p = add(foot, [-3., 2., 1.]);
        let (_, q, d) = tree(&tilted).nearest(&tilted, p).unwrap();
        close(length(sub(q, foot)), 0.);
        close(d, 14_f64.sqrt());
        let gap = 1e-14;
        let raised = crossing.map(|p| add(p, mul(UP, gap)));
        assert_eq!(pair(&[BASE], &[raised]).2, gap);
    }

    #[test]
    fn crossing_clips_both_sections_in_either_order_at_different_scales() {
        // At z=0, y=1 the first triangle spans x=0..3, the other x=1..5.
        let other = [[1., 1., 0.], [5., 1., -2.], [5., 1., 2.]];
        for (origin, scale) in [([1e12, -1e12, 1e12], 1.), ([0.; 3], 1e-15)] {
            let map = |p| add(origin, mul(p, scale));
            let mut tris = [BASE.map(map), other.map(map)];
            for _ in 0..2 {
                let mut hits = Vec::new();
                let mut budget = 2;
                assert!(tree(&tris)
                    .self_crossings(&tris, &mut budget, &RUN, |line| hits.push(line))
                    .unwrap());
                assert_eq!(hits.len(), 1);
                let [a, b] = hits[0];
                close(length(sub(a, map([1., 1., 0.]))) / scale, 0.);
                close(length(sub(b, map([3., 1., 0.]))) / scale, 0.);
                tris.swap(0, 1);
                tris[0].swap(0, 2);
            }
        }
    }

    #[test]
    fn self_crossings_exclude_contacts_coplanar_overlaps_and_shared_corners() {
        for other in [
            [[3., 1., -1.], [3., 1., 1.], [5., 1., 1.]], // edge-edge point
            [[3.25, 1., -1.], [3.25, 1., 1.], [5., 1., 1.]], // disjoint cuts
            [[1., 1., 0.], [2., 1., 0.], [2., 1., 1.]],  // edge against face
            [[1., 1., 0.], [2., 1., 0.], [1., 2., 0.]],  // coplanar overlap
            [[1., 1., -1.], [1., 1., 0.], [1., 1., 1.]], // degenerate
            [[-0., 0., 0.], [1., 1., -1.], [1., 1., 1.]], // shared vertex
        ] {
            let bounds = union(bounds_of(BASE), bounds_of(other));
            assert_eq!(transverse(BASE, other, bounds), None);
            assert_eq!(transverse(other, BASE, bounds), None);
        }
    }

    #[test]
    fn closest_witnesses_inside_both_skew_edges() {
        let a = [[-2., 0., 0.], [2., 0., 0.], [0., 1., -1.]];
        let b = [[0., -2., 1.], [0., 2., 1.], [1., 0., 2.]];
        assert_eq!(pair(&[a], &[b]), ([0.; 3], UP, 1.));
        assert_eq!(pair(&[b], &[a]), (UP, [0.; 3], 1.));
    }

    #[test]
    fn points_and_segments_are_surfaces_but_not_ray_faces() {
        let line = [[-2., 0., 0.], [1., 0., 0.], [2., 0., 0.]];
        let point = [[0., 3., 4.]; 3];
        assert_eq!(pair(&[line], &[point]), ([0.; 3], point[0], 5.));
        assert_eq!(pair(&[line], &[line]).2, 0.);
        let through = [[1., 1., -1.], [1., 1., 3.], [1., 1., 3.]];
        assert_eq!(pair(&[through], &[BASE]).2, 0.);
        let tris = [line, point];
        assert_eq!(tree(&tris).ray(&tris, [0., 0., -1.], UP, 0., None), None);
        let repeated = [BASE; 97];
        assert_eq!(tree(&repeated).nearest(&repeated, UP).unwrap().0, 0);
    }

    #[test]
    fn queries_match_exhaustive_scans() {
        let mut state = 42u32;
        let mut rand = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(state) / f64::from(u32::MAX)
        };
        let mut cloud = |n, z| -> Vec<Triangle> {
            (0..n)
                .map(|_| {
                    let p = [8. * rand(), 8. * rand(), z + rand()];
                    [0; 3].map(|_| add(p, [rand(), rand(), rand()]))
                })
                .collect()
        };
        let a = cloud(79, 0.);
        let b = cloud(31, 2.1);
        let bvh = tree(&a);
        assert_eq!(bvh.indices, tree(&a).indices);
        let mut brute = Pair {
            a: [0.; 3],
            b: [0.; 3],
            d2: f64::INFINITY,
        };
        for (idx, &tri) in b.iter().enumerate() {
            let p = tri[0];
            let mut near = f64::INFINITY;
            let mut first = None;
            // Aim at a face interior to exercise positive rays through the tree.
            let target = a[idx];
            let center = mul(add(target[0], add(target[1], target[2])), 1. / 3.);
            let dir = sub(center, p);
            let dir = mul(dir, 1. / length(dir));
            let ray = Ray::new(p, dir, 0.).unwrap();
            for (i, &t) in a.iter().enumerate() {
                brute.consider(t, tri);
                let f = Face::new(t);
                near = near.min(length(sub(p, f.closest(p, f.offset(p)))));
                if let Some(hit) = ray.hit(t) {
                    if first.is_none_or(|(_, d)| hit < d) {
                        first = Some((i, hit));
                    }
                }
            }
            close(bvh.nearest(&a, p).unwrap().2, near);
            assert!(first.is_some());
            assert_eq!(bvh.ray(&a, p, dir, 0., None), first);
        }
        let (p, q, d) = pair(&a, &b);
        close(d, brute.d2.sqrt());
        close(d, length(sub(p, q)));
        close(pair(&b, &a).2, d);
    }

    #[test]
    fn cancellation_and_invalid_input() {
        let stop = AtomicBool::new(true);
        assert!(Bvh::build(&[BASE], &stop).is_err());
        assert!(Bvh::build(&[], &RUN).is_err());
        assert!(Bvh::build(&[[[f64::NAN; 3]; 3]], &RUN).is_err());
        let bvh = tree(&[BASE]);
        let mut budget = 1;
        assert!(bvh
            .self_crossings(&[BASE], &mut budget, &stop, |_| {})
            .is_err());
        assert!(bvh.self_crossings(&[], &mut budget, &RUN, |_| {}).is_err());
        assert!(bvh.closest_pair(&[BASE], &bvh, &[BASE], &stop).is_err());
        assert!(bvh.closest_pair(&[], &bvh, &[BASE], &RUN).is_err());
        assert!(bvh.nearest(&[], UP).is_none());
        assert!(bvh.nearest_until(&[BASE], UP, &stop).is_none());
        assert!(bvh
            .ray_until(&[BASE], [1., 1., -1.], UP, 0., None, &stop)
            .is_none());
    }
}
