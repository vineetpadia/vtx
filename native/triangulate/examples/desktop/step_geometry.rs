//! Resolve *recognized* edges against the STEP trims that produced them. The
//! mesh welder supplies the spatial hash: require every consecutive welded pair
//! to belong unambiguously to a source edge, and every such edge in its entirety.
//! No nearest-circle heuristic, cross-part search or second STEP parse.
use super::{
    features::{Circle, Feature},
    model::Scene,
    picking::Hit,
    section::Plane,
    vec3::{add, cross, dot, length, mul, sub, unit, P},
};
use std::{
    collections::{HashMap, HashSet},
    f64::consts::TAU,
};
use triangulate::analytic::{ArcEdge, Edge, Face, Geometry, Placement, Span};

fn pair(i: usize, j: usize) -> (usize, usize) {
    (i.min(j), i.max(j))
}

pub struct Matcher<'a> {
    source: &'a Placement,
    segments: HashMap<(usize, usize), Option<Edge>>,
    // Index of the only cylindrical face incident to an arc, if unambiguous.
    walls: HashMap<u32, Option<usize>>,
    // Keys are feature indices, not global STEP entity IDs. Non-rims have no arcs.
    promoted: HashMap<usize, Vec<u32>>,
}
impl<'a> Matcher<'a> {
    pub fn new(source: &'a Placement) -> Self {
        Self {
            source,
            segments: HashMap::new(),
            walls: HashMap::new(),
            promoted: HashMap::new(),
        }
    }
    pub fn index(&mut self, ids: &[usize]) {
        let g = &self.source.geometry;
        let segments = &mut self.segments;
        let mut bind = |span: Span, edge| {
            let mut i = span.first as usize;
            for k in 1..=span.segments {
                let j = if k == span.segments {
                    span.last as usize
                } else {
                    i + 1
                };
                let (Some(&a), Some(&b)) = (ids.get(i), ids.get(j)) else {
                    break;
                };
                if a != b && a != usize::MAX && b != usize::MAX {
                    segments
                        .entry(pair(a, b))
                        .and_modify(|slot| *slot = None)
                        .or_insert(Some(edge));
                }
                i = j;
            }
        };
        for (i, l) in g.lines.iter().enumerate() {
            bind(l.span, Edge::Line(i as u32));
        }
        for (i, a) in g.arcs.iter().enumerate() {
            bind(a.span, Edge::Arc(i as u32));
        }
        for (i, c) in g.cylinders.iter().enumerate() {
            for edge in &g.boundaries[c.face.edges.clone()] {
                if let Edge::Arc(id) = edge {
                    self.walls
                        .entry(*id)
                        .and_modify(|v| *v = None)
                        .or_insert(Some(i));
                }
            }
        }
    }
    pub fn matched(&self, id: usize) -> bool {
        self.promoted.contains_key(&id)
    }

    pub fn promote(&mut self, id: usize, f: &mut Feature, path: &[usize]) {
        let p = self.source;
        let g = &p.geometry;
        match f {
            Feature::Line { a, b } if path.len() == 2 => {
                let Some(Some(Edge::Line(i))) = self.segments.get(&pair(path[0], path[1])) else {
                    return;
                };
                let mut ends = g.lines[*i as usize].ends.map(|x| p.point(x));
                if length(sub(ends[0], *a)) > length(sub(ends[1], *a)) {
                    ends.swap(0, 1);
                }
                let size = length(sub(*a, *b));
                let tol = tolerance(*a, size).max(tolerance(*b, size));
                if length(sub(ends[0], *a)) <= tol && length(sub(ends[1], *b)) <= tol {
                    *a = ends[0];
                    *b = ends[1];
                    self.promoted.insert(id, Vec::new());
                }
            }
            Feature::Circle(c) => {
                let mut counts = HashMap::new();
                let mut arcs = Vec::new();
                for w in path.windows(2) {
                    let Some(Some(Edge::Arc(i))) = self.segments.get(&pair(w[0], w[1])) else {
                        return;
                    };
                    let n = counts.entry(*i).or_insert(0u32);
                    if *n == 0 {
                        arcs.push(*i);
                    }
                    *n += 1;
                }
                if arcs.is_empty()
                    || counts
                        .iter()
                        .any(|(&i, &n)| g.arcs[i as usize].span.segments != n)
                {
                    return;
                }
                if let Some(source) = source_circle(c, p, &arcs, path.first() == path.last()) {
                    *c = source;
                    self.promoted.insert(id, arcs);
                }
            }
            _ => (),
        }
    }

