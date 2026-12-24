//! Deterministic samples of assembled meshes in world/model units. Neither the
//! minimum normal chord nor the maximum point-to-mesh distance is an extremum
//! guarantee. Topology checks cannot rule out geometric self-intersections.
use super::{
    analysis::Study,
    geometry::Triangle,
    spatial::Bvh,
    vec3::{add, cross, dot, length, mul, sub, P},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};

#[derive(Default)]
pub(super) struct Cache {
    nodes: OnceLock<Vec<Node>>,
    signs: OnceLock<Vec<OnceLock<f64>>>,
}

const MAX_SAMPLES: usize = 4096;
// A BVH can still visit every triangle in a pathological mesh. Reduce the
// sample count for large individual meshes; also cap aggregate candidate work
// for assemblies with overlapping bounds. Never return a partial nearest hit.
const WORK: usize = 256_000_000;
const LIMIT: &str = "Too many overlapping surfaces to sample. Select a smaller assembly.";
const NOT_CLOSED: &str =
    "Wall thickness needs a single closed, consistently wound shell per body. Check Mesh Health.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Thickness,
    ToReference,
    FromReference,
}

impl Direction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Thickness => "Sampled normal thickness",
            Self::ToReference => "Current to reference",
            Self::FromReference => "Reference to current",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub direction: Direction,
    pub point: P,
    pub other: P,
    pub value: f64,
    /// Source Study body index, component ID (if assigned), and face within body.
    pub body: usize,
    pub component: Option<usize>,
    pub triangle: usize,
    /// Destination Study indices. Thickness always stays on the source body.
    pub other_body: usize,
    pub other_component: Option<usize>,
    pub other_triangle: usize,
}

/// Unweighted statistics of the accepted samples, not integrals over area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub direction: Direction,
    pub count: usize,
    /// Attempted samples discarded (e.g. grazing or ambiguous hits).
    pub skipped: usize,
    /// Source bodies with no accepted samples, including rejected bodies.
    pub omitted_bodies: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub rms: f64,
    pub p95: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// At most 4096 entries total, grouped in the same order as stats.
    pub samples: Vec<Sample>,
    /// One thickness row, or current → reference then reference → current.
    pub stats: Vec<Stats>,
    /// Bodies excluded by topology/volume checks (thickness only).
    pub rejected_bodies: usize,
}

fn check(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Relaxed) {
        Err("Sampling cancelled.".into())
    } else {
        Ok(())
    }
}

fn validate(study: &Study) -> Result<(), String> {
    if study.bodies.is_empty()
        || study.bodies.len() != study.trees.len()
        || study.bodies.iter().any(|b| b.triangles.is_empty())
    {
        return Err("Missing mesh or surface index for sampling.".into());
    }
    Ok(())
}

pub fn thickness(study: &Study, stop: &AtomicBool) -> Result<Report, String> {
    check(stop)?;
    validate(study)?;
    let mut report = Report::default();
    pass(&mut report, study, None, Direction::Thickness, stop)?;
    Ok(report)
}

/// Both inputs must already use the same assembled frame and units. Distances
/// are unsigned; no registration, component pairing or solid inference. Zero-area
/// faces carry no samples but remain potential nearest segments/points in a BVH.
pub fn deviation(study: &Study, other: &Study, stop: &AtomicBool) -> Result<Report, String> {
    check(stop)?;
    validate(study)?;
    validate(other)?;
    let mut report = Report::default();
    pass(
        &mut report,
        study,
        Some(other),
        Direction::ToReference,
        stop,
    )?;
    pass(
        &mut report,
        other,
        Some(study),
        Direction::FromReference,
        stop,
    )?;
    Ok(report)
}

/// Snap a pick to the nearest surface. Do not search for a different eligible
/// body if the picked one is open. This includes a topology check; run off UI.
#[cfg(test)]
pub fn local_thickness(study: &Study, point: P) -> Result<Sample, String> {
    local_thickness_until(study, point, &AtomicBool::new(false))
}

