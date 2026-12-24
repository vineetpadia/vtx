//! Exact mesh topology shared by Health and Properties. No tolerance welding,
//! repairs, containment or CAD-solid inference. Health alone can add a bounded
//! search for a subset of self-intersections; this cannot certify a solid.
//! Bodies never weld together. Isolation is a conservative *bounds* test, not
//! a contact test: overlapping boxes can hide gaps, including nested parts.
use super::{
    geometry::{Body, Triangle, MAX_PLACEMENTS, MAX_TRIANGLES},
    spatial::Bvh,
    vec3::{add, cross, dot, length, mul, sub, P},
};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
};

#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub bodies: usize,
    pub triangles: usize,
    /// Edge-connected sets of nondegenerate faces, including open patches.
    pub shells: usize,
    pub open_edges: usize,
    /// Two incident faces traversing an edge in the same direction.
    pub inconsistent_edges: usize,
    /// Copies beyond the first, ignoring winding and cyclic permutation.
    pub duplicate_faces: usize,
    pub degenerate_faces: usize,
    /// More than two incident faces.
    pub nonmanifold_edges: usize,
    /// Welded vertices with multiple disjoint fans (pinches).
    pub nonmanifold_vertices: usize,
    /// Extra shells beyond the first within each body.
    pub disconnected_shells: usize,
    /// In a multi-body selection, boxes disjoint from every other body's box.
    pub isolated_bodies: usize,
    /// Topologically closed bodies failing the Properties volume checks.
    pub unreliable_volumes: usize,
    /// Nonadjacent triangle pairs within a body, not distinct curves or solids.
    pub crossings: usize,
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub name: &'static str,
    pub count: usize,
    /// Up to 32 assembled-world segments per category. [p, p] marks a point;
    /// an isolated body is marked by its axis-aligned bounds diagonal.
    pub lines: Vec<[P; 2]>,
}