    /// Two coaxial rings alone do not prove a wall (e.g. two washers). Every
    /// arc on both rims must bound the same set of cylindrical patches. Restrict
    /// to complete bands: two trims and, when split, only axial seams.
    pub fn cylinder(
        &mut self,
        id: usize,
        (ia, a): (usize, &Circle),
        (ib, b): (usize, &Circle),
    ) -> Option<Feature> {
        if a.sweep != TAU || b.sweep != TAU {
            return None;
        }
        let p = self.source;
        let g = &p.geometry;
        let mut faces = HashSet::new();
        let mut owner = HashMap::new();
        for (side, i) in [ia, ib].iter().enumerate() {
            for &arc in self.promoted.get(i)? {
                faces.insert((*self.walls.get(&arc)?)?);
                if owner.insert(arc, side).is_some() {
                    return None;
                }
            }
        }
        let first = *faces.iter().min()?;
        let mut rim = a.clone();
        let cyl = &g.cylinders[first];
        let axis = unit(p.vector(cyl.face.axis))?;
        let origin = p.point(cyl.face.origin);
        let height = dot(sub(b.center, a.center), axis);
        let tol = a.radius * 1e-7;
        if !(height.abs() > tol
            && (cyl.radius - a.radius).abs() <= tol
            && (cyl.radius - b.radius).abs() <= tol)
        {
            return None;
        }
        for i in faces {
            let c = &g.cylinders[i];
            // More boundaries than both trims plus two seams cannot be
            // this simple band. Don't repeatedly walk large perforated faces.
            if c.face.edges.len() > owner.len() + 2 {
                return None;
            }
            let n = unit(p.vector(c.face.axis))?;
            if !((c.radius - cyl.radius).abs() <= tol && length(cross(n, axis)) < 1e-7) {
                return None;
            }
            for r in [a, b] {
                if length(cross(n, r.normal())) > 1e-7
                    || length(cross(sub(r.center, p.point(c.face.origin)), n)) > tol
                {
                    return None;
                }
            }
            let mut sweeps = [0.; 2];
            let mut seams = 0;
            for edge in &g.boundaries[c.face.edges.clone()] {
                match edge {
                    Edge::Arc(k) => sweeps[*owner.get(k)?] += g.arcs[*k as usize].sweep,
                    Edge::Line(k) => {
                        seams += 1;
                        let [u, v] = g.lines[*k as usize].ends.map(|x| p.point(x));
                        if length(cross(sub(u, v), axis)) > tol
                            || (length(sub(u, v)) - height.abs()).abs() > tol
                        {
                            return None;
                        }
                    }
                }
            }
            if !(seams == 2 || (seams == 0 && (sweeps[0] - TAU).abs() < 1e-7))
                || sweeps[0] == 0.
                || (sweeps[0] - sweeps[1]).abs() > 1e-7
            {
                return None;
            }
        }
        rim.center = add(origin, mul(axis, dot(sub(a.center, origin), axis)));
        rim.radius = cyl.radius;
        rim.v = unit(cross(axis, rim.u))?;
        rim.u = cross(rim.v, axis);
        self.promoted.insert(id, Vec::new());
        Some(Feature::Cylinder { rim, height })
    }
}