pub(super) fn local_thickness_until(
    study: &Study,
    point: P,
    stop: &AtomicBool,
) -> Result<Sample, String> {
    check(stop)?;
    validate(study)?;
    if !point.iter().all(|x| x.is_finite()) {
        return Err("Invalid thickness pick.".into());
    }
    let hit = Assembly::new(study, stop)?.nearest(point, true, stop)?;
    if !study.health.closed(&study.bodies, hit.body, stop)? {
        return Err(NOT_CLOSED.into());
    }
    let sign = winding(study, hit.body, stop)?;
    let sample = chord(study, hit.body, hit.triangle, hit.point, sign, true, stop);
    check(stop)?;
    sample.ok_or_else(|| "Ambiguous edge or no reliable opposite wall. Pick inside a face.".into())
}

fn area_vector([a, b, c]: Triangle) -> P {
    cross(sub(b, a), sub(c, a))
}

fn normal(t: Triangle) -> Option<P> {
    let v = area_vector(t);
    let scale = length(v).recip();
    (scale.is_finite() && scale > 0.).then(|| mul(v, scale))
}

// A single verified shell may be inside-out. Use signed volume relative to a
// nearby vertex, not the first of two normal rays (which can measure air in a slot).
fn winding(study: &Study, body: usize, stop: &AtomicBool) -> Result<f64, String> {
    check(stop)?;
    let signs = study
        .sampling
        .signs
        .get_or_init(|| (0..study.bodies.len()).map(|_| OnceLock::new()).collect());
    if let Some(&sign) = signs[body].get() {
        return Ok(sign);
    }
    let faces = &study.bodies[body].triangles;
    let origin = faces[0][0];
    let (mut sum, mut magnitude) = (0., 0.);
    for (i, &face) in faces.iter().enumerate() {
        if i % 4096 == 0 {
            check(stop)?;
        }
        let v = dot(sub(face[0], origin), area_vector(face));
        sum += v;
        magnitude += v.abs();
    }
    if !sum.is_finite() || sum.abs() <= 1e-10 * magnitude {
        return Err("Uncertain shell orientation for thickness.".into());
    }
    check(stop)?;
    Ok(*signs[body].get_or_init(|| sum.signum()))
}

// Reject sharp edges at either end. For a single pick allow a flat tessellation
// seam (a common pick at the center of a quad). Never scan the body per ray in
// a batch: just discard edge hits there, even if they might have been flat.
fn unambiguous(
    faces: &[Triangle],
    t: Triangle,
    n: P,
    p: P,
    eps: f64,
    local: bool,
    stop: &AtomicBool,
) -> bool {
    for i in 0..3 {
        let (a, b) = (t[i], t[(i + 1) % 3]);
        let edge = sub(b, a);
        let side = dot(cross(edge, sub(p, a)), n) / length(edge);
        if side > eps {
            continue;
        }
        if !local || !side.is_finite() || side < -eps {
            return false;
        }
        let at_a = length(sub(p, a)) <= eps;
        let at_b = length(sub(p, b)) <= eps;
        for (j, &f) in faces.iter().enumerate() {
            if j % 4096 == 0 && stop.load(Ordering::Relaxed) {
                return false;
            }
            if (at_b || f.contains(&a))
                && (at_a || f.contains(&b))
                && normal(f).is_none_or(|m| dot(n, m) < 1. - 1e-10)
            {
                return false;
            }
        }
    }
    true
}

fn chord(
    study: &Study,
    body: usize,
    triangle: usize,
    point: P,
    sign: f64,
    local: bool,
    stop: &AtomicBool,
) -> Option<Sample> {
    let faces = &study.bodies[body].triangles;
    let tree = &study.trees[body];
    let [lo, hi] = tree.bounds();
    let scale = lo
        .iter()
        .chain(hi.iter())
        .map(|x| x.abs())
        .fold(0., f64::max);
    let eps = 1e-10 * length(sub(hi, lo)) + 32. * f64::EPSILON * scale;
    let n = normal(faces[triangle])?;
    if !unambiguous(faces, faces[triangle], n, point, eps, local, stop) {
        return None;
    }
    let inward = mul(n, -sign);
    // Stop at the first surface, even if it invalidates this chord. Advancing
    // through an ambiguous hit could measure across a void or a very thin wall.
    let (other_triangle, value) = tree.ray_until(faces, point, inward, 0., Some(triangle), stop)?;
    let m = normal(faces[other_triangle])?;
    if value <= eps || !value.is_finite() || dot(n, m) > -0.25 {
        return None;
    }
    let other = add(point, mul(inward, value));
    if !unambiguous(faces, faces[other_triangle], m, other, eps, local, stop) {
        return None;
    }
    let component = study.bodies[body].component;
    Some(Sample {
        direction: Direction::Thickness,
        point,
        other,
        value,
        body,
        component,
        triangle,
        other_body: body,
        other_component: component,
        other_triangle,
    })
}