impl Issue {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            count: 0,
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: [P; 2]) {
        self.count += 1;
        if self.lines.len() < 32 {
            self.lines.push(line);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Report {
    pub counts: Counts,
    /// Nonempty categories only. Counts can overlap (e.g. a duplicate face
    /// can also produce three non-manifold edges).
    pub issues: Vec<Issue>,
    /// In input body order. One closed orientable manifold shell with plausible
    /// volume; a necessary check for thickness, not proof of a solid.
    pub closed: Vec<bool>,
    /// False if the 4M box-pair budget ran out. Only proven isolates are counted.
    pub isolation_complete: bool,
    /// None until check_crossings. True only means the bounded search finished;
    /// coplanar overlaps, contact and numerically marginal cases are excluded.
    pub crossings_complete: Option<bool>,
}

struct Findings {
    shells: usize,
    open: Issue,
    winding: Issue,
    duplicate: Issue,
    degenerate: Issue,
    edges: Issue,
    vertices: Issue,
    disconnected: Issue,
    isolated: Issue,
    volume: Issue,
}

impl Findings {
    fn new() -> Self {
        Self {
            shells: 0,
            open: Issue::new("Open boundary edges"),
            winding: Issue::new("Inconsistent orientation edges"),
            duplicate: Issue::new("Duplicate triangles"),
            degenerate: Issue::new("Degenerate triangles"),
            edges: Issue::new("Non-manifold edges"),
            vertices: Issue::new("Non-manifold vertices"),
            disconnected: Issue::new("Disconnected shells beyond first per body"),
            isolated: Issue::new("Isolated bodies (disjoint bounds)"),
            volume: Issue::new("Bodies with unreliable enclosed volume"),
        }
    }

    fn merge(&mut self, other: &Self) {
        self.shells += other.shells;
        for (to, from) in [
            (&mut self.open, &other.open),
            (&mut self.winding, &other.winding),
            (&mut self.duplicate, &other.duplicate),
            (&mut self.degenerate, &other.degenerate),
            (&mut self.edges, &other.edges),
            (&mut self.vertices, &other.vertices),
            (&mut self.disconnected, &other.disconnected),
            (&mut self.volume, &other.volume),
        ] {
            to.count += from.count;
            to.lines
                .extend(from.lines.iter().take(32 - to.lines.len()).copied());
        }
    }

    fn report(self, triangles: usize, closed: Vec<bool>, isolation_complete: bool) -> Report {
        let counts = Counts {
            bodies: closed.len(),
            triangles,
            shells: self.shells,
            open_edges: self.open.count,
            inconsistent_edges: self.winding.count,
            duplicate_faces: self.duplicate.count,
            degenerate_faces: self.degenerate.count,
            nonmanifold_edges: self.edges.count,
            nonmanifold_vertices: self.vertices.count,
            disconnected_shells: self.disconnected.count,
            isolated_bodies: self.isolated.count,
            unreliable_volumes: self.volume.count,
            crossings: 0,
        };
        let mut issues = vec![
            self.open,
            self.winding,
            self.duplicate,
            self.degenerate,
            self.edges,
            self.vertices,
            self.disconnected,
            self.isolated,
            self.volume,
        ];
        issues.retain(|i| i.count != 0);
        Report {
            counts,
            issues,
            closed,
            isolation_complete,
            crossings_complete: None,
        }
    }
}

fn cancelled(stop: &AtomicBool) -> Result<(), &'static str> {
    if stop.load(Ordering::Relaxed) {
        Err("Cancelled")
    } else {
        Ok(())
    }
}

// Belongs to one immutable Study. Local picks must not validate a whole
// assembly. Retain a few per-body findings until an aggregate supersedes them.
#[derive(Default)]
pub(super) struct Cache {
    all: OnceLock<Report>,
    picked: Mutex<BTreeMap<usize, (Findings, bool)>>,
}

impl Cache {
    pub(super) fn closed(
        &self,
        bodies: &[Body],
        index: usize,
        stop: &AtomicBool,
    ) -> Result<bool, String> {
        cancelled(stop)?;
        if bodies.len() == 1 || self.all.get().is_some() {
            return Ok(self.report(bodies, stop)?.closed[index]);
        }
        let mut picked = self.picked.lock().map_err(|_| "Topology worker stopped.")?;
        if let Some((_, closed)) = picked.get(&index) {
            return Ok(*closed);
        }
        let faces = &bodies[index].triangles;
        if faces.is_empty() || faces.len() > MAX_TRIANGLES {
            return Err("Empty body or triangle limit exceeded.".into());
        }
        let mut findings = Findings::new();
        let closed = analyze(faces, stop, &mut findings)?.is_ok() && findings.shells == 1;
        cancelled(stop)?;
        if picked.len() == 16 {
            picked.pop_first();
        }
        picked.insert(index, (findings, closed));
        Ok(closed)
    }

    pub(super) fn report(&self, bodies: &[Body], stop: &AtomicBool) -> Result<&Report, String> {
        cancelled(stop)?;
        if let Some(report) = self.all.get() {
            return Ok(report);
        }
        let mut picked = self.picked.lock().map_err(|_| "Topology worker stopped.")?;
        let report = if picked.is_empty() {
            inspect(bodies, stop)?
        } else {
            inspect_with(bodies, stop, &picked)?
        };
        picked.clear();
        Ok(self.all.get_or_init(|| report))
    }
}

/// Inspect all triangles; zero-area faces are counted but excluded from edge,
/// fan and shell connectivity. Duplicate faces are *not* removed from the mesh.
pub fn inspect(bodies: &[Body], stop: &AtomicBool) -> Result<Report, String> {
    inspect_with(bodies, stop, &BTreeMap::new())
}

fn inspect_with(
    bodies: &[Body],
    stop: &AtomicBool,
    picked: &BTreeMap<usize, (Findings, bool)>,
) -> Result<Report, String> {
    cancelled(stop)?;
    if bodies.is_empty() || bodies.len() > MAX_PLACEMENTS {
        return Err("No bodies or too many mesh placements to inspect.".into());
    }
    let mut findings = Findings::new();
    let mut closed = Vec::with_capacity(bodies.len());
    let mut boxes = Vec::with_capacity(bodies.len());
    let mut triangles = 0;
    for (index, body) in bodies.iter().enumerate() {
        cancelled(stop)?;
        let faces = &body.triangles;
        if faces.is_empty() || faces.len() > MAX_TRIANGLES - triangles {
            return Err("Empty body or triangle limit exceeded.".into());
        }
        triangles += faces.len();
        let (mut lo, mut hi) = (faces[0][0], faces[0][0]);
        for (corner, &p) in faces.iter().flatten().enumerate() {
            if corner % 8192 == 0 {
                cancelled(stop)?;
            }
            for i in 0..3 {
                if !p[i].is_finite() {
                    return Err("Non-finite mesh coordinates".into());
                }
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        boxes.push([lo, hi]);
        if let Some((prior, valid)) = picked.get(&index) {
            findings.merge(prior);
            closed.push(*valid);
            continue;
        }
        let before = findings.shells;
        let valid = analyze(faces, stop, &mut findings)?;
        closed.push(valid.is_ok() && findings.shells == before + 1);
    }
    let complete = isolation(&boxes, &mut findings.isolated, stop)?;
    cancelled(stop)?;
    Ok(findings.report(triangles, closed, complete))
}

pub(super) const CROSSINGS: &str = "Self-crossing triangle pairs (transverse subset)";

/// Optional Health pass on the same bodies (and in the same order) as inspect.
/// Keep `closed` a topology/volume check, independent of this partial search.
pub fn check_crossings(
    report: &mut Report,
    bodies: &[Body],
    trees: &[Bvh],
    stop: &AtomicBool,
) -> Result<(), String> {
    crossing_pass(report, bodies, trees, stop, 4_000_000)
}

fn crossing_pass(
    report: &mut Report,
    bodies: &[Body],
    trees: &[Bvh],
    stop: &AtomicBool,
    mut remaining: usize,
) -> Result<(), String> {
    cancelled(stop)?;
    if trees.len() != bodies.len()
        || report.counts.bodies != bodies.len()
        || report.counts.triangles != bodies.iter().map(|b| b.triangles.len()).sum::<usize>()
    {
        return Err("Mesh health report and surface indices must match the bodies.".into());
    }
    let mut issue = Issue::new(CROSSINGS);
    let mut complete = true;
    for (body, tree) in bodies.iter().zip(trees) {
        if !tree.self_crossings(&body.triangles, &mut remaining, stop, |line| {
            issue.record(line)
        })? {
            complete = false;
            break;
        }
    }
    cancelled(stop)?;
    report.crossings_complete = Some(complete);
    report.counts.crossings = issue.count;
    report.issues.retain(|i| i.name != CROSSINGS);
    if issue.count > 0 {
        report.issues.push(issue);
    }
    Ok(())
}

/// Sweep on the longest axis. After finishing an interval all earlier intervals
/// have already tested it, so even a truncated sweep never claims a false gap.
fn isolation(boxes: &[[P; 2]], issue: &mut Issue, stop: &AtomicBool) -> Result<bool, &'static str> {
    if boxes.len() < 2 {
        return Ok(true);
    }
    let mut extent = [0.; 3];
    for i in 0..3 {
        let lo = boxes.iter().map(|b| b[0][i]).fold(f64::INFINITY, f64::min);
        let hi = boxes
            .iter()
            .map(|b| b[1][i])
            .fold(f64::NEG_INFINITY, f64::max);
        extent[i] = hi - lo;
    }
    let mut axis = 0;
    for i in 1..3 {
        if extent[i] > extent[axis] {
            axis = i;
        }
    }
    let mut order: Vec<_> = (0..boxes.len()).collect();
    order.sort_unstable_by(|&a, &b| boxes[a][0][axis].total_cmp(&boxes[b][0][axis]));
    let mut overlaps = vec![false; boxes.len()];
    let mut remaining = 4_000_000;
    let mut unknown = boxes.len();
    for (pos, &i) in order.iter().enumerate() {
        cancelled(stop)?;
        let a = boxes[i];
        for &j in &order[pos + 1..] {
            let b = boxes[j];
            if b[0][axis] > a[1][axis] {
                break;
            }
            if remaining == 0 {
                return Ok(false);
            }
            remaining -= 1;
            if (0..3).all(|k| a[0][k] <= b[1][k] && b[0][k] <= a[1][k]) {
                for k in [i, j] {
                    if !overlaps[k] {
                        overlaps[k] = true;
                        unknown -= 1;
                    }
                }
                if unknown == 0 {
                    return Ok(true);
                }
            }
        }
        if !overlaps[i] {
            issue.record(a);
            unknown -= 1;
        }
    }
    Ok(true)
}

fn next(i: usize) -> usize {
    if i % 3 == 2 {
        i - 2
    } else {
        i + 1
    }
}

fn example([a, b, c]: Triangle) -> [P; 2] {
    if a == b {
        [a, c]
    } else {
        [a, b]
    }
}

struct Topology {
    /// Next half-edge on the same undirected edge. Self for boundaries, twin
    /// for pairs, a cycle for >2 faces, and MAX for omitted degenerate faces.
    ring: Vec<usize>,
    invalid: Option<&'static str>,
}

// Sorting millions of corners in one call can outlive several tool changes.
// Sort cache-sized runs, then merge with bounded cancellation intervals.
fn sort<T: Copy>(
    values: &mut Vec<T>,
    stop: &AtomicBool,
    cmp: impl Fn(&T, &T) -> std::cmp::Ordering,
) -> Result<(), &'static str> {
    let mut width = 16_384;
    for run in values.chunks_mut(width) {
        cancelled(stop)?;
        run.sort_unstable_by(&cmp);
    }
    if values.len() > width {
        let mut merged = Vec::with_capacity(values.len());
        while width < values.len() {
            merged.clear();
            for pair in values.chunks(2 * width) {
                cancelled(stop)?;
                let (mut left, mut right) = pair.split_at(width.min(pair.len()));
                while !left.is_empty() && !right.is_empty() {
                    if merged.len() % 8192 == 0 {
                        cancelled(stop)?;
                    }
                    if cmp(&left[0], &right[0]).is_gt() {
                        merged.push(right[0]);
                        right = &right[1..];
                    } else {
                        merged.push(left[0]);
                        left = &left[1..];
                    }
                }
                merged.extend_from_slice(left);
                merged.extend_from_slice(right);
            }
            std::mem::swap(values, &mut merged);
            width *= 2;
        }
    }
    cancelled(stop)
}

/// Weld *exactly* coincident corners, including -0/+0. Snapping nearby points
/// could bridge a real opening. Both callers validate coordinates before sorting.
fn topology(
    faces: &[Triangle],
    stop: &AtomicBool,
    out: &mut Findings,
) -> Result<Topology, &'static str> {
    if faces.len() > MAX_TRIANGLES {
        return Err("Triangle limit exceeded.");
    }
    let n = faces.len() * 3;
    let point = |i: usize| faces[i / 3][i % 3];
    let mut invalid = None;
    // Use 32-bit corner indices so even the merge scratch and input together
    // take no more room than one usize per corner on desktop.
    let mut order: Vec<_> = (0..n as u32).collect();
    sort(&mut order, stop, |&i, &j| {
        point(i as usize)
            .partial_cmp(&point(j as usize))
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    // The snapshot limit keeps even the fully unwelded corner count below u32::MAX.
    let mut ids = vec![0u32; n];
    let mut vertices = 0u32;
    let mut last = None;
    for (pos, &i) in order.iter().enumerate() {
        if pos % 8192 == 0 {
            cancelled(stop)?;
        }
        let p = point(i as usize);
        if last != Some(p) {
            vertices += 1;
            last = Some(p);
        }
        ids[i as usize] = vertices;
    }
    drop(order);
    let mut keys = Vec::with_capacity(faces.len());
    let mut degenerate = Vec::with_capacity(faces.len());
    for (f, &[a, b, c]) in faces.iter().enumerate() {
        if f % 4096 == 0 {
            cancelled(stop)?;
        }
        let area = length(cross(sub(b, a), sub(c, a)));
        if !area.is_finite() {
            return Err("Invalid mesh coordinates");
        }
        degenerate.push(area == 0.);
        if area == 0. {
            invalid = Some("Degenerate triangles.");
            out.degenerate.record(example(faces[f]));
        }
        let mut key = [ids[3 * f], ids[3 * f + 1], ids[3 * f + 2]];
        key.sort_unstable();
        keys.push((key, f as u32));
    }
    sort(&mut keys, stop, Ord::cmp)?;
    for (pos, pair) in keys.windows(2).enumerate() {
        if pos % 8192 == 0 {
            cancelled(stop)?;
        }
        if pair[0].0 == pair[1].0 {
            invalid.get_or_insert("Non-manifold edge or duplicate face.");
            out.duplicate.record(example(faces[pair[1].1 as usize]));
        }
    }
    drop(keys);
    let mut order = Vec::with_capacity(n);
    for (f, skip) in degenerate.into_iter().enumerate() {
        if f % 8192 == 0 {
            cancelled(stop)?;
        }
        if !skip {
            let i = 3 * f as u32;
            order.extend_from_slice(&[i, i + 1, i + 2]);
        }
    }
    let key = |edge: u32| {
        let i = edge as usize;
        let (a, b) = (ids[i], ids[next(i)]);
        (a.min(b), a.max(b))
    };
    sort(&mut order, stop, |&i, &j| key(i).cmp(&key(j)))?;
    let mut ring = vec![usize::MAX; n];
    for (index, group) in order.chunk_by(|&i, &j| key(i) == key(j)).enumerate() {
        if index % 4096 == 0 {
            cancelled(stop)?;
        }
        let i = group[0] as usize;
        let line = [point(i), point(next(i))];
        match group {
            [_] => {
                invalid.get_or_insert("Open mesh (not watertight).");
                out.open.record(line);
            }
            [a, b] => {
                if ids[*a as usize] == ids[*b as usize] {
                    invalid.get_or_insert("Inconsistent face winding.");
                    out.winding.record(line);
                }
            }
            _ => {
                invalid.get_or_insert("Non-manifold edge or duplicate face.");
                out.edges.record(line);
            }
        }
        let mut prior = group[group.len() - 1];
        for (pos, &edge) in group.iter().enumerate() {
            if pos != 0 && pos % 8192 == 0 {
                cancelled(stop)?;
            }
            ring[prior as usize] = edge as usize;
            prior = edge;
        }
    }
    drop(order);
    cancelled(stop)?;
    // Traverse both incident edges of a corner so a flipped triangle or an
    // open boundary does not by itself split a fan. Count pinches once per vertex.
    let mut seen = vec![false; n];
    let mut fans = vec![0u8; vertices as usize + 1];
    let mut stack = Vec::new();
    for i in 0..n {
        if i % 4096 == 0 {
            cancelled(stop)?;
        }
        if seen[i] || ring[i] == usize::MAX {
            continue;
        }
        let v = ids[i];
        let count = &mut fans[v as usize];
        if *count == 1 {
            invalid.get_or_insert("Non-manifold vertex.");
            out.vertices.record([point(i); 2]);
        }
        *count = count.saturating_add(1);
        seen[i] = true;
        stack.push(i);
        while let Some(j) = stack.pop() {
            cancelled(stop)?;
            for edge in [j, next(next(j))] {
                let other = ring[edge];
                let k = if ids[other] == v { other } else { next(other) };
                if !seen[k] {
                    seen[k] = true;
                    stack.push(k);
                }
            }
        }
    }
    Ok(Topology { ring, invalid })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Solid {
    pub volume: f64,
    pub centroid: P,
}

/// Properties allows several valid shells with the same winding. Thickness
/// eligibility above deliberately requires just one shell.
pub(super) fn solid(faces: &[Triangle], stop: &AtomicBool) -> Result<Solid, &'static str> {
    analyze(faces, stop, &mut Findings::new())?
}

/// Separate fatal input/cancellation errors from a successfully inspected mesh
/// for which reporting volume would be unsafe. Continue counting all shells.
fn analyze(
    faces: &[Triangle],
    stop: &AtomicBool,
    out: &mut Findings,
) -> Result<Result<Solid, &'static str>, &'static str> {
    cancelled(stop)?;
    let Topology { ring, mut invalid } = topology(faces, stop, out)?;
    let topology_ok = invalid.is_none();
    let mut seen = vec![false; faces.len()];
    let mut shell = Vec::new();
    let mut volume = 0.;
    let mut moment = [0.; 3];
    let mut winding = None;
    let before = out.shells;
    for start in 0..faces.len() {
        if start % 8192 == 0 {
            cancelled(stop)?;
        }
        if seen[start] || ring[start * 3] == usize::MAX {
            continue;
        }
        if out.shells > before {
            out.disconnected.record(example(faces[start]));
        }
        out.shells += 1;
        shell.clear();
        shell.push(start);
        seen[start] = true;
        let mut pos = 0;
        while pos < shell.len() {
            if pos % 4096 == 0 {
                cancelled(stop)?;
            }
            let f = shell[pos];
            pos += 1;
            for &i in &ring[f * 3..f * 3 + 3] {
                if !seen[i / 3] {
                    seen[i / 3] = true;
                    shell.push(i / 3);
                }
            }
        }
        if invalid.is_some() {
            continue;
        }
        match shell_volume(faces, &shell, stop) {
            Err(reason) => invalid = Some(reason),
            Ok((signed, center)) => {
                // Don't silently fill cavities or cancel oppositely wound bodies.
                if winding
                    .replace(signed > 0.)
                    .is_some_and(|s| s != (signed > 0.))
                {
                    invalid = Some("Opposing shells; cavity volume uncertain.");
                }
                volume += signed.abs();
                moment = add(moment, mul(center, signed.abs()));
            }
        }
    }
    cancelled(stop)?;
    if volume <= 0. || !volume.is_finite() || !moment.iter().all(|v| v.is_finite()) {
        invalid.get_or_insert("Invalid enclosed volume.");
    }
    if let Some(reason) = invalid {
        if topology_ok && !faces.is_empty() {
            out.volume.record(example(faces[0]));
        }
        return Ok(Err(reason));
    }
    Ok(Ok(Solid {
        volume,
        centroid: mul(moment, 1. / volume),
    }))
}

/// Use a local reference per connected shell to avoid cancellation far from
/// the origin. Each oriented tetrahedron contributes its first moment.
fn shell_volume(
    faces: &[Triangle],
    shell: &[usize],
    stop: &AtomicBool,
) -> Result<(f64, P), &'static str> {
    let origin = faces[shell[0]][0];
    let (mut low, mut high) = ([0_f64; 3], [0_f64; 3]);
    let (mut signed, mut magnitude) = (0., 0.);
    let mut weighted = [0.; 3];
    for (index, &f) in shell.iter().enumerate() {
        if index % 4096 == 0 {
            cancelled(stop)?;
        }
        let [a, b, c] = faces[f].map(|p| {
            let p = sub(p, origin);
            for i in 0..3 {
                low[i] = low[i].min(p[i]);
                high[i] = high[i].max(p[i]);
            }
            p
        });
        let six = dot(a, cross(b, c));
        signed += six;
        magnitude += six.abs();
        weighted = add(weighted, mul(add(add(a, b), c), six));
    }
    if signed.abs() <= 1e-10 * magnitude || !signed.is_finite() {
        return Err("Zero or unreliable enclosed volume.");
    }
    let v = signed.abs() / 6.;
    let center = mul(weighted, 0.25 / signed);
    let bounds = sub(high, low).iter().product::<f64>();
    if v <= 1e-12 * bounds
        || v > bounds * (1. + 1e-9)
        || (0..3).any(|i| !center[i].is_finite() || center[i] < low[i] || center[i] > high[i])
    {
        return Err("Enclosed volume inconsistent with mesh bounds.");
    }
    Ok((signed / 6., add(origin, center)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tetra(x: f64) -> Body {
        let (a, b, c, d) = ([x, 0., 0.], [x + 1., 0., 0.], [x, 1., 0.], [x, 0., 1.]);
        Body {
            component: None,
            triangles: vec![[a, c, b], [a, b, d], [a, d, c], [b, c, d]],
        }
    }

    fn inspect_all(bodies: &[Body]) -> Report {
        let r = inspect(bodies, &AtomicBool::new(false)).unwrap();
        assert!(r
            .issues
            .iter()
            .all(|i| i.count > 0 && i.lines.len() == i.count.min(32)));
        r
    }

    const PLATE: Triangle = [[0., 0., 0.], [4., 0., 0.], [0., 4., 0.]];
    const PIERCE: Triangle = [[1., 1., -2.], [1., 1., 2.], [2., 1., 2.]];

    fn indexed(triangles: Vec<Triangle>) -> (Body, Bvh) {
        let tree = Bvh::build(&triangles, &AtomicBool::new(false)).unwrap();
        (
            Body {
                component: None,
                triangles,
            },
            tree,
        )
    }

    #[test]
    fn optional_crossings_count_each_pair_once_across_leaves_and_cap_examples() {
        let stop = AtomicBool::new(false);
        let mut tris = vec![PLATE; 7];
        tris.extend([PIERCE; 8]);
        let (body, tree) = indexed(tris);
        let bodies = [body];
        let mut r = inspect_all(&bodies);
        assert_eq!(r.crossings_complete, None);
        assert_eq!(r.counts.crossings, 0);
        check_crossings(&mut r, &bodies, &[tree], &stop).unwrap();
        assert_eq!(r.crossings_complete, Some(true));
        assert_eq!(r.counts.crossings, 56);
        let issue = r.issues.iter().find(|i| i.name == CROSSINGS).unwrap();
        assert_eq!(issue.count, 56);
        assert_eq!(issue.lines, vec![[[1., 1., 0.], [1.5, 1., 0.]]; 32]);
    }

    #[test]
    fn no_cross_body_tests_or_seam_failures() {
        let (a, ta) = indexed(vec![PLATE]);
        let (b, tb) = indexed(vec![PIERCE]);
        let (c, tc) = indexed(tetra(0.).triangles);
        let bodies = [a, b, c];
        let mut r = inspect_all(&bodies);
        check_crossings(&mut r, &bodies, &[ta, tb, tc], &AtomicBool::new(false)).unwrap();
        assert_eq!(r.crossings_complete, Some(true));
        assert_eq!(r.counts.crossings, 0);
        assert!(r.issues.iter().all(|i| i.name != CROSSINGS));
    }

    #[test]
    fn shared_search_budget_keeps_partial_results_and_cancellation_is_atomic() {
        let stop = AtomicBool::new(false);
        let (a, ta) = indexed(vec![PLATE, PIERCE]);
        let (b, tb) = indexed(vec![PIERCE, PLATE]);
        let bodies = [a, b];
        let trees = [ta, tb];
        let mut r = inspect_all(&bodies);
        assert!(check_crossings(&mut r, &bodies, &trees[..1], &stop).is_err());
        // The first body spends one node pair and one triangle pair.
        crossing_pass(&mut r, &bodies, &trees, &stop, 2).unwrap();
        assert_eq!(r.crossings_complete, Some(false));
        assert_eq!(r.counts.crossings, 1);
        stop.store(true, Ordering::Relaxed);
        assert!(check_crossings(&mut r, &bodies, &trees, &stop).is_err());
        assert_eq!(r.crossings_complete, Some(false));
        assert_eq!(r.counts.crossings, 1);
        stop.store(false, Ordering::Relaxed);
        check_crossings(&mut r, &bodies, &trees, &stop).unwrap();
        assert_eq!(r.crossings_complete, Some(true));
        assert_eq!(r.counts.crossings, 2);
        assert_eq!(r.issues.iter().filter(|i| i.name == CROSSINGS).count(), 1);
    }

    #[test]
    fn local_findings_feed_aggregate_once_and_cancellation_does_not_poison_it() {
        let mut open = tetra(0.);
        open.triangles.pop();
        let bodies = [tetra(4.), open];
        let cache = Cache::default();
        let stop = AtomicBool::new(false);
        assert!(!cache.closed(&bodies, 1, &stop).unwrap());
        assert_eq!(cache.picked.lock().unwrap().len(), 1);
        stop.store(true, Ordering::Relaxed);
        assert!(cache.report(&bodies, &stop).is_err());
        assert!(cache.all.get().is_none());
        stop.store(false, Ordering::Relaxed);
        let report = cache.report(&bodies, &stop).unwrap();
        assert_eq!(report.closed, vec![true, false]);
        assert_eq!(report.counts.open_edges, 3);
        assert_eq!(report.counts.isolated_bodies, 2);
        assert!(cache.closed(&bodies, 0, &stop).unwrap());
        assert!(cache.picked.lock().unwrap().is_empty());
        assert!(std::ptr::eq(report, cache.report(&bodies, &stop).unwrap()));
    }

    #[test]
    fn multi_run_sort_preserves_duplicates_and_honors_cancellation() {
        let stop = AtomicBool::new(false);
        let mut values: Vec<_> = (0..70_003).map(|i| i * 31 % 417).collect();
        let mut expected = values.clone();
        expected.sort_unstable();
        sort(&mut values, &stop, Ord::cmp).unwrap();
        assert_eq!(values, expected);
        assert!(sort(&mut values, &stop, |a, b| {
            stop.store(true, Ordering::Relaxed);
            a.cmp(b)
        })
        .is_err());
    }

    #[test]
    fn exact_weld_includes_signed_zero_but_not_cracks() {
        let mut b = tetra(0.);
        b.triangles[0][0][0] = -0.;
        let r = inspect_all(&[b.clone()]);
        assert!(r.issues.is_empty());
        assert_eq!(r.closed, vec![true]);
        b.triangles[0][0][0] = 1e-13;
        let r = inspect_all(&[b]);
        assert_eq!(r.counts.open_edges, 4);
        assert_eq!(r.counts.nonmanifold_vertices, 0);
        assert_eq!(r.closed, vec![false]);
    }

    #[test]
    fn boundaries_flips_and_zero_area_are_distinct() {
        let mut open = tetra(0.);
        open.triangles.pop();
        let mut flipped = tetra(0.);
        flipped.triangles[0].swap(1, 2);
        let mut degenerate = tetra(0.);
        degenerate
            .triangles
            .push([[0.; 3], [1., 0., 0.], [0.5, 0., 0.]]);
        let r = inspect_all(&[open, flipped, degenerate]);
        assert_eq!(r.closed, vec![false; 3]);
        assert_eq!(r.counts.open_edges, 3);
        assert_eq!(r.counts.inconsistent_edges, 3);
        assert_eq!(r.counts.degenerate_faces, 1);
        assert_eq!(r.counts.nonmanifold_vertices, 0);
        assert_eq!(r.counts.nonmanifold_edges, 0);
        assert_eq!(r.counts.shells, 3);
        assert_eq!(r.counts.isolated_bodies, 0);
    }

    #[test]
    fn duplicates_count_extra_copies_even_when_opposed() {
        let mut b = tetra(0.);
        let [a, c, d] = b.triangles[0];
        b.triangles.extend([[d, c, a], [c, d, a]]);
        let r = inspect_all(&[b]);
        assert_eq!(r.counts.duplicate_faces, 2);
        assert_eq!(r.counts.nonmanifold_edges, 3);
        assert_eq!(r.counts.shells, 1);
        assert_eq!(r.closed, vec![false]);
        let pair = Body {
            component: None,
            triangles: vec![[a, c, d], [d, c, a]],
        };
        let r = inspect_all(&[pair]);
        assert_eq!(r.counts.duplicate_faces, 1);
        assert_eq!(r.counts.nonmanifold_edges, 0);
        assert_eq!(r.counts.inconsistent_edges, 0);
        assert_eq!(r.closed, vec![false]);
    }

    #[test]
    fn pinched_vertex_is_reported_once_with_a_point_example() {
        let mut b = tetra(0.);
        b.triangles.extend(
            tetra(0.)
                .triangles
                .into_iter()
                .map(|t| t.map(|p| mul(p, -1.))),
        );
        let r = inspect_all(&[b]);
        assert_eq!(r.counts.nonmanifold_vertices, 1);
        assert_eq!(r.counts.disconnected_shells, 1);
        assert_eq!(r.counts.nonmanifold_edges, 0);
        assert!(r.issues.iter().any(|i| i.lines == vec![[[0.; 3]; 2]]));
        assert_eq!(r.closed, vec![false]);
    }

    #[test]
    fn separate_bodies_do_not_weld_and_touching_bounds_are_not_isolates() {
        let r = inspect_all(&[tetra(0.), tetra(0.), tetra(1.), tetra(10.)]);
        assert_eq!(r.closed, vec![true; 4]);
        assert_eq!(r.counts.bodies, 4);
        assert_eq!(r.counts.triangles, 16);
        assert_eq!(r.counts.isolated_bodies, 1);
        assert_eq!(r.counts.disconnected_shells, 0);
        assert!(r.isolation_complete);
        let mut b = tetra(0.);
        b.triangles.extend(tetra(10.).triangles);
        assert!(solid(&b.triangles, &AtomicBool::new(false)).is_ok());
        let r = inspect_all(&[b]);
        assert_eq!(r.counts.shells, 2);
        assert_eq!(r.counts.disconnected_shells, 1);
        assert_eq!(r.counts.isolated_bodies, 0);
        assert_eq!(r.closed, vec![false]);
    }

    #[test]
    fn topologically_closed_but_flat_fails_volume_check() {
        let mut flat = tetra(0.);
        for p in flat.triangles.iter_mut().flatten() {
            if p[2] == 1. {
                *p = [1., 1., 0.];
            }
        }
        let r = inspect_all(&[flat]);
        assert_eq!(r.counts.unreliable_volumes, 1);
        assert_eq!(r.closed, vec![false]);
    }

    #[test]
    fn example_limit_does_not_limit_counts() {
        let mut b = tetra(0.);
        b.triangles = vec![[[1.; 3]; 3]; 50];
        let r = inspect_all(&[b]);
        assert_eq!(r.counts.degenerate_faces, 50);
        assert_eq!(r.counts.duplicate_faces, 49);
        assert_eq!(r.counts.shells, 0);
        assert_eq!(r.closed, vec![false]);
    }

    #[test]
    fn rejects_bad_inputs_and_cancellation() {
        let stop = AtomicBool::new(false);
        let mut b = tetra(0.);
        b.triangles[1][0][1] = f64::NAN;
        assert!(inspect(&[b], &stop).is_err());
        assert!(inspect(&[], &stop).is_err());
        assert!(inspect(
            &[Body {
                component: None,
                triangles: vec![]
            }],
            &stop
        )
        .is_err());
        stop.store(true, Ordering::Relaxed);
        assert_eq!(inspect(&[tetra(0.)], &stop).unwrap_err(), "Cancelled");
    }
}