// Allow f32 readback error, but never let large world coordinates authorize
// a substantial change relative to the size of the measured feature.
fn tolerance(center: P, size: f64) -> f64 {
    ((length(center) + size) * 5e-7).min(size * 5e-5)
}
fn source_circle(fit: &Circle, p: &Placement, arcs: &[u32], closed: bool) -> Option<Circle> {
    let g = &p.geometry;
    let a = &g.arcs[*arcs.first()? as usize];
    let center = p.point(a.center);
    let n = unit(p.vector(a.axis))?;
    let tol = tolerance(center, a.radius);
    if !(length(sub(center, fit.center)) <= tol
        && (fit.radius - a.radius).abs() <= tol
        && fit.deviation <= tol
        && length(cross(fit.normal(), n)) <= 1e-4)
    {
        return None;
    }
    let mut sweep = 0.;
    for &i in arcs {
        let b = &g.arcs[i as usize];
        if length(sub(a.center, b.center)) > a.radius * 1e-8
            || (a.radius - b.radius).abs() > a.radius * 1e-8
            || length(cross(a.axis, b.axis)) > 1e-8
        {
            return None;
        }
        sweep += b.sweep;
    }
    if (sweep - fit.sweep.abs()).abs() > 2e-4 {
        return None;
    }
    if closed {
        if (sweep - TAU).abs() > 1e-7 {
            return None;
        }
        sweep = TAU;
    } else if arcs.len() != 1 {
        return None;
    }
    let v = unit(cross(n, p.vector(sub(a.ends[0], a.center))))?;
    let c = Circle {
        center,
        u: cross(v, n),
        v,
        radius: a.radius,
        start: 0.,
        sweep,
        ..fit.clone()
    };
    if !closed {
        let ends = [fit.at(fit.start), fit.at(fit.start + fit.sweep)];
        if ![[0, 1], [1, 0]].iter().any(|&[i, j]| {
            length(sub(c.at(0.), ends[i])) <= tol && length(sub(c.at(sweep), ends[j])) <= tol
        }) {
            return None;
        }
    }
    Some(c)
}

/// Source attribution for selected feature clones, including lines. Check full
/// equality after the compact key lookup. DXF's `Circle::exact` stays separate.
#[derive(Default)]
pub struct Provenance(HashMap<u64, usize>);
impl Provenance {
    fn key(f: &Feature) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        std::mem::discriminant(f).hash(&mut hash);
        match f {
            Feature::Line { a, b } => [a, b]
                .iter()
                .for_each(|p| p.map(f64::to_bits).hash(&mut hash)),
            Feature::Circle(c) | Feature::Cylinder { rim: c, .. } => {
                for x in [c.center, c.u, c.v, [c.radius, c.start, c.sweep]] {
                    x.map(f64::to_bits).hash(&mut hash);
                }
                f.length().to_bits().hash(&mut hash);
            }
            Feature::Curve { .. } => (),
        }
        hash.finish()
    }
    pub fn record(&mut self, id: usize, f: &Feature, matched: bool) {
        // A cloned selection cannot distinguish coincident identical features.
        // If either instance lacked provenance, do not attribute the clone.
        if matches!(f, Feature::Curve { .. }) {
            return;
        }
        let entry = self.0.entry(Self::key(f)).or_insert(id);
        if !matched {
            *entry = usize::MAX;
        }
    }
    pub fn contains(&self, all: &[Feature], f: &Feature) -> bool {
        self.0.get(&Self::key(f)).and_then(|&i| all.get(i)) == Some(f)
    }
}

fn plane_basis(n: P) -> Option<(P, P)> {
    let x = unit(cross(
        n,
        if n[0].abs() < 0.8 {
            [1., 0., 0.]
        } else {
            [0., 1., 0.]
        },
    ))?;
    Some((x, cross(n, x)))
}