// Radical inverses in distinct bases decorrelate area-stratum jitter and the
// two coordinates within each triangle. Start at one to avoid boundary points.
fn radical(mut i: usize, base: usize) -> f64 {
    let mut x = 0.;
    let mut place = 1.;
    while i != 0 {
        place /= base as f64;
        x += (i % base) as f64 * place;
        i /= base;
    }
    x
}

fn interior([a, b, c]: Triangle, i: usize) -> P {
    let u = radical(i, 3).sqrt();
    let v = radical(i, 5);
    add(a, add(mul(sub(b, a), u * (1. - v)), mul(sub(c, a), u * v)))
}

// One point per equal-area stratum. Linear scan, no list of all sample pairs.
fn strata(weights: &[f64], count: usize, offset: usize) -> Vec<usize> {
    let total = weights.iter().sum::<f64>();
    if total <= 0. || !total.is_finite() {
        return Vec::new();
    }
    let mut ids = Vec::with_capacity(count);
    let mut cumulative = 0.;
    let mut next = 0;
    for j in 0..count {
        let fraction = (j as f64 + radical(offset + j + 1, 2)) / count as f64;
        while next < weights.len() && cumulative / total <= fraction {
            cumulative += weights[next];
            next += 1;
        }
        ids.push(next - 1);
    }
    ids
}

fn pass(
    report: &mut Report,
    study: &Study,
    target: Option<&Study>,
    direction: Direction,
    stop: &AtomicBool,
) -> Result<(), String> {
    check(stop)?;
    let mut index = target.map(|s| Assembly::new(s, stop)).transpose()?;
    let closed = if target.is_none() {
        let valid = &study.health.report(&study.bodies, stop)?.closed;
        report.rejected_bodies = valid.iter().filter(|&&ok| !ok).count();
        if report.rejected_bodies == valid.len() {
            return Err(NOT_CLOSED.into());
        }
        Some(valid)
    } else {
        None
    };
    let largest = target
        .unwrap_or(study)
        .bodies
        .iter()
        .map(|b| b.triangles.len())
        .max()
        .unwrap_or(1);
    let limit = if target.is_some() {
        MAX_SAMPLES / 2
    } else {
        MAX_SAMPLES
    };
    let budget = limit.min(WORK / 2 / largest);
    let mut areas = vec![0.; study.bodies.len()];
    let mut weights = Vec::new();
    for (body, b) in study.bodies.iter().enumerate() {
        if closed.is_some_and(|ok| !ok[body]) {
            continue;
        }
        for (i, &t) in b.triangles.iter().enumerate() {
            if i % 4096 == 0 {
                check(stop)?;
            }
            let w = length(area_vector(t));
            areas[body] += w;
            weights.push(w);
        }
    }
    let total = areas.iter().sum::<f64>();
    if !total.is_finite() || total <= 0. {
        return Err("No measurable mesh surface to sample.".into());
    }
    // Reserve one sample for each positive-area body when possible, so a tiny
    // inserted or removed component need not disappear behind a large housing.
    let eligible = areas.iter().filter(|&&a| a > 0.).count();
    let mut counts: Vec<_> = areas
        .iter()
        .map(|&a| usize::from(eligible <= budget && a > 0.))
        .collect();
    for i in strata(&areas, budget - counts.iter().sum::<usize>(), 0) {
        counts[i] += 1;
    }
    let start = report.samples.len();
    let (mut offset, mut attempted, mut covered) = (0, 0, 0);
    for (body, b) in study.bodies.iter().enumerate() {
        if closed.is_some_and(|ok| !ok[body]) {
            continue;
        }
        let faces = &b.triangles;
        let base = offset;
        offset += faces.len();
        if counts[body] == 0 {
            continue;
        }
        let before = report.samples.len();
        let sign = if target.is_none() {
            winding(study, body, stop)?
        } else {
            0.
        };
        for triangle in strata(&weights[base..offset], counts[body], attempted) {
            check(stop)?;
            attempted += 1;
            let point = interior(faces[triangle], attempted);
            if let Some(ref mut lookup) = index {
                let hit = lookup.nearest(point, false, stop)?;
                report.samples.push(Sample {
                    direction,
                    point,
                    other: hit.point,
                    value: hit.distance,
                    body,
                    component: b.component,
                    triangle,
                    other_body: hit.body,
                    other_component: lookup.study.bodies[hit.body].component,
                    other_triangle: hit.triangle,
                });
            } else if let Some(sample) = chord(study, body, triangle, point, sign, false, stop) {
                report.samples.push(sample);
            }
        }
        covered += usize::from(report.samples.len() > before);
    }
    check(stop)?;
    let mut values: Vec<_> = report.samples[start..].iter().map(|s| s.value).collect();
    let count = values.len();
    if count == 0 {
        return Err("No reliable opposite-wall samples. Check Mesh Health.".into());
    }
    values.sort_unstable_by(f64::total_cmp);
    report.stats.push(Stats {
        direction,
        count,
        skipped: attempted - count,
        omitted_bodies: study.bodies.len() - covered,
        min: values[0],
        max: values[count - 1],
        mean: values.iter().sum::<f64>() / count as f64,
        rms: (values.iter().map(|x| x * x / count as f64).sum::<f64>()).sqrt(),
        p95: values[(95 * count).div_ceil(100) - 1],
    });
    Ok(())
}

