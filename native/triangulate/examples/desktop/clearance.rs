//! Assembly surface clearance in assembled model units. Even a transverse
//! triangle crossing is not proof of overlapping *solids* on an open mesh.
use super::{
    analysis::Study,
    geometry::Triangle,
    spatial::Bvh,
    vec3::{cross, dot, length, mul, sub, P},
};
use std::{
    cmp::Ordering,
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

// The BVH caps primitive work per query. Also bound scene-wide work,
// charging both input mesh sizes again for each query (including repeats).
const MAX_SWEEP: usize = 8_000_000;
const MAX_QUERIES: usize = 65_536;
const MAX_TRIANGLE_INPUTS: usize = 64_000_000;
const MAX_RESULTS: usize = 512;
const TOO_MUCH: &str =
    "Clearance search limit exceeded. Select a component or pair, or reduce the clearance.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Clear,
    WithinClearance,
    /// Zero separation; tangency, coincident faces and unresolved crossings.
    Contact,
    /// Found a transverse intersection of two triangle interiors.
    Crossing,
    /// Positive surface separation, but a sample may be inside the other body.
    PossibleEnclosure,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Clear => "Above clearance",
            Self::WithinClearance => "Within clearance",
            Self::Contact => "Surface contact",
            Self::Crossing => "Surface crossing",
            Self::PossibleEnclosure => "Possible enclosure",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pair {
    /// Assembly component IDs, not indices into Study. p is on a, q on b.
    pub a: usize,
    pub b: usize,
    pub p: P,
    pub q: P,
    pub distance: f64,
    pub status: Status,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub threshold: f64,
    /// Exact nearest surface pair, even if no pair is within threshold.
    pub nearest: Pair,
    /// Closest 512 flagged pairs: distance <= threshold OR possible enclosure.
    pub pairs: Vec<Pair>,
    pub truncated: bool,
    /// Counts cover the full search, not just the retained rows.
    pub flagged: usize,
    /// Distance <= threshold, including all zero-gap pairs.
    pub within: usize,
    /// Ambiguous zero-gap pairs, excluding confirmed surface crossings.
    pub contacts: usize,
    pub crossings: usize,
    /// May overlap `within`; the surface distance is not penetration depth.
    pub possible_enclosures: usize,
    /// Number of BVH pair queries after broad-phase pruning.
    pub tested: usize,
}

/// Inspect distinct assembly components. Unassigned geometry is not a component.
pub fn inspect(study: &Study, threshold: f64, stop: &AtomicBool) -> Result<Report, String> {
    search(study, None, None, threshold, stop)
}

/// Inspect `component` against all others, or just `other`. The selected
/// component is always the first endpoint, regardless of sweep order.
pub fn inspect_selected(
    study: &Study,
    component: usize,
    other: Option<usize>,
    threshold: f64,
    stop: &AtomicBool,
) -> Result<Report, String> {
    search(study, Some(component), other, threshold, stop)
}

#[derive(Clone, Copy)]
struct Item {
    index: usize,
    id: usize,
    bounds: [P; 2],
}

fn check(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

fn gap(a: Item, b: Item) -> f64 {
    length([0, 1, 2].map(|i| {
        (a.bounds[0][i] - b.bounds[1][i])
            .max(b.bounds[0][i] - a.bounds[1][i])
            .max(0.)
    }))
}

fn order(a: &Pair, b: &Pair) -> Ordering {
    a.distance
        .total_cmp(&b.distance)
        .then_with(|| (a.a, a.b).cmp(&(b.a, b.b)))
}

fn search(
    study: &Study,
    selected: Option<usize>,
    other: Option<usize>,
    threshold: f64,
    stop: &AtomicBool,
) -> Result<Report, String> {
    check(stop)?;
    if !threshold.is_finite() || threshold < 0. {
        return Err("Clearance must be a finite, non-negative distance.".into());
    }
    if study.bodies.len() != study.trees.len() {
        return Err("Missing clearance acceleration data.".into());
    }
    let mut items = Vec::new();
    let mut ids = HashSet::new();
    let mut low = [f64::INFINITY; 3];
    let mut high = [f64::NEG_INFINITY; 3];
    for (index, body) in study.bodies.iter().enumerate() {
        check(stop)?;
        let Some(id) = body.component else { continue };
        if other.is_some() && Some(id) != selected && Some(id) != other {
            continue;
        }
        if !ids.insert(id) {
            return Err("Expected one assembled mesh per component.".into());
        }
        let bounds = study.trees[index].bounds();
        for i in 0..3 {
            let center = (bounds[0][i] + bounds[1][i]) * 0.5;
            low[i] = low[i].min(center);
            high[i] = high[i].max(center);
        }
        items.push(Item { index, id, bounds });
    }
    if items.len() < 2 {
        return Err("Clearance requires two distinct assembly components with triangles.".into());
    }
    let span = sub(high, low);
    let axis = (0usize..3)
        .max_by(|&i, &j| span[i].total_cmp(&span[j]))
        .unwrap_or(0);
    if let Some(id) = selected {
        let index = items
            .iter()
            .position(|x| x.id == id)
            .ok_or("Selected component not found.")?;
        items.swap(0, index);
        let first = items[0];
        // Finite nonnegative distances have the same order as their bits.
        items[1..].sort_by_cached_key(|&item| gap(first, item).to_bits());
    } else {
        items.sort_unstable_by(|a, b| {
            a.bounds[0][axis]
                .total_cmp(&b.bounds[0][axis])
                .then(a.id.cmp(&b.id))
        });
    }

    let mut nearest: Option<Pair> = None;
    let mut pairs = Vec::new();
    let (mut sweep, mut tested, mut inputs) = (0, 0, 0usize);
    let (mut flagged, mut within, mut contacts, mut crossings, mut possible_enclosures) =
        (0, 0, 0, 0, 0);
    let rows = if selected.is_some() {
        1
    } else {
        items.len() - 1
    };
    for i in 0..rows {
        let a = items[i];
        for &b in &items[i + 1..] {
            check(stop)?;
            sweep += 1;
            if sweep > MAX_SWEEP {
                return Err(TOO_MUCH.into());
            }
            // Keep searching beyond the threshold until the *nearest* is
            // certified. Nested boxes always have lower bound zero.
            let radius = nearest.map_or(f64::INFINITY, |p| threshold.max(p.distance));
            let limit = radius * (1. + 16. * f64::EPSILON);
            if selected.is_none() && b.bounds[0][axis] - a.bounds[1][axis] > limit {
                break;
            }
            if gap(a, b) > limit {
                if selected.is_some() {
                    break; // sorted by full box gap
                }
                continue;
            }
            tested += 1;
            inputs += study.bodies[a.index].triangles.len() + study.bodies[b.index].triangles.len();
            if tested > MAX_QUERIES || inputs > MAX_TRIANGLE_INPUTS {
                return Err(TOO_MUCH.into());
            }
            let (left, right) = if selected.is_none() && a.id > b.id {
                (b, a)
            } else {
                (a, b)
            };
            let pair = measure(study, left, right, threshold, stop)?;
            if nearest.is_none_or(|best| order(&pair, &best).is_lt()) {
                nearest = Some(pair);
            }
            match pair.status {
                Status::Clear => continue,
                Status::Contact => contacts += 1,
                Status::Crossing => crossings += 1,
                Status::PossibleEnclosure => possible_enclosures += 1,
                Status::WithinClearance => (),
            }
            flagged += 1;
            within += usize::from(pair.distance <= threshold);
            pairs.push(pair);
            if pairs.len() == 2 * MAX_RESULTS {
                pairs.select_nth_unstable_by(MAX_RESULTS, order);
                pairs.truncate(MAX_RESULTS);
            }
        }
    }
    check(stop)?;
    pairs.sort_unstable_by(order);
    pairs.truncate(MAX_RESULTS);
    Ok(Report {
        threshold,
        nearest: nearest.ok_or("No component pairs to measure.")?,
        truncated: flagged > pairs.len(),
        pairs,
        flagged,
        within,
        contacts,
        crossings,
        possible_enclosures,
        tested,
    })
}

fn measure(
    study: &Study,
    a: Item,
    b: Item,
    threshold: f64,
    stop: &AtomicBool,
) -> Result<Pair, String> {
    let (ta, tb) = (&study.trees[a.index], &study.trees[b.index]);
    let (ma, mb) = (
        &study.bodies[a.index].triangles,
        &study.bodies[b.index].triangles,
    );
    let (p, q, distance) = ta
        .closest_pair(ma, tb, mb, stop)?
        .ok_or("No surface pair found.")?;
    if !distance.is_finite() || distance < 0. || !p.iter().chain(&q).all(|x| x.is_finite()) {
        return Err("Invalid surface distance.".into());
    }
    check(stop)?;
    let status = if distance == 0. {
        // On small meshes check alternate witnesses too: the BVH may have
        // stopped at an edge contact even when a different face crosses.
        let crosses = if ma.len().saturating_mul(mb.len()) <= 256 {
            ma.iter().any(|x| mb.iter().any(|y| proper_crossing(x, y)))
        } else {
            let nearest = |tree: &Bvh, mesh: &[Triangle], point| {
                if mesh.len() < 1024 {
                    tree.nearest(mesh, point)
                } else {
                    tree.nearest_until(mesh, point, stop)
                }
            };
            let witnesses = nearest(ta, ma, p).zip(nearest(tb, mb, q));
            check(stop)?;
            witnesses.is_some_and(|((i, _, _), (j, _, _))| proper_crossing(&ma[i], &mb[j]))
        };
        if crosses {
            Status::Crossing
        } else {
            Status::Contact
        }
    } else if (contains(a, b) && possibly_inside(ta, ma, q, stop)?)
        || (contains(b, a) && possibly_inside(tb, mb, p, stop)?)
    {
        Status::PossibleEnclosure
    } else if distance <= threshold {
        Status::WithinClearance
    } else {
        Status::Clear
    };
    Ok(Pair {
        a: a.id,
        b: b.id,
        p,
        q,
        distance,
        status,
    })
}

/// Strict separating-axis test for two nondegenerate triangles. Their face
/// normals and all nonparallel edge cross products are the candidate axes.
/// A shared edge, vertex or plane alone must never pass the strict test.
fn proper_crossing(a: &Triangle, b: &Triangle) -> bool {
    let edges = |t: &Triangle| [sub(t[1], t[0]), sub(t[2], t[1]), sub(t[0], t[2])];
    let (ea, eb) = (edges(a), edges(b));
    let scale = ea.iter().chain(&eb).map(|&e| length(e)).fold(0., f64::max);
    let tol = scale * 1e-10;
    let (na, nb) = (cross(ea[0], ea[1]), cross(eb[0], eb[1]));
    if length(na) <= tol * scale || length(nb) <= tol * scale {
        return false;
    }
    let overlaps = |axis: P| {
        let project = |t: &Triangle| {
            let [x, y, z] = t.map(|v| dot(sub(v, a[0]), axis));
            (x.min(y).min(z), x.max(y).max(z))
        };
        let ((lo, hi), (other_lo, other_hi)) = (project(a), project(b));
        let margin = tol * length(axis);
        hi > other_lo + margin && other_hi > lo + margin
    };
    overlaps(na)
        && overlaps(nb)
        && ea.iter().all(|&u| {
            eb.iter().all(|&v| {
                let axis = cross(u, v);
                axis == [0.; 3] || overlaps(axis)
            })
        })
}

fn contains(outer: Item, inner: Item) -> bool {
    (0..3)
        .all(|i| outer.bounds[0][i] < inner.bounds[0][i] && inner.bounds[1][i] < outer.bounds[1][i])
}

/// Only a warning: one surface sample, no assumptions about winding, mesh
/// closure or connectedness. Require odd parity along six oblique rays, not
/// just a first hit (e.g. a component in the void of a hollow housing).
fn possibly_inside(
    tree: &Bvh,
    mesh: &[Triangle],
    point: P,
    stop: &AtomicBool,
) -> Result<bool, String> {
    if mesh.len() < 4 {
        return Ok(false);
    }
    let [lo, hi] = tree.bounds();
    let step = length(sub(hi, lo)) * (64. * f64::EPSILON);
    for axis in [[2., 3., 6.], [6., 2., -3.], [-3., 6., 2.]] {
        for sign in [-1., 1.] {
            let dir = mul(axis, sign / 7.);
            let (mut min, mut ignore, mut hits) = (0., None, 0);
            loop {
                check(stop)?;
                let hit = if mesh.len() < 1024 {
                    tree.ray(mesh, point, dir, min, ignore)
                } else {
                    tree.ray_until(mesh, point, dir, min, ignore, stop)
                };
                check(stop)?;
                let Some((index, distance)) = hit else {
                    break;
                };
                hits += 1;
                if hits >= 16 || !distance.is_finite() || distance < min {
                    return Ok(false); // inconclusive; never infer a solid
                }
                min = distance + step;
                ignore = Some(index);
            }
            if hits % 2 == 0 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::super::geometry::Body;
    use super::*;

    fn study(bodies: Vec<Body>) -> Study {
        Study::build(bodies, &AtomicBool::new(false)).unwrap()
    }

    fn body(id: usize, triangles: Vec<Triangle>) -> Body {
        Body {
            component: Some(id),
            triangles,
        }
    }

    fn plate(id: usize, z: f64) -> Body {
        body(id, vec![[[0., 0., z], [2., 0., z], [0., 2., z]]])
    }

    #[test]
    fn nearest_outside_threshold_and_scoped_queries_use_component_ids() {
        let s = study(vec![
            plate(90, 0.),
            plate(2, 4.),
            plate(12, 5.),
            plate(30, 100.),
        ]);
        let stop = AtomicBool::new(false);
        let r = inspect(&s, 0.5, &stop).unwrap();
        assert!(r.pairs.is_empty() && r.tested < 6);
        assert_eq!(r.nearest.status, Status::Clear);
        assert_eq!((r.nearest.a, r.nearest.b, r.nearest.distance), (2, 12, 1.));
        assert_eq!((r.nearest.p[2], r.nearest.q[2]), (4., 5.));
        let r = inspect_selected(&s, 90, None, 4., &stop).unwrap();
        assert_eq!((r.within, r.pairs.len()), (1, 1));
        assert_eq!((r.nearest.a, r.nearest.b), (90, 2));
        assert_eq!(r.nearest.status, Status::WithinClearance);
        let r = inspect_selected(&s, 30, Some(90), 0., &stop).unwrap();
        assert_eq!(r.tested, 1);
        assert_eq!(
            (r.nearest.p[2], r.nearest.q[2], r.nearest.distance),
            (100., 0., 100.)
        );
    }

    #[test]
    fn overlapping_boxes_are_not_surface_contact() {
        let b = body(1, vec![[[1.5, 1.5, 0.], [3., 1.5, 0.], [1.5, 3., 0.]]]);
        let s = study(vec![plate(0, 0.), b]);
        let r = inspect(&s, 0.5, &AtomicBool::new(false)).unwrap();
        assert_eq!(r.within, 0);
        assert!((r.nearest.distance - 0.5f64.sqrt()).abs() < 1e-12);
        assert!((length(sub(r.nearest.p, r.nearest.q)) - r.nearest.distance).abs() < 1e-12);
    }

    #[test]
    fn distinguishes_transverse_crossing_from_coplanar_or_vertex_contact() {
        let stop = AtomicBool::new(false);
        let crossing = body(
            2,
            vec![[[0.5, 0.25, -1.], [0.5, 1.25, -1.], [0.5, 0.75, 1.]]],
        );
        let s = study(vec![plate(0, 0.), plate(1, 0.), crossing]);
        let r = inspect(&s, 0., &stop).unwrap();
        assert_eq!((r.within, r.contacts, r.crossings), (3, 1, 2));
        assert_eq!(r.pairs[0].status, Status::Contact);
        let tip = body(1, vec![[[0.5, 0.5, 0.], [0., 0., 1.], [1., 0., 1.]]]);
        let s = study(vec![plate(0, 0.), tip]);
        assert_eq!(
            inspect(&s, 0., &stop).unwrap().nearest.status,
            Status::Contact
        );
    }

    fn cube(radius: f64) -> Vec<Triangle> {
        let mut faces = Vec::new();
        for axis in 0..3 {
            for side in [-radius, radius] {
                let corner = |x, y| {
                    let mut p = [side; 3];
                    p[(axis + 1) % 3] = x;
                    p[(axis + 2) % 3] = y;
                    p
                };
                let (a, c) = (corner(-radius, -radius), corner(radius, radius));
                faces.push([a, corner(radius, -radius), c]);
                faces.push([a, c, corner(-radius, radius)]);
            }
        }
        faces
    }

    #[test]
    fn warns_for_nested_surfaces_outside_threshold_but_not_a_hollow_cavity() {
        let stop = AtomicBool::new(false);
        let s = study(vec![body(0, cube(4.)), body(1, cube(1.))]);
        let r = inspect(&s, 0., &stop).unwrap();
        assert_eq!((r.within, r.possible_enclosures, r.pairs.len()), (0, 1, 1));
        assert_eq!(r.nearest.status, Status::PossibleEnclosure);
        assert_eq!(r.nearest.distance, 3.);
        let mut shell = cube(4.);
        shell.extend(cube(2.));
        let s = study(vec![body(0, shell), body(1, cube(1.))]);
        assert!(inspect(&s, 0., &stop).unwrap().pairs.is_empty());
    }

    #[test]
    fn bounded_rows_preserve_counts_and_late_near_pairs() {
        let s = study((0..48).map(|i| plate(i, i as f64)).collect());
        let r = inspect(&s, 100., &AtomicBool::new(false)).unwrap();
        assert!(r.truncated);
        assert_eq!(r.within, 48 * 47 / 2);
        assert_eq!(r.pairs.len(), MAX_RESULTS);
        assert_eq!(r.pairs[0], r.nearest);
        assert!(r.pairs.windows(2).all(|p| !order(&p[0], &p[1]).is_gt()));
        assert!(r.pairs.iter().any(|p| (p.a, p.b) == (46, 47)));
    }

    #[test]
    fn rejects_invalid_inputs_and_cancellation() {
        let s = study(vec![plate(1, 0.), plate(2, 1.)]);
        let stop = AtomicBool::new(false);
        for threshold in [-1., f64::NAN, f64::INFINITY] {
            assert!(inspect(&s, threshold, &stop).is_err());
        }
        assert!(inspect_selected(&s, 1, Some(1), 1., &stop).is_err());
        assert!(inspect_selected(&s, 3, None, 1., &stop).is_err());
        assert!(inspect(&s, 1., &AtomicBool::new(true)).is_err());
        let mut anonymous = plate(0, 0.);
        anonymous.component = None;
        assert!(inspect(&study(vec![anonymous, plate(1, 0.)]), 1., &stop).is_err());
    }
}