/// Verify finite trims using crossing parity across *all* loops (including holes).
/// Near a curved boundary reject the whole chord-error band, not just the chord.
fn contains(g: &Geometry, edges: &[Edge], n: P, hit: P, tol: f64) -> Option<bool> {
    let (x, y) = plane_basis(n)?;
    let mut inside = false;
    let mut segment = |a: P, b: P, error: f64| {
        let a = sub(a, hit);
        let b = sub(b, hit);
        if dot(a, n).abs() > tol || dot(b, n).abs() > tol {
            return None;
        }
        let d = sub(b, a);
        let t = (-dot(a, d) / dot(d, d)).clamp(0., 1.);
        if !t.is_finite() || length(add(a, mul(d, t))) <= tol + error {
            return None;
        }
        let (ya, yb) = (dot(a, y), dot(b, y));
        if (ya > 0.) != (yb > 0.) && dot(a, x) + dot(d, x) * ya / (ya - yb) > 0. {
            inside = !inside;
        }
        Some(())
    };
    for edge in edges {
        match edge {
            Edge::Line(i) => {
                let [a, b] = g.lines[*i as usize].ends;
                segment(a, b, 0.)?;
            }
            Edge::Arc(i) => {
                let ArcEdge {
                    center,
                    axis,
                    ends,
                    radius,
                    sweep,
                    span,
                } = g.arcs[*i as usize];
                let step = sweep / f64::from(span.segments);
                let v = unit(cross(axis, sub(ends[0], center)))?;
                let radial = cross(v, axis);
                let at = |t: f64| {
                    add(
                        center,
                        mul(add(mul(radial, t.cos()), mul(v, t.sin())), radius),
                    )
                };
                let mut a = ends[0];
                let error = radius * (1. - (0.5 * step).cos());
                for k in 1..=span.segments {
                    let b = if k == span.segments {
                        ends[1]
                    } else {
                        at(f64::from(k) * step)
                    };
                    segment(a, b, error)?;
                    a = b;
                }
            }
        }
    }
    Some(inside)
}

// Chords are only a certificate of simple, disjoint contours and nesting.
// Neither the area nor the perimeter is measured on this polygon.
struct Chord {
    a: P,
    b: P,
    error: f64,
    half_angle: f64,
    next: usize,
}

fn simple(chords: &[Chord], n: P, tol: f64) -> bool {
    for (i, a) in chords.iter().enumerate() {
        let d = sub(a.b, a.a);
        let size = length(d);
        if !(size > tol && size.is_finite()) {
            return false;
        }
        let next = &chords[a.next];
        let outgoing = sub(next.b, next.a);
        // At a shared endpoint, the directions to all points of an arc
        // deviate from its chord by at most half its subtended angle. Reject
        // overlapping direction cones (including a retrace or tangent cusp).
        if !(dot(mul(d, -1.), outgoing)
            < size * length(outgoing) * (a.half_angle + next.half_angle + 1e-6).cos())
        {
            return false;
        }
        for (j, b) in chords.iter().enumerate().skip(i + 1) {
            if a.next == j || b.next == i {
                continue;
            }
            // Require a separating axis with room for BOTH circular segments.
            let gap = a.error + b.error + tol;
            if (0..3).any(|k| {
                a.a[k].max(a.b[k]) + gap < b.a[k].min(b.b[k])
                    || b.a[k].max(b.b[k]) + gap < a.a[k].min(a.b[k])
            }) {
                continue;
            }
            let apart = |u: &Chord, v: &Chord| {
                let axis = cross(n, sub(u.b, u.a));
                let eps = length(axis) * gap;
                let x = dot(axis, sub(v.a, u.a));
                let y = dot(axis, sub(v.b, u.a));
                (x > eps && y > eps) || (x < -eps && y < -eps)
            };
            if !apart(a, b) && !apart(b, a) {
                return false;
            }
        }
    }
    true
}