// Top-level bounds hierarchy over the existing per-body BVHs. Split by median
// center, retaining every body even when bounds overlap or centers coincide.
struct Assembly<'a> {
    study: &'a Study,
    nodes: &'a [Node],
    stack: Vec<(usize, f64)>,
    remaining: usize,
}

struct Node {
    bounds: [P; 2],
    kind: Kind,
}

enum Kind {
    Body(usize),
    Pair([usize; 2]),
}

struct Hit {
    body: usize,
    triangle: usize,
    point: P,
    distance: f64,
}

impl<'a> Assembly<'a> {
    fn new(study: &'a Study, stop: &AtomicBool) -> Result<Self, String> {
        check(stop)?;
        let nodes = match study.sampling.nodes.get() {
            Some(nodes) => nodes,
            None => {
                let mut nodes = Vec::with_capacity(2 * study.bodies.len());
                let mut ids: Vec<_> = (0..study.bodies.len()).collect();
                Self::split(&mut nodes, &study.trees, &mut ids, stop)?;
                study.sampling.nodes.get_or_init(|| nodes)
            }
        };
        Ok(Self {
            study,
            nodes,
            stack: Vec::with_capacity(20),
            remaining: WORK,
        })
    }

    fn split(
        nodes: &mut Vec<Node>,
        trees: &[Bvh],
        ids: &mut [usize],
        stop: &AtomicBool,
    ) -> Result<usize, String> {
        check(stop)?;
        let node = if ids.len() == 1 {
            Node {
                bounds: trees[ids[0]].bounds(),
                kind: Kind::Body(ids[0]),
            }
        } else {
            let center = |i: usize| {
                let [lo, hi] = trees[i].bounds();
                add(lo, hi)
            };
            let mut low = center(ids[0]);
            let mut high = low;
            for &id in ids.iter() {
                let c = center(id);
                for k in 0..3 {
                    low[k] = low[k].min(c[k]);
                    high[k] = high[k].max(c[k]);
                }
            }
            let span = sub(high, low);
            let axis = (0..3)
                .max_by(|&i, &j| span[i].total_cmp(&span[j]))
                .unwrap_or(0);
            let mid = ids.len() / 2;
            ids.select_nth_unstable_by(mid, |&i, &j| {
                center(i)[axis].total_cmp(&center(j)[axis]).then(i.cmp(&j))
            });
            let (a, b) = ids.split_at_mut(mid);
            let children = [
                Self::split(nodes, trees, a, stop)?,
                Self::split(nodes, trees, b, stop)?,
            ];
            let [[a, b], [c, d]] = children.map(|i| nodes[i].bounds);
            let bounds = [
                [0, 1, 2].map(|k| a[k].min(c[k])),
                [0, 1, 2].map(|k| b[k].max(d[k])),
            ];
            Node {
                bounds,
                kind: Kind::Pair(children),
            }
        };
        nodes.push(node);
        Ok(nodes.len() - 1)
    }