/// Walk each closed source bound in trace order. Shared EDGE_CURVEs have
/// canonical (not per-face) directions, so orient them by exact STEP vertices.
/// Never weld a gap, guess a missing edge or use winding to identify a hole.
fn trim_metrics(g: &Geometry, f: &Face, rotate: impl Fn(P) -> P) -> Option<(f64, f64)> {
    // Bound quadratic validation on the pick path. Oversize faces still match.
    const MAX_CHORDS: usize = 1024;
    let mut edges = g.boundaries.get(f.edges.clone())?;
    if edges.len() > MAX_CHORDS {
        return None;
    }
    let ends = |edge| match edge {
        Edge::Line(i) => g.lines[i as usize].ends,
        Edge::Arc(i) => g.arcs[i as usize].ends,
    };
    let n = unit(rotate(f.axis))?;
    // Center before applying the rigid placement so large assembly translations
    // cancel exactly; work in f64 world vectors, not readback coordinates.
    let base = ends(*edges.first()?)[0];
    let world = |p| rotate(sub(p, base));
    let mut rings = Vec::new();
    let mut chords = Vec::new();
    let mut perimeter = 0.;
    while let Some(&first) = edges.first() {
        let [s, t] = ends(first);
        let start = if s == t || ends(*edges.get(1)?).contains(&t) {
            s
        } else {
            t
        };
        // Also center the shoelace sum on this ring: a small polygonal
        // hole can be far from the first point of the outer contour.
        let origin = world(start);
        let mut current = start;
        let begin = chords.len();
        let mut twice_area = 0.;
        loop {
            let (&edge, tail) = edges.split_first()?;
            edges = tail;
            let [s, t] = ends(edge);
            let reverse = current != s;
            if reverse && current != t {
                return None;
            }
            let a = world(current);
            current = if reverse { s } else { t };
            let b = world(current);
            twice_area += dot(n, cross(sub(a, origin), sub(b, origin)));
            match edge {
                Edge::Line(_) => {
                    perimeter += length(sub(b, a));
                    chords.push(Chord {
                        a,
                        b,
                        error: 0.,
                        half_angle: 0.,
                        next: chords.len() + 1,
                    });
                }
                Edge::Arc(i) => {
                    let arc = &g.arcs[i as usize];
                    let axis = unit(rotate(arc.axis))?;
                    let r = arc.radius;
                    if !(length(cross(axis, n)) < 1e-10
                        && r > 0.
                        && r.is_finite()
                        && arc.sweep > 0.
                        && arc.sweep <= TAU
                        && (s == t) == (arc.sweep == TAU))
                    {
                        return None;
                    }
                    let angle = if reverse ^ (dot(axis, n) < 0.) {
                        -arc.sweep
                    } else {
                        arc.sweep
                    };
                    let center = world(arc.center);
                    let u = sub(a, center);
                    let v = cross(n, u);
                    let at =
                        |theta: f64| add(center, add(mul(u, theta.cos()), mul(v, theta.sin())));
                    // On a shallow arc the radius alone is not a useful
                    // scale for endpoint agreement or tangent validation.
                    let eps = r * arc.sweep.min(1.) * 1e-10;
                    if !(dot(u, n).abs() <= eps
                        && (length(u) - r).abs() <= eps
                        && length(sub(at(angle), b)) <= eps)
                    {
                        return None;
                    }
                    // Signed circular segment between the edge and its chord.
                    twice_area += r * r * (angle - angle.sin());
                    perimeter += r * arc.sweep;
                    let count = (arc.sweep * (64. / TAU)).ceil() as usize;
                    let step = angle / count as f64;
                    let half_angle = step.abs() * 0.5;
                    let error = r * (1. - half_angle.cos());
                    let mut from = a;
                    for k in 1..=count {
                        let to = if k == count { b } else { at(k as f64 * step) };
                        chords.push(Chord {
                            a: from,
                            b: to,
                            error,
                            half_angle,
                            next: chords.len() + 1,
                        });
                        from = to;
                    }
                }
            }
            if chords.len() > MAX_CHORDS {
                return None;
            }
            if current == start {
                break;
            }
        }
        if chords.len() - begin < 3 {
            return None;
        }
        chords.last_mut()?.next = begin;
        rings.push((begin..chords.len(), 0.5 * twice_area.abs()));
    }
    let tol = perimeter * 1e-10;
    if rings.len() != f.bounds
        || !perimeter.is_finite()
        || !(dot(world(f.origin), n).abs() <= tol)
        || chords.iter().any(|c| dot(c.a, n).abs() > 0.25 * tol)
        || !simple(&chords, n, tol)
    {
        return None;
    }

    // With all error bands separated, parity at a vertex of another loop
    // cannot change when its curved edges are replaced by their chords.
    let (x, y) = plane_basis(n)?;
    let mut area = 0.;
    let mut outer = false;
    for (range, size) in &rings {
        if !(*size > tol * tol) {
            return None;
        }
        let point = chords[range.start].a;
        let mut depth = 0;
        for (other, _) in &rings {
            if other == range {
                continue;
            }
            let mut inside = false;
            for c in &chords[other.clone()] {
                let a = sub(c.a, point);
                let b = sub(c.b, point);
                let (ya, yb) = (dot(a, y), dot(b, y));
                if (ya > 0.) != (yb > 0.) && dot(a, x) + dot(sub(b, a), x) * ya / (ya - yb) > 0. {
                    inside = !inside;
                }
            }
            depth += usize::from(inside);
        }
        match depth {
            0 if !outer => {
                outer = true;
                area += *size;
            }
            1 => area -= *size,
            _ => return None, // disconnected patches or nested islands
        }
    }
    (outer && area.is_finite() && area > tol * perimeter).then_some((area, perimeter))
}

fn matched_plane(p: &Placement, point: P, normal: P, tol: f64) -> Option<(Plane, &Face)> {
    let g = &p.geometry;
    let normal = unit(normal)?;
    let mut found = None;
    for f in &g.planes {
        let mut n = unit(p.vector(f.axis))?;
        if length(cross(n, normal)) > 0.002 {
            continue;
        }
        let origin = p.point(f.origin);
        let d = sub(point, origin);
        if dot(n, d).abs() > tol {
            continue;
        }
        // STEP placements are orthonormal, so the inverse rotation is R^T.
        let local = add(
            f.origin,
            [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]].map(|e| dot(d, p.vector(e))),
        );
        if !contains(g, &g.boundaries[f.edges.clone()], f.axis, local, tol)? {
            continue;
        }
        if found.is_some() {
            return None;
        }
        if dot(n, normal) < 0. {
            n = mul(n, -1.);
        }
        found = Plane::through(n, origin).map(|plane| (plane, f));
    }
    found
}

fn picked_plane(scene: &Scene, hit: Hit) -> Option<(Plane, &Placement, &Face)> {
    let part = scene.parts.get(hit.component.unwrap_or(0))?;
    let p = part.step.as_ref()?;
    if hit.component
        != part
            .instances
            .as_ref()
            .and_then(|i| i.components.first().copied())
    {
        return None;
    }
    let shift = match (hit.component, &scene.explosion) {
        (Some(id), Some(e)) if e.contains(id) => e.applied_offset(id).map(f64::from),
        _ => [0.; 3],
    };
    let point = hit.point.map(f64::from);
    let [lo, hi] = part.bounds.map(|p| p.map(f64::from));
    let part_size = length(sub(hi, lo));
    let tol = ((f64::from(scene.diameter) + length(point)) * 6e-7).min(part_size * 1e-5);
    let (mut plane, face) = matched_plane(p, sub(point, shift), hit.normal?.map(f64::from), tol)?;
    plane.offset += dot(plane.normal, shift);
    Some((plane, p, face))
}

/// Source plane in world coordinates, only for a confirmed picked STEP patch.
/// Call on a completed pick (not every redraw), with its original scene.
pub fn plane_at(scene: &Scene, hit: Hit) -> Option<Plane> {
    picked_plane(scene, hit).map(|(plane, _, _)| plane)
}

/// Completed picks only. Optional (net area, total perimeter including holes)
/// in squared and linear model units; a failed trim check never loses the plane.
pub fn plane_details(scene: &Scene, hit: Hit) -> Option<(Plane, Option<(f64, f64)>)> {
    let (plane, p, face) = picked_plane(scene, hit)?;
    Some((plane, trim_metrics(&p.geometry, face, |v| p.vector(v))))
}

fn shift(scene: &Scene, component: Option<usize>) -> P {
    match (component, &scene.explosion) {
        (Some(id), Some(e)) if e.contains(id) => e.applied_offset(id).map(f64::from),
        _ => [0.; 3],
    }
}