    fn nearest(&mut self, p: P, unique: bool, stop: &AtomicBool) -> Result<Hit, String> {
        let nodes = self.nodes;
        let gap = |id: usize| {
            let [lo, hi] = nodes[id].bounds;
            length([0, 1, 2].map(|k| (lo[k] - p[k]).max(p[k] - hi[k]).max(0.)))
        };
        let stack = &mut self.stack;
        stack.clear();
        stack.push((nodes.len() - 1, 0.));
        let mut best = None;
        let mut first = f64::INFINITY;
        let mut second = f64::INFINITY;
        let eps = 32. * f64::EPSILON;
        let tol = if unique { length(p) * eps } else { 0. };
        while let Some((id, lower)) = stack.pop() {
            check(stop)?;
            self.remaining = self.remaining.checked_sub(16).ok_or(LIMIT)?;
            if lower > first * (1. + eps) + tol {
                continue;
            }
            match nodes[id].kind {
                Kind::Pair(children) => {
                    let mut next = children.map(|i| (i, gap(i)));
                    if next[0].1 < next[1].1 {
                        next.swap(0, 1);
                    }
                    stack.extend_from_slice(&next);
                }
                Kind::Body(body) => {
                    let faces = &self.study.bodies[body].triangles;
                    self.remaining = self
                        .remaining
                        .checked_sub(faces.len().max(1024))
                        .ok_or(LIMIT)?;
                    let hit = self.study.trees[body].nearest_until(faces, p, stop);
                    check(stop)?;
                    let (triangle, point, distance) =
                        hit.ok_or("Could not resolve nearest mesh surface.")?;
                    if distance < first {
                        second = first;
                        first = distance;
                        best = Some(Hit {
                            body,
                            triangle,
                            point,
                            distance,
                        });
                        if !unique && first == 0. {
                            break;
                        }
                    } else {
                        second = second.min(distance);
                    }
                }
            }
        }
        if unique && second <= first * (1. + eps) + tol {
            return Err("Ambiguous thickness pick on multiple bodies.".into());
        }
        best.ok_or_else(|| "No nearest mesh surface.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::geometry::Body;
    use super::*;

    fn build(bodies: Vec<Body>) -> Study {
        Study::build(bodies, &AtomicBool::new(false)).unwrap()
    }

    fn plate() -> Body {
        let corners = [0, 1, 2, 3, 4, 5, 6, 7].map(|i| {
            [
                if i & 1 == 0 { 0. } else { 4. },
                if i & 2 == 0 { 0. } else { 2. },
                if i & 4 == 0 { 0. } else { 0.25 },
            ]
        });
        let mut triangles = Vec::new();
        for [a, b, c, d] in [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ] {
            triangles.push([a, b, c].map(|i| corners[i]));
            triangles.push([a, c, d].map(|i| corners[i]));
        }
        Body {
            component: Some(12),
            triangles,
        }
    }

    fn patch(id: usize, z: f64, size: f64) -> Body {
        Body {
            component: Some(id),
            triangles: vec![[[0., 0., z], [size, 0., z], [0., size, z]]],
        }
    }

    #[test]
    fn thickness_keeps_to_one_shell_and_handles_flat_seams_and_reversed_faces() {
        let stop = AtomicBool::new(false);
        for reversed in [false, true] {
            let mut body = plate();
            if reversed {
                for t in &mut body.triangles {
                    t.swap(1, 2);
                }
            }
            let s = build(vec![patch(7, 0.125, 5.), body]);
            let r = thickness(&s, &stop).unwrap();
            assert_eq!(r.rejected_bodies, 1);
            assert_eq!(r.stats[0].omitted_bodies, 1);
            assert!((r.stats[0].min - 0.25).abs() < 1e-12);
            assert!((r.stats[0].max - 4.).abs() < 1e-12);
            assert!(r.samples.len() <= MAX_SAMPLES);
            assert!(r
                .samples
                .iter()
                .all(|x| x.body == 1 && x.other_body == 1 && x.triangle != x.other_triangle));
            let pick = local_thickness(&s, [2., 1., 0.]).unwrap();
            assert_eq!(pick.other, [2., 1., 0.25]);
            assert_eq!(pick.component, Some(12));
            assert!(local_thickness(&s, [0., 1., 0.]).is_err());
            assert!(local_thickness(&s, [2., 1., 0.125]).is_err());
        }
    }

    #[test]
    fn local_cancel_before_and_after_cache_fill_never_publishes_a_partial_hit() {
        let study = build(vec![plate(), patch(1, 10., 4.)]);
        let stop = AtomicBool::new(true);
        let pick = || local_thickness_until(&study, [2., 1., 0.], &stop);
        assert_eq!(pick().unwrap_err(), "Sampling cancelled.");
        assert!(study.sampling.nodes.get().is_none());
        stop.store(false, Ordering::Relaxed);
        let sample = pick().unwrap();
        let nodes = study.sampling.nodes.get().unwrap().as_ptr();
        assert!(study.sampling.signs.get().unwrap()[0].get().is_some());
        stop.store(true, Ordering::Relaxed);
        assert_eq!(pick().unwrap_err(), "Sampling cancelled.");
        stop.store(false, Ordering::Relaxed);
        assert_eq!(sample, pick().unwrap());
        assert_eq!(nodes, study.sampling.nodes.get().unwrap().as_ptr());
    }

    #[test]
    fn open_inconsistent_and_ambiguous_picks_are_not_wall_measurements() {
        let stop = AtomicBool::new(false);
        let mut flipped = plate();
        flipped.triangles[0].swap(1, 2);
        assert!(thickness(&build(vec![flipped]), &stop).is_err());
        assert!(thickness(&build(vec![patch(0, 0., 1.)]), &stop).is_err());
        let mut copy = plate();
        copy.component = Some(13);
        let both = build(vec![plate(), copy]);
        assert!(local_thickness(&both, [2., 1., 0.]).is_err());
        assert!(local_thickness(&both, [f64::NAN; 3]).is_err());
    }

    #[test]
    fn directed_deviation_keeps_witnesses_and_a_tiny_extra_component() {
        let stop = AtomicBool::new(false);
        let a = build(vec![patch(1, 0., 4.)]);
        let b = build(vec![patch(2, 5., 1e-5), patch(3, 1.25, 4.)]);
        let r = deviation(&a, &b, &stop).unwrap();
        assert_eq!(r, deviation(&a, &b, &stop).unwrap());
        assert_eq!(r.samples.len(), MAX_SAMPLES);
        assert_eq!(r.stats[0].direction, Direction::ToReference);
        assert_eq!(r.stats[1].direction, Direction::FromReference);
        assert!((r.stats[0].rms - 1.25).abs() < 1e-12);
        assert!((r.stats[1].max - 5.).abs() < 1e-12);
        for x in &r.samples {
            assert!((length(sub(x.point, x.other)) - x.value).abs() < 1e-12);
            if x.direction == Direction::ToReference {
                assert_eq!(x.other_component, Some(3));
                assert_eq!(x.other[2], 1.25);
            } else {
                assert_eq!(x.other_component, Some(1));
                assert_eq!(x.other[2], 0.);
            }
        }
        stop.store(true, Ordering::Relaxed);
        assert!(deviation(&a, &b, &stop).is_err());
        assert!(thickness(&a, &stop).is_err());
    }

    #[test]
    fn assembly_prunes_even_when_the_longest_axis_is_shared() {
        let stop = AtomicBool::new(false);
        let s = build(
            (0..1024)
                .map(|i| patch(i, ((i * 83) % 1024) as f64, 1e5))
                .collect(),
        );
        let mut index = Assembly::new(&s, &stop).unwrap();
        let hit = index.nearest([1., 1., 83.25], false, &stop).unwrap();
        assert_eq!(hit.body, 1);
        assert!(WORK - index.remaining < 10_000);
    }
}