/// The boundary of the confirmed STEP face under a pick, holes included.
pub fn plane_outline(scene: &Scene, hit: Hit) -> Vec<Vec<P>> {
    let Some((_, p, face)) = picked_plane(scene, hit) else { return Vec::new() };
    let shift = shift(scene, hit.component);
    let place = |v: P| add(p.point(v), shift);
    p.geometry.boundaries.get(face.edges.clone()).unwrap_or(&[]).iter().filter_map(|edge| {
        Some(match edge {
            Edge::Line(i) => p.geometry.lines.get(*i as usize)?.ends.map(place).to_vec(),
            Edge::Arc(i) => {
                let arc = p.geometry.arcs.get(*i as usize)?;
                let u = sub(arc.ends[0], arc.center);
                let v = cross(unit(arc.axis)?, u);
                let steps = (arc.sweep.abs() / TAU * 64.).ceil().max(2.) as usize;
                (0..=steps).map(|n| {
                    let t = arc.sweep * n as f64 / steps as f64;
                    place(add(arc.center, add(mul(u, t.cos()), mul(v, t.sin()))))
                }).collect()
            }
        })
    }).collect()
}

/// Whether the STEP cylinder with this rim is a shaft (true) or a hole (false).
pub fn wall_faces_out(scene: &Scene, component: Option<usize>, rim: &super::features::Circle) -> Option<bool> {
    let part = scene.parts.iter().find(|part| {
        part.step.is_some() && part.instances.as_ref().and_then(|i| i.components.first().copied()) == component
    })?;
    let p = part.step.as_ref()?;
    let center = sub(rim.center, shift(scene, component));
    let axis = unit(rim.normal())?;
    let near = rim.radius * 1e-3;
    p.geometry.cylinders.iter().find(|c| {
        let away = sub(center, p.point(c.face.origin));
        (c.radius - rim.radius).abs() <= near
            && unit(p.vector(c.face.axis)).is_some_and(|a| length(cross(a, axis)) < 1e-3)
            && length(sub(away, mul(axis, dot(away, axis)))) <= near
    }).map(|c| c.outward)
}

#[cfg(test)]
mod tests {
    use super::*;
    use triangulate::triangulate::{triangulate_step, triangulate_step_with_geometry};

    #[test]
    fn finite_source_plane_excludes_hole_exterior_wrong_normal_and_other_depth() {
        // The supplied STEP has an annular face centered at (37.5,22.5,28.)
        // with SURFACE_CURVE-wrapped CIRCLE edges at radii 5 and 12.
        let file = include_bytes!("../../../../sample.step");
        let plain = triangulate_step(file);
        assert!(plain.mesh.bodies.iter().all(|b| b.analytic.is_none()));
        let mesh = triangulate_step_with_geometry(file).mesh;
        assert_eq!(mesh.triangles.len(), plain.mesh.triangles.len());
        let p = mesh.bodies[0].analytic.as_ref().unwrap();
        assert_eq!(p.geometry.cylinders.len(), 2);
        let z = [0., 0., 1.];
        let query = |x, h, n| matched_plane(p, [x, 22.5, h], n, 1e-5).map(|m| m.0);
        let face = query(45., 28.000001, [0., 0.0001, 1.]).unwrap();
        assert_eq!(face.normal, z);
        assert_eq!(face.offset, 28.);
        assert_eq!(query(45., 28., mul(z, -1.)), Some(face.flipped()));
        // Picks at either trim must fall back, even with a matching normal.
        assert!(query(42.5, 28., z).is_none());
        assert!(query(49.5, 28., z).is_none());
        assert!(query(37.5, 28., z).is_none());
        assert!(query(50., 28., z).is_none());
        assert!(query(45., 28., [1., 0., 0.]).is_none());
        assert!(query(45., 27.99, z).is_none());

        // Simulate overlapping source faces in one placement without a GPU scene.
        let g = &p.geometry;
        let mut duplicate = (**p).clone();
        duplicate.geometry = std::sync::Arc::new(Geometry {
            lines: g.lines.clone(),
            arcs: g.arcs.clone(),
            boundaries: g.boundaries.clone(),
            planes: g
                .planes
                .iter()
                .chain(&g.planes)
                .map(|f| triangulate::analytic::Face {
                    origin: f.origin,
                    axis: f.axis,
                    edges: f.edges.clone(),
                    bounds: f.bounds,
                })
                .collect(),
            ..Geometry::default()
        });
        assert!(matched_plane(&duplicate, [45., 22.5, 28.], z, 1e-5).is_none());
    }

    #[test]
    fn sample_plane_metrics_use_source_annulus_and_bounded_contours() {
        let mesh = triangulate_step_with_geometry(include_bytes!("../../../../sample.step")).mesh;
        let p = mesh.bodies[0].analytic.as_ref().unwrap();
        let check = |point, normal, area: f64, perimeter: f64| {
            let (_, face) = matched_plane(p, point, normal, 1e-5).unwrap();
            let (a, l) = trim_metrics(&p.geometry, face, |v| p.vector(v)).unwrap();
            assert!((a - area).abs() < 1e-9);
            assert!((l - perimeter).abs() < 1e-9);
        };
        let z = [0., 0., 1.];
        check([45., 22.5, 28.], z, 119. * TAU / 2., 17. * TAU);
        check([5., 5., 12.], z, 75. * 45. - 72. * TAU, 240. + 12. * TAU);
        check([0., 20., 5.], [-1., 0., 0.], 45. * 12., 114.);
    }

    #[test]
    fn reversed_quarter_arc_is_integrated_not_faceted() {
        let span = Span {
            first: 0,
            last: 1,
            segments: 1,
        };
        let (o, a, b) = ([0.; 3], [2., 0., 0.], [0., 2., 0.]);
        let mut g = Geometry::default();
        for ends in [[o, b], [o, a]] {
            g.lines.push(triangulate::analytic::Line { span, ends });
        }
        g.arcs.push(ArcEdge {
            span,
            center: o,
            axis: [0., 0., 1.],
            radius: 2.,
            sweep: TAU / 4.,
            ends: [a, b],
        });
        g.boundaries = vec![Edge::Line(0), Edge::Arc(0), Edge::Line(1)];
        let f = Face {
            origin: o,
            axis: [0., 0., 1.],
            edges: 0..3,
            bounds: 1,
        };
        let (area, perimeter) = trim_metrics(&g, &f, |[x, y, z]| [z, x, y]).unwrap();
        assert!((area - TAU / 2.).abs() < 1e-12);
        assert!((perimeter - 4. - TAU / 2.).abs() < 1e-12);
        g.arcs[0].axis = [0., 1., 0.];
        assert!(trim_metrics(&g, &f, |p| p).is_none());
    }

    #[test]
    fn broken_crossing_or_unaccounted_bounds_get_no_metrics() {
        let mut g = Geometry::default();
        let points = [[0.; 3], [3., 2., 0.], [0., 2., 0.], [2., 0., 0.]];
        for i in 0..4 {
            let span = Span {
                first: i as u32,
                last: ((i + 1) % 4) as u32,
                segments: 1,
            };
            g.lines.push(triangulate::analytic::Line {
                span,
                ends: [points[i], points[(i + 1) % 4]],
            });
            g.boundaries.push(Edge::Line(i as u32));
        }
        let mut f = Face {
            origin: [0.; 3],
            axis: [0., 0., 1.],
            edges: 0..4,
            bounds: 1,
        };
        // Unequal lobes: signed area alone would not reject this bow tie.
        assert!(trim_metrics(&g, &f, |p| p).is_none());
        g.lines[0].ends[1] = points[2];
        g.lines[2].ends[0] = points[1];
        assert!(trim_metrics(&g, &f, |p| p).is_some());
        f.bounds = 2;
        assert!(trim_metrics(&g, &f, |p| p).is_none());
        f.bounds = 1;
        g.lines[3].ends[1][0] = 1e-12;
        assert!(trim_metrics(&g, &f, |p| p).is_none());
    }

    #[test]
    fn clone_attribution_is_conservative_on_ambiguous_overlap() {
        let mut marks = Provenance::default();
        let edge = |b| Feature::Line { a: [0.; 3], b };
        let edges = [edge([1., 0., 0.]), edge([0., 1., 0.]), edge([1., 0., 0.])];
        marks.record(0, &edges[0], true);
        marks.record(1, &edges[1], true);
        assert!(marks.contains(&edges, &edges[0].clone()));
        marks.record(2, &edges[2], false);
        assert!(!marks.contains(&edges, &edges[0]));
        assert!(marks.contains(&edges, &edges[1]));
    }
}
