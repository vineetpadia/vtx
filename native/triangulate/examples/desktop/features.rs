//! Lazy feature recognition. Opening a model retains no second CPU mesh.
//! Readback, welding and fitting happen on a cancellable worker, once requested.
use super::{
    camera::Camera,
    explode::PlacementBatch,
    model::Scene,
    readback::{read_buffer, read_mesh},
    step_geometry::{Matcher, Provenance},
    vec3::{add, cross, dot, length, mul, sub, unit, P},
};
use crate::three_mf::Instance;
use nalgebra_glm as glm;
use std::{
    collections::{HashMap, VecDeque},
    convert::TryInto,
    f64::consts::{PI, TAU},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
};
fn f32p(a: P) -> [f32; 3] {
    a.map(|v| v as f32)
}
fn f64p(a: [f32; 3]) -> P {
    a.map(f64::from)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Circle {
    pub center: P,
    pub u: P,
    pub v: P,
    pub radius: f64,
    pub start: f64,
    pub sweep: f64,
    pub deviation: f64,
    pub samples: usize,
    /// Direct DXF primitive. For STEP use Index::is_step (also covers lines).
    pub exact: bool,
    pub step: f64,
}
impl Circle {
    pub fn normal(&self) -> P {
        cross(self.u, self.v)
    }
    pub fn at(&self, t: f64) -> P {
        add(
            self.center,
            mul(add(mul(self.u, t.cos()), mul(self.v, t.sin())), self.radius),
        )
    }
    pub fn polyline(&self) -> Vec<P> {
        let n = (self.sweep.abs() / TAU * 128.).ceil().max(16.) as usize;
        (0..=n)
            .map(|i| self.at(self.start + self.sweep * i as f64 / n as f64))
            .collect()
    }
    fn full(&self) -> bool {
        self.sweep.abs() > TAU - 0.02
    }
    fn fit_distance(&self, p: P) -> f64 {
        let d = sub(p, self.center);
        (dot(d, self.normal()).powi(2)
            + (dot(d, self.u).hypot(dot(d, self.v)) - self.radius).powi(2))
        .sqrt()
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Feature {
    Circle(Circle),
    Cylinder { rim: Circle, height: f64 },
    Line { a: P, b: P },
    Curve { points: Vec<P> },
}
impl Feature {
    pub fn circle(&self) -> Option<&Circle> {
        match self {
            Self::Circle(c) | Self::Cylinder { rim: c, .. } => Some(c),
            _ => None,
        }
    }
    pub fn length(&self) -> f64 {
        match self {
            Self::Circle(c) => c.radius * c.sweep.abs(),
            Self::Cylinder { height, .. } => height.abs(),
            Self::Line { a, b } => length(sub(*a, *b)),
            Self::Curve { points } => points.windows(2).map(|w| length(sub(w[1], w[0]))).sum(),
        }
    }
    pub fn paths(&self) -> Vec<Vec<P>> {
        match self {
            Self::Circle(c) => vec![c.polyline()],
            Self::Line { a, b } => vec![vec![*a, *b]],
            Self::Curve { points } => vec![points.clone()],
            Self::Cylinder { rim, height } => {
                let mut other = rim.clone();
                other.center = add(rim.center, mul(rim.normal(), *height));
                vec![rim.polyline(), other.polyline()]
            }
        }
    }
    // Snap scans the whole index. At most three anchors, no allocation per edge.
    fn anchors(&self) -> impl ExactSizeIterator<Item = (P, &'static str)> {
        let mut anchors = [([0.; 3], "Endpoint"); 3];
        let count = match self {
            Self::Circle(c) => {
                anchors[0] = (c.center, "Center");
                if c.full() {
                    1
                } else {
                    anchors[1].0 = c.at(c.start);
                    anchors[2].0 = c.at(c.start + c.sweep);
                    3
                }
            }
            Self::Cylinder { rim, height } => {
                anchors[0] = (rim.center, "Center");
                anchors[1] = (add(rim.center, mul(rim.normal(), *height)), "Center");
                2
            }
            Self::Line { a, b } => {
                anchors[0].0 = *a;
                anchors[1].0 = *b;
                anchors[2] = (mul(add(*a, *b), 0.5), "Midpoint");
                3
            }
            Self::Curve { points }
                if points.len() < 2 || length(sub(points[0], *points.last().unwrap())) < 1e-10 =>
            {
                0
            }
            Self::Curve { points } => {
                let mut midpoint = points[0];
                let mut remaining = self.length() * 0.5;
                for pair in points.windows(2) {
                    let l = length(sub(pair[1], pair[0]));
                    if remaining <= l {
                        midpoint = add(
                            pair[0],
                            mul(sub(pair[1], pair[0]), remaining / l.max(1e-30)),
                        );
                        break;
                    }
                    remaining -= l;
                }
                anchors[0].0 = points[0];
                anchors[1].0 = *points.last().unwrap();
                anchors[2] = (midpoint, "Midpoint");
                3
            }
        };
        IntoIterator::into_iter(anchors).take(count)
    }
}

// ScreenEdges only uses single paths. Borrow curves from Feature and defer
// tessellation of both cylinder rims (already selectable as separate circles).
enum Paths {
    Single(Vec<P>),
    Curve,
    Wall(OnceLock<Vec<Vec<P>>>),
}
#[derive(Default)]
pub struct Index {
    pub features: Vec<Feature>,
    paths: Vec<Paths>,
    walls: Vec<usize>,
    step: Provenance,
    pub elapsed_ms: f64,
}

/// Planar least-squares fit, with explicit residual and angular support checks.
/// A three-point circumcircle alone is deliberately insufficient evidence.
fn fit_circle(points: &[P], epsilon: f64) -> Option<Circle> {
    fit_circle_min(points, epsilon, PI / 3.)
}
fn fit_circle_min(points: &[P], epsilon: f64, minimum_sweep: f64) -> Option<Circle> {
    if points.len() < 7 {
        return None;
    }
    let origin = mul(
        points.iter().copied().fold([0.; 3], add),
        1. / points.len() as f64,
    );
    let a = *points
        .iter()
        .max_by(|a, b| length(sub(**a, origin)).total_cmp(&length(sub(**b, origin))))?;
    let b = *points
        .iter()
        .max_by(|a0, b0| length(sub(**a0, a)).total_cmp(&length(sub(**b0, a))))?;
    let axis = unit(sub(b, a))?;
    let c = *points.iter().max_by(|a0, b0| {
        length(cross(sub(**a0, a), axis)).total_cmp(&length(cross(sub(**b0, a), axis)))
    })?;
    let n = unit(cross(axis, sub(c, a)))?;
    let u = axis;
    let v = cross(n, u);
    let mut matrix = glm::DMat3::zeros();
    let mut rhs = glm::DVec3::zeros();
    for &p in points {
        let d = sub(p, origin);
        let x = dot(d, u);
        let y = dot(d, v);
        let row = glm::vec3(x, y, 1.);
        matrix += row * row.transpose();
        rhs += row * (x * x + y * y);
    }
    let solution = matrix.lu().solve(&rhs)?;
    let center = add(
        origin,
        add(mul(u, solution.x * 0.5), mul(v, solution.y * 0.5)),
    );
    let radius = (solution.z + 0.25 * (solution.x * solution.x + solution.y * solution.y)).sqrt();
    if !radius.is_finite() || radius <= epsilon * 4. {
        return None;
    }
    let tolerance = (radius * 0.0003).max(epsilon * 8.);
    let mut deviation = 0f64;
    let mut angles = Vec::with_capacity(points.len());
    for &p in points {
        let d = sub(p, center);
        let x = dot(d, u);
        let y = dot(d, v);
        if dot(d, n).abs() > (radius * 0.00001).max(epsilon * 4.) {
            return None;
        }
        deviation = deviation
            .max((x.hypot(y) - radius).abs())
            .max(dot(d, n).abs());
        angles.push(y.atan2(x));
    }
    if deviation > tolerance {
        return None;
    }
    let mut sweep = 0.;
    let mut max_step = 0f64;
    for w in angles.windows(2) {
        let d = (w[1] - w[0] + PI).rem_euclid(TAU) - PI;
        if sweep * d < -1e-5 {
            return None;
        }
        sweep += d;
        max_step = max_step.max(d.abs());
    }
    if sweep.abs() < minimum_sweep || sweep.abs() > TAU + 0.02 || max_step > PI / 5. + 0.001 {
        return None;
    }
    Some(Circle {
        center,
        u,
        v,
        radius,
        start: angles[0],
        sweep,
        deviation,
        samples: points.len(),
        exact: false,
        step: max_step,
    })
}

#[cfg(test)]
fn path_features(path: &[P], epsilon: f64, out: &mut Vec<Feature>) {
    visit_path(path, epsilon, |f, _| out.push(f));
}

fn visit_path(path: &[P], epsilon: f64, mut emit: impl FnMut(Feature, std::ops::Range<usize>)) {
    if let Some(c) = fit_circle(path, epsilon) {
        emit(Feature::Circle(c), 0..path.len());
        return;
    }
    // Split tangent lines/arcs rather than fitting an arbitrary whole outline.
    let mut i = 0;
    while i + 1 < path.len() {
        if i + 7 <= path.len() {
            if let Some(seed) = fit_circle_min(&path[i..i + 7], epsilon, 0.02) {
                let mut end = i + 7;
                while end < path.len()
                    && seed.fit_distance(path[end]) < (seed.radius * 0.0003).max(epsilon * 8.)
                {
                    end += 1;
                }
                if let Some(c) = fit_circle(&path[i..end], epsilon) {
                    emit(Feature::Circle(c), i..end);
                    i = end - 1;
                    continue;
                }
            }
        }
        // A rejected arc may have consumed the last sample. Restart the line
        // fallback at this segment, rather than indexing one past the path.
        let mut end = i + 1;
        // Keep an unrecognized smooth curve as one edge. Its intermediate
        // display vertices must not become selectable CAD endpoints.
        let initial_turn = unit(sub(path[i + 1], path[i]))
            .zip(path.get(i + 2).and_then(|p| unit(sub(*p, path[i + 1]))))
            .map_or(1., |(a, b)| dot(a, b));
        let mut curve_end = i + 1;
        while initial_turn < 0.9999999999 && curve_end + 1 < path.len() {
            let a = unit(sub(path[curve_end], path[curve_end - 1]));
            let b = unit(sub(path[curve_end + 1], path[curve_end]));
            if !a.zip(b).is_some_and(|(a, b)| dot(a, b) > 0.866) {
                break;
            }
            curve_end += 1;
        }
        if curve_end >= i + 4 {
            let direction = unit(sub(path[i + 1], path[i]));
            let curved = direction.is_some_and(|d| {
                path[i + 2..=curve_end]
                    .iter()
                    .any(|p| length(cross(sub(*p, path[i]), d)) > epsilon * 8.)
            });
            if curved {
                emit(
                    Feature::Curve {
                        points: path[i..=curve_end].to_vec(),
                    },
                    i..curve_end + 1,
                );
                i = curve_end;
                continue;
            }
        }
        let direction = unit(sub(path[i + 1], path[i]));
        if let Some(direction) = direction {
            while end + 1 < path.len()
                && length(cross(sub(path[end + 1], path[i]), direction)) < epsilon * 8.
                && dot(sub(path[end + 1], path[end]), direction) > 0.
            {
                end += 1;
            }
            if length(sub(path[end], path[i])) > epsilon * 20. {
                emit(
                    Feature::Line {
                        a: path[i],
                        b: path[end],
                    },
                    i..end + 1,
                );
            }
        }
        i = end;
    }
}

fn edge_paths(
    points: &[P],
    edges: &[(usize, usize)],
    epsilon: f64,
    mut step: Option<&mut Matcher<'_>>,
    cancel: &AtomicBool,
) -> Result<Vec<Feature>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    let mut graph = vec![Vec::new(); points.len()];
    for (i, &(a, b)) in edges.iter().enumerate() {
        if i % 8192 == 0 && cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        graph[a].push(i);
        graph[b].push(i);
    }
    let mut used = vec![false; edges.len()];
    let mut features = Vec::new();
    for (e, &(a, b)) in edges.iter().enumerate() {
        if e % 1024 == 0 && cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        if used[e] {
            continue;
        }
        used[e] = true;
        let mut path = VecDeque::from([a, b]);
        for front in [false, true] {
            loop {
                if path.len() > 2 && path.front() == path.back() {
                    break;
                }
                let n = path.len();
                let (last, previous) = if front {
                    (path[0], path[1])
                } else {
                    (path[n - 1], path[n - 2])
                };
                let direction = unit(sub(points[last], points[previous]));
                let best = graph[last]
                    .iter()
                    .filter(|&&edge| !used[edge])
                    .filter_map(|&edge| {
                        let (a, b) = edges[edge];
                        let other = if a == last { b } else { a };
                        let d = dot(direction?, unit(sub(points[other], points[last]))?);
                        (d > 0.4).then_some((d, edge, other))
                    })
                    .max_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((_, edge, other)) = best {
                    used[edge] = true;
                    if front {
                        path.push_front(other);
                    } else {
                        path.push_back(other);
                    }
                } else {
                    break;
                }
            }
        }
        let ids = path.make_contiguous();
        let coords: Vec<_> = ids.iter().map(|&i| points[i]).collect();
        visit_path(&coords, epsilon, |mut feature, range| {
            if let Some(source) = step.as_deref_mut() {
                source.promote(features.len(), &mut feature, &ids[range]);
            }
            features.push(feature);
        });
    }
    Ok(features)
}

pub fn analyze_mesh(
    positions: &[P],
    triangles: &[[u32; 3]],
    cancel: &AtomicBool,
) -> std::result::Result<Vec<Feature>, String> {
    analyze_with_source(positions, triangles, cancel, None)
}

fn analyze_with_source(
    positions: &[P],
    triangles: &[[u32; 3]],
    cancel: &AtomicBool,
    mut step: Option<&mut Matcher<'_>>,
) -> std::result::Result<Vec<Feature>, String> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in positions {
        for i in 0..3 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    let epsilon = length(sub(hi, lo)).max(1e-12) * 2e-7;
    let mut weld = HashMap::new();
    let mut points = Vec::new();
    let mut ids = vec![usize::MAX; positions.len()];
    let mut edges = HashMap::<(usize, usize), (P, bool, u32)>::new();
    for (t, triangle) in triangles.iter().enumerate() {
        if t % 8192 == 0 && cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let mut indices = [0; 3];
        for (j, &index) in triangle.iter().enumerate() {
            let index = index as usize;
            let p = *positions.get(index).ok_or("Invalid feature vertex index")?;
            if p.iter().any(|v| !v.is_finite()) {
                return Err("Invalid feature coordinates".into());
            }
            if ids[index] == usize::MAX {
                let key = p.map(|v| (v / epsilon).round() as i64);
                ids[index] = *weld.entry(key).or_insert_with(|| {
                    let id = points.len();
                    points.push(p);
                    id
                });
            }
            indices[j] = ids[index];
        }
        let [a, b, c] = indices;
        let normal = match unit(cross(sub(points[b], points[a]), sub(points[c], points[a]))) {
            Some(n) => n,
            None => continue,
        };
        for (a, b) in [(a, b), (b, c), (c, a)] {
            let key = if a < b { (a, b) } else { (b, a) };
            edges
                .entry(key)
                .and_modify(|(n, crease, count)| {
                    *crease |= dot(*n, normal).abs() < 0.9;
                    *count += 1;
                })
                .or_insert((normal, false, 1));
        }
    }
    let mut edges: Vec<_> = edges
        .into_iter()
        .filter_map(|(edge, (_, crease, count))| (crease || count == 1).then_some(edge))
        .collect();
    edges.sort_unstable();
    if step.is_some() {
        // CDT may reference just one of a seam's duplicate vertices.
        for (v, id) in positions.iter().zip(ids.iter_mut()) {
            if *id == usize::MAX {
                let key = v.map(|x| (x / epsilon).round() as i64);
                if let Some(&other) = weld.get(&key) {
                    *id = other;
                }
            }
        }
    }
    drop(weld);
    if let Some(source) = step.as_deref_mut() {
        source.index(&ids);
    }
    drop(ids);
    edge_paths(&points, &edges, epsilon, step, cancel)
}

fn cylinders(features: &[Feature], mut step: Option<&mut Matcher<'_>>) -> Vec<Feature> {
    let circles: Vec<_> = features
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Feature::Circle(c) if c.full() => Some((i, c)),
            _ => None,
        })
        .collect();
    // Spatial grouping avoids quadratic work on assemblies with repeated holes.
    let mut groups = HashMap::<[i64; 7], Vec<(usize, &Circle)>>::new();
    for (i, c) in circles {
        let mut n = c.normal();
        if n.iter().copied().find(|v| v.abs() > 1e-6).unwrap_or(1.) < 0. {
            n = mul(n, -1.);
        }
        let base = sub(c.center, mul(n, dot(c.center, n)));
        let scale = (c.radius * 0.002).max(1e-10);
        let key = [
            (n[0] * 1000.).round() as i64,
            (n[1] * 1000.).round() as i64,
            (n[2] * 1000.).round() as i64,
            (c.radius.ln() * 1000.).round() as i64,
            (base[0] / scale).round() as i64,
            (base[1] / scale).round() as i64,
            (base[2] / scale).round() as i64,
        ];
        groups.entry(key).or_default().push((i, c));
    }
    let mut out = Vec::new();
    for mut group in groups.into_values() {
        if group.len() < 2 {
            continue;
        }
        let normal = group[0].1.normal();
        group.sort_by(|(_, a), (_, b)| dot(a.center, normal).total_cmp(&dot(b.center, normal)));
        for pair in group.windows(2) {
            let (a, b) = (pair[0].1, pair[1].1);
            let delta = sub(b.center, a.center);
            let height = dot(delta, a.normal());
            if height.abs() < a.radius * 1e-4
                || length(cross(delta, a.normal())) > a.radius * 0.001
                || (a.radius - b.radius).abs() > a.radius * 0.001
            {
                continue;
            }
            let source = step
                .as_deref_mut()
                .and_then(|s| s.cylinder(features.len() + out.len(), pair[0], pair[1]));
            out.push(source.unwrap_or_else(|| Feature::Cylinder {
                rim: a.clone(),
                height,
            }));
        }
    }
    out
}

fn transform_feature(f: &Feature, m: [[f32; 4]; 3]) -> Option<Feature> {
    let vector = |p: P| [0, 1, 2].map(|r| (0..3).map(|i| f64::from(m[r][i]) * p[i]).sum::<f64>());
    let point = |p: P| add(vector(p), [0, 1, 2].map(|r| f64::from(m[r][3])));
    match f {
        Feature::Line { a, b } => Some(Feature::Line {
            a: point(*a),
            b: point(*b),
        }),
        Feature::Curve { points } => Some(Feature::Curve {
            points: points.iter().copied().map(point).collect(),
        }),
        Feature::Circle(c) | Feature::Cylinder { rim: c, .. } => {
            // STEP placements are already applied in f64. Its instance matrix
            // is only an explosion translation; don't rescale an exact radius
            // by the roundoff in a second basis normalization.
            if (0..3).all(|i| (0..3).all(|j| m[i][j] == if i == j { 1. } else { 0. })) {
                let mut translated = c.clone();
                translated.center = point(c.center);
                return Some(match f {
                    Feature::Cylinder { height, .. } => Feature::Cylinder {
                        rim: translated,
                        height: *height,
                    },
                    _ => Feature::Circle(translated),
                });
            }
            let a = vector(c.u);
            let b = vector(c.v);
            let scale = length(a);
            let other = length(b);
            if scale < 1e-20
                || (scale - other).abs() > scale * 1e-5
                || dot(a, b).abs() > scale * other * 1e-5
            {
                return None;
            }
            let mut c2 = c.clone();
            c2.center = point(c.center);
            c2.u = mul(a, 1. / scale);
            c2.v = mul(b, 1. / other);
            c2.radius *= scale;
            c2.deviation *= scale;
            if let Feature::Cylinder { height, .. } = f {
                let axis = vector(c.normal());
                if (length(axis) - scale).abs() > scale * 1e-5
                    || dot(axis, a).abs() > scale * scale * 1e-5
                    || dot(axis, b).abs() > scale * scale * 1e-5
                {
                    return None;
                }
                let h = dot(axis, c2.normal()) * height;
                Some(Feature::Cylinder { rim: c2, height: h })
            } else {
                Some(Feature::Circle(c2))
            }
        }
    }
}

impl Index {
    #[cfg(test)]
    pub fn new(features: Vec<Feature>, elapsed_ms: f64) -> Self {
        let mut index =
            Self::assemble(features, Provenance::default(), &AtomicBool::new(false)).unwrap();
        index.elapsed_ms = elapsed_ms;
        index
    }
    fn assemble(
        features: Vec<Feature>,
        step: Provenance,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let mut paths = Vec::with_capacity(features.len());
        let mut walls = Vec::new();
        for (id, f) in features.iter().enumerate() {
            if id % 1024 == 0 && cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            paths.push(match f {
                Feature::Line { a, b } => Paths::Single(vec![*a, *b]),
                Feature::Circle(c) => Paths::Single(c.polyline()),
                Feature::Curve { .. } => Paths::Curve,
                Feature::Cylinder { .. } => {
                    walls.push(id);
                    Paths::Wall(OnceLock::new())
                }
            });
        }
        Ok(Self {
            features,
            paths,
            walls,
            step,
            elapsed_ms: 0.,
        })
    }
    /// True only for features actually replaced with verified STEP parameters.
    pub fn is_step(&self, feature: &Feature) -> bool {
        self.step.contains(&self.features, feature)
    }
    pub fn paths(&self, id: usize) -> &[Vec<P>] {
        match &self.paths[id] {
            Paths::Single(path) => std::slice::from_ref(path),
            Paths::Curve => match &self.features[id] {
                Feature::Curve { points } => std::slice::from_ref(points),
                _ => unreachable!(),
            },
            Paths::Wall(paths) => paths.get_or_init(|| self.features[id].paths()),
        }
    }
    /// The cylindrical wall under a picked surface point. Rims and other
    /// edges are found on screen by `edges::ScreenEdges`.
    pub fn wall_at(&self, camera: &Camera, hit: Option<[f32; 3]>) -> Option<Feature> {
        let p = f64p(hit?);
        if camera.clipped(p) {
            return None;
        }
        let mut best: Option<(f64, &Feature)> = None;
        for &id in &self.walls {
            let f = &self.features[id];
            let Feature::Cylinder { rim, height } = f else {
                continue;
            };
            let d = sub(p, rim.center);
            let along = dot(d, rim.normal());
            let radial = length(sub(d, mul(rim.normal(), along)));
            let tolerance =
                (rim.radius * (1. - (rim.step * 0.5).cos()) * 1.2).max(rim.radius * 0.001);
            let error = (radial - rim.radius).abs();
            if along < height.min(0.) || along > height.max(0.) || error > tolerance {
                continue;
            }
            if best.is_none_or(|b| error < b.0) {
                best = Some((error, f));
            }
        }
        best.map(|b| b.1.clone())
    }
    pub fn snap(
        &self,
        camera: &Camera,
        scene: &Scene,
        size: [u32; 2],
        at: [u32; 2],
        hit: Option<[f32; 3]>,
    ) -> Option<([f32; 3], &'static str)> {
        let at = at.map(|v| v as f64 + 0.5);
        let mut best: Option<(f64, [f32; 3], &'static str)> = None;
        let tolerance = f64::from(camera.per_pixel(scene.diameter, size)) * 20.;
        for f in &self.features {
            for (p, label) in f.anchors() {
                if camera.clipped(p) {
                    continue;
                }
                let q = match camera.project_f64(p, scene, size) {
                    Some(q) => q,
                    None => continue,
                };
                let d = (at[0] - q[0]).hypot(at[1] - q[1]);
                if d > 12. {
                    continue;
                }
                if let Some(h) = hit {
                    let delta = sub(p, f64p(h));
                    if length(delta) > tolerance && label != "Center" {
                        continue;
                    }
                    let eye_delta = glm::quat_rotate_vec3(
                        &camera.rotation,
                        &glm::vec3(delta[0] as f32, delta[1] as f32, delta[2] as f32),
                    );
                    if f64::from(eye_delta.z) < -tolerance {
                        continue;
                    }
                }
                // Break coincident projected-center ties in favor of the front feature.
                let rotated = glm::quat_rotate_vec3(
                    &camera.rotation,
                    &glm::vec3(p[0] as f32, p[1] as f32, p[2] as f32),
                );
                let score = d - f64::from(rotated.z) / f64::from(scene.diameter.max(1e-20)) * 0.01;
                if best.as_ref().is_none_or(|b| score < b.0) {
                    best = Some((score, f32p(p), label));
                }
            }
        }
        best.map(|(_, p, label)| (p, label))
    }
}

// GPU mesh buffers are immutable after upload. Compare live handles, not
// addresses or hashes: material splits can share a vertex table. Keep the
// whole STEP placement alive too, not just its shared analytic geometry.
#[derive(Clone)]
struct Step(Option<Arc<triangulate::analytic::Placement>>);
impl PartialEq for Step {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}
#[derive(Clone, PartialEq)]
struct MeshKey {
    step: Step,
    positions: wgpu::Buffer,
    indices: Option<wgpu::Buffer>,
    obj: Option<wgpu::Buffer>,
    obj_corners: bool,
    count: u32,
    material: wgpu::BindGroup,
    // Only immutable placements here for cached jobs. Explosion buffers are
    // rewritten in place, so instead snapshot those from their CPU bases.
    instances: Option<wgpu::Buffer>,
}
struct Source {
    part: usize,
    key: MeshKey,
    placed: Option<Vec<Instance>>,
    visible: Option<Vec<std::ops::Range<u32>>>,
    lines: bool,
}

#[derive(Clone, Default)]
struct Local {
    features: Vec<Feature>,
    matched: Vec<bool>,
    instances: Vec<Instance>,
}
impl Local {
    fn append(
        &self,
        instances: &[Instance],
        visible: Option<&[std::ops::Range<u32>]>,
        features: &mut Vec<Feature>,
        provenance: &mut Provenance,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if self.features.is_empty() {
            return Ok(());
        }
        let all = 0..instances.len() as u32;
        for instance in visible
            .unwrap_or(std::slice::from_ref(&all))
            .iter()
            .cloned()
            .flatten()
        {
            let matrix = *instances
                .get(instance as usize)
                .ok_or("Invalid feature instance")?;
            for (id, f) in self.features.iter().enumerate() {
                if id % 1024 == 0 && cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled".into());
                }
                if let Some(f) = transform_feature(f, matrix) {
                    if let Some(&matched) = self.matched.get(id) {
                        provenance.record(features.len(), &f, matched);
                    }
                    features.push(f);
                }
            }
        }
        Ok(())
    }
    fn bytes(&self) -> usize {
        use std::mem::size_of;
        let mut bytes = self.features.capacity() * size_of::<Feature>()
            + self.instances.capacity() * size_of::<Instance>()
            + self.matched.capacity();
        for f in &self.features {
            if let Feature::Curve { points } = f {
                bytes += points.capacity() * size_of::<P>();
            }
        }
        bytes
    }
}

/// One per loaded model. Never holds readback meshes or world-space results.
/// Only workers lock the store, so a replacement job can wait out a cancelled
/// GPU read without blocking the UI or starting another large read in parallel.
#[derive(Default)]
pub struct Cache(Arc<Mutex<Store>>);
#[derive(Default)]
struct Store {
    parts: HashMap<usize, (MeshKey, Arc<Local>)>,
    bytes: usize,
}
impl Store {
    fn remember(&mut self, source: &Source, local: &Arc<Local>) {
        // Stable first-fit rather than evicting every part on each traversal
        // of a model larger than the budget. Also bound empty-entry overhead.
        const LIMIT: usize = 32 * 1024 * 1024;
        if let Some((_, old)) = self.parts.remove(&source.part) {
            self.bytes -= old.bytes();
        }
        let bytes = local.bytes();
        if self.parts.len() < 8192 && bytes <= LIMIT - self.bytes {
            self.bytes += bytes;
            self.parts
                .insert(source.part, (source.key.clone(), local.clone()));
        }
    }
}

// Match Explosion::apply's f32 addition exactly, even when the requested
// view hasn't been rendered yet. Never subtract offsets from a rounded GPU
// translation to recover a base matrix.
fn place(mut matrix: Instance, shift: [f32; 3]) -> Instance {
    for (row, delta) in matrix.iter_mut().zip(shift) {
        row[3] += delta;
    }
    matrix
}
pub struct Job {
    receive: mpsc::Receiver<std::result::Result<Index, String>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
impl Job {
    #[cfg(any(test, not(feature = "packaged-desktop")))]
    pub fn start(
        scene: &Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, String> {
        Self::launch(scene, device, queue, None, None)
    }
    /// Snapshot the requested view, not the mutable GPU transforms.
    pub fn start_cached(
        scene: &Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cache: &Cache,
        camera: &Camera,
    ) -> Result<Self, String> {
        let placements = scene.explosion.as_ref().map_or(&[][..], |e| e.batches.as_slice());
        Self::launch(scene, device, queue, Some((cache, camera, placements)), None)
    }
    /// Only one component, which stays quick however large the assembly is.
    pub fn start_part(
        scene: &Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cache: &Cache,
        camera: &Camera,
        component: usize,
    ) -> Result<Self, String> {
        let placements = scene.explosion.as_ref().map_or(&[][..], |e| e.batches.as_slice());
        Self::launch(scene, device, queue, Some((cache, camera, placements)), Some(component))
    }
    fn launch(
        scene: &Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cached: Option<(&Cache, &Camera, &[PlacementBatch])>,
        only: Option<usize>,
    ) -> Result<Self, String> {
        if scene.raster_size.is_some() {
            return Err("Saved images contain no selectable model geometry".into());
        }
        let bases: HashMap<_, _> = cached
            .into_iter()
            .flat_map(|(_, _, batches)| batches)
            .map(|batch| (&batch.buffer, batch))
            .collect();
        let review = scene.parts_review.state();
        let mut sources = Vec::new();
        for (part, p) in scene.parts.iter().enumerate() {
            let batches = review.batches(part);
            if p.points || batches.is_some_and(<[_]>::is_empty) {
                continue;
            }
            let own: Option<Vec<_>> = only.map(|id| {
                let components = p.instances.as_ref().map_or(&[][..], |i| i.components.as_slice());
                (0..components.len()).filter(|&i| components[i] == id).map(|i| i as u32..i as u32 + 1).collect()
            });
            if own.as_ref().is_some_and(Vec::is_empty) {
                continue;
            }
            let mut instances = p.instances.as_ref().map(|i| i.transforms.clone());
            let mut placed = None;
            if let (Some((_, camera, _)), Some(explosion), Some(i)) = (
                cached,
                &scene.explosion,
                p.instances.as_ref().filter(|i| !i.components.is_empty()),
            ) {
                let batch = bases
                    .get(&i.transforms)
                    .ok_or("Missing feature placement")?;
                if batch.components != i.components
                    || batch.base.len() != i.components.len()
                    || batch.base.len() != i.count as usize
                {
                    return Err("Invalid feature placement".into());
                }
                instances = None;
                let mut matrices = batch.base.clone();
                if camera.explode != 0. {
                    for (matrix, &id) in matrices.iter_mut().zip(&i.components) {
                        if !explosion.contains(id) {
                            return Err("Invalid feature component".into());
                        }
                        let shift = [0, 1, 2].map(|axis| {
                            let mut direction = [0.; 3];
                            direction[axis] = 1.;
                            explosion.displacement(
                                id,
                                direction,
                                camera.explode,
                                camera.legacy_explode,
                            )
                        });
                        *matrix = place(*matrix, shift);
                    }
                }
                placed = Some(matrices);
            }
            sources.push(Source {
                part,
                key: MeshKey {
                    step: Step(p.step.clone()),
                    positions: p.positions.clone(),
                    indices: p.indices.clone(),
                    obj: p.source_positions.clone(),
                    obj_corners: p.obj_corners,
                    count: p.count,
                    material: p.material.clone(),
                    instances,
                },
                placed,
                visible: own.or_else(|| batches.map(|batches| batches.iter().map(|b| b.start..b.end).collect())),
                lines: p.lines,
            });
        }
        let cache = cached.map(|(cache, _, _)| cache.0.clone());
        let curves = if only.is_none() { scene.curves.clone() } else { Vec::new() };
        let device = device.clone();
        let queue = queue.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("VTX feature recognition".into())
            .spawn(move || {
                let mut store = cache
                    .as_ref()
                    .map(|c| c.lock().unwrap_or_else(|e| e.into_inner()));
                let _ = send.send(build(
                    sources,
                    curves,
                    &device,
                    &queue,
                    &stop,
                    store.as_deref_mut(),
                ));
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { receive, cancel })
    }
    pub fn poll(&self) -> Option<std::result::Result<Index, String>> {
        match self.receive.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err("Feature worker stopped".into())),
        }
    }
}
fn build(
    sources: Vec<Source>,
    curves: Vec<crate::dxf_drawing::Curve>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    cancel: &AtomicBool,
    mut store: Option<&mut Store>,
) -> Result<Index, String> {
    let started = std::time::Instant::now();
    let mut features = Vec::new();
    let mut provenance = Provenance::default();
    let mut curve_ranges: Vec<_> = curves.iter().map(|c| c.segments.clone()).collect();
    curve_ranges.sort_by_key(|r| r.start);
    for curve in curves {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        if curve.sweep.abs() < 1e-8 {
            continue;
        }
        let radius = length(curve.u);
        let other = length(curve.v);
        if radius <= 1e-20
            || (radius - other).abs() > radius * 1e-8
            || dot(curve.u, curve.v).abs() > radius * other * 1e-8
        {
            let count = (curve.sweep.abs() / TAU * 256.).ceil().max(8.) as usize;
            features.push(Feature::Curve {
                points: (0..=count)
                    .map(|i| {
                        let angle = curve.start + curve.sweep * i as f64 / count as f64;
                        add(
                            curve.center,
                            add(mul(curve.u, angle.cos()), mul(curve.v, angle.sin())),
                        )
                    })
                    .collect(),
            });
            continue;
        }
        features.push(Feature::Circle(Circle {
            center: curve.center,
            u: mul(curve.u, 1. / radius),
            v: mul(curve.v, 1. / other),
            radius,
            start: curve.start,
            sweep: curve.sweep,
            deviation: 0.,
            samples: 0,
            exact: true,
            step: 0.,
        }));
    }
    for source in sources {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let key = &source.key;
        // DXF recognition also depends on the drawing's analytic segment
        // ranges. Drawings don't explode; keep this path uncached.
        if source.lines {
            let bytes = read_buffer(&key.positions, device, queue)?;
            let mut points = Vec::new();
            let mut edges = Vec::new();
            let mut weld = HashMap::new();
            let mut range = 0;
            for (i, line) in bytes.chunks_exact(28).enumerate() {
                if i % 8192 == 0 && cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled".into());
                }
                while range < curve_ranges.len() && curve_ranges[range].end <= i {
                    range += 1;
                }
                if range < curve_ranges.len() && curve_ranges[range].contains(&i) {
                    continue;
                }
                let [a, b] = [0, 12].map(|base| {
                    let key = [0, 4, 8].map(|offset| {
                        let at = base + offset;
                        u32::from_le_bytes(line[at..at + 4].try_into().unwrap())
                    });
                    *weld.entry(key).or_insert_with(|| {
                        let id = points.len();
                        points.push(f64p(key.map(f32::from_bits)));
                        id
                    })
                });
                edges.push((a, b));
            }
            drop(weld);
            features.extend(
                edge_paths(&points, &edges, 1e-6, None, cancel)?
                    .into_iter()
                    .filter(|f| !matches!(f, Feature::Circle(_))),
            );
            continue;
        }
        let hit = store
            .as_ref()
            .and_then(|s| s.parts.get(&source.part))
            .filter(|(k, _)| k == key);
        let local = if let Some((_, cached)) = hit {
            cached.clone()
        } else {
            let mesh = read_mesh(
                &key.positions,
                key.obj.as_ref(),
                key.indices.as_ref(),
                key.instances.as_ref(),
                device,
                queue,
            )?;
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            let mut step = key.step.0.as_deref().map(Matcher::new);
            let points: Vec<_> = mesh.positions.into_iter().map(f64p).collect();
            let triangles: Vec<_> = mesh
                .indices
                .chunks_exact(3)
                .map(|t| [t[0], t[1], t[2]])
                .collect();
            drop(mesh.indices);
            let mut detected = match step.as_mut() {
                Some(s) => analyze_with_source(&points, &triangles, cancel, Some(s))?,
                None => analyze_mesh(&points, &triangles, cancel)?,
            };
            drop((points, triangles));
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            detected.extend(cylinders(&detected, step.as_mut()));
            let matched = step
                .map(|s| (0..detected.len()).map(|id| s.matched(id)).collect())
                .unwrap_or_default();
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            let local = Arc::new(Local {
                features: detected,
                matched,
                instances: mesh.instances,
            });
            if let Some(store) = store.as_deref_mut() {
                store.remember(&source, &local);
            }
            local
        };
        if source.placed.is_some() || key.instances.is_some() {
            let instances = source.placed.as_deref().unwrap_or(&local.instances);
            local.append(
                instances,
                source.visible.as_deref(),
                &mut features,
                &mut provenance,
                cancel,
            )?;
        } else {
            let local = Arc::unwrap_or_clone(local);
            for (id, &matched) in local.matched.iter().enumerate() {
                provenance.record(features.len() + id, &local.features[id], matched);
            }
            features.extend(local.features);
        }
    }
    let mut index = Index::assemble(features, provenance, cancel)?;
    index.elapsed_ms = started.elapsed().as_secs_f64() * 1000.;
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ring(radius: f64, z: f64) -> Vec<P> {
        (0..=64)
            .map(|i| {
                let a = i as f64 * TAU / 64.;
                [radius * a.cos(), radius * a.sin(), z]
            })
            .collect()
    }
    #[test]
    fn cache_key_distinguishes_step_placements_sharing_one_geometry() {
        let a = Arc::new(triangulate::analytic::Placement {
            geometry: Arc::default(),
            matrix: glm::DMat4::identity(),
        });
        let mut b = (*a).clone();
        b.matrix[(0, 3)] = 1.;
        let key = Step(Some(a.clone()));
        assert!(key == Step(Some(a)));
        assert!(key != Step(Some(Arc::new(b))));
        assert!(key != Step(None));
    }

    #[test]
    fn cached_features_rebuild_visible_placements_and_step_ids_without_drift() {
        let local = Local {
            features: vec![
                Feature::Circle(fit_circle(&ring(5., 0.), 1e-6).unwrap()),
                Feature::Line {
                    a: [0.; 3],
                    b: [1., 0., 0.],
                },
            ],
            matched: vec![false, true],
            ..Local::default()
        };
        let base = super::super::explode::IDENTITY[0].0;
        let mut stretched = base;
        stretched[0][0] = 2.;
        let cancel = AtomicBool::new(false);
        let rebuild = |shift, visible: Option<&[std::ops::Range<u32>]>| {
            let mut out = Vec::new();
            let mut step = Provenance::default();
            local.append(
                &[base, place(stretched, shift)],
                visible,
                &mut out,
                &mut step,
                &cancel,
            )?;
            Index::assemble(out, step, &cancel)
        };
        let range = 1..2;
        // The stretched circle is dropped, moving the verified line to ID 0.
        let one = rebuild([10., 2., 1.], Some(std::slice::from_ref(&range))).unwrap();
        assert_eq!(
            one.features,
            vec![Feature::Line {
                a: [10., 2., 1.],
                b: [12., 2., 1.]
            }]
        );
        assert!(one.is_step(&one.features[0]));
        let all = rebuild([0.; 3], None).unwrap();
        assert_eq!(all.features.len(), 3);
        assert_eq!(&all.features[..2], local.features.as_slice());
        assert!(!all.is_step(&all.features[0]));
        assert!(all.is_step(&all.features[1]) && all.is_step(&all.features[2]));
        assert_eq!(all.paths(2)[0][1], [2., 0., 0.]);
        assert!(rebuild([0.; 3], Some(&[])).unwrap().features.is_empty());
        cancel.store(true, Ordering::Relaxed);
        assert!(rebuild([0.; 3], None).is_err());
    }

    #[test]
    fn index_borrows_curve_points_and_defers_wall_tessellation() {
        let rim = fit_circle(&ring(5., 0.), 1e-6).unwrap();
        let points = ring(2., 3.);
        let original = points.as_ptr();
        let index = Index::new(
            vec![
                Feature::Curve { points },
                Feature::Circle(rim.clone()),
                Feature::Cylinder { rim, height: 3. },
            ],
            0.,
        );
        assert_eq!(index.walls, vec![2]);
        assert!(matches!(&index.paths[2], Paths::Wall(cell) if cell.get().is_none()));
        assert_eq!(index.paths(0)[0].as_ptr(), original);
        for (id, f) in index.features.iter().enumerate() {
            assert_eq!(index.paths(id), f.paths().as_slice());
        }
    }

    #[test]
    fn fitted_circles_reject_ellipses_lines_and_warped_loops() {
        let p = ring(12.7, 3.);
        let c = fit_circle(&p, 1e-6).unwrap();
        assert!((c.radius - 12.7).abs() < 1e-9);
        assert!(c.full());
        let ellipse: Vec<_> = p.iter().map(|p| [p[0] * 1.2, p[1], p[2]]).collect();
        assert!(fit_circle(&ellipse, 1e-6).is_none());
        let warped: Vec<_> = p
            .iter()
            .enumerate()
            .map(|(i, p)| [p[0], p[1], p[2] + (i as f64).sin()])
            .collect();
        assert!(fit_circle(&warped, 1e-6).is_none());
        assert!(fit_circle(&[[0.; 3]; 8], 1e-6).is_none());
        assert!(fit_circle(&p[..3], 1e-6).is_none());
    }
    #[test]
    fn triangulated_cylinder_has_two_rims_and_a_selectable_wall() {
        let mut points = ring(5., 0.);
        points.pop();
        let mut top = ring(5., 20.);
        top.pop();
        points.extend(top);
        points.extend([[0., 0., 0.], [0., 0., 20.]]);
        let mut triangles = Vec::new();
        for i in 0..64u32 {
            let j = (i + 1) % 64;
            triangles.extend([
                [i, j, i + 64],
                [j, j + 64, i + 64],
                [128, j, i],
                [129, i + 64, j + 64],
            ]);
        }
        let mut features = analyze_mesh(&points, &triangles, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            features
                .iter()
                .filter(|f| matches!(f, Feature::Circle(_)))
                .count(),
            2
        );
        features.extend(cylinders(&features, None));
        assert_eq!(
            features
                .iter()
                .filter(|f| matches!(f, Feature::Cylinder { .. }))
                .count(),
            1
        );
    }
    // Exercise the actual parser -> body-local spans -> f32 readback ->
    // recognition -> source measurements, with no GPU/device dependency.
    fn step_features(input: &[u8]) -> Vec<Index> {
        let result = triangulate::triangulate::triangulate_step_with_geometry(input);
        assert_eq!(result.stats.num_errors + result.stats.num_panics, 0);
        let mesh = &result.mesh;
        mesh.bodies
            .iter()
            .map(|body| {
                let source = body.analytic.as_ref().unwrap();
                let mut step = Matcher::new(source);
                let points: Vec<_> = mesh.verts[body.vertices.clone()]
                    .iter()
                    .map(|v| f64p(f32p([v.pos.x, v.pos.y, v.pos.z])))
                    .collect();
                let triangles: Vec<_> = mesh.triangles[body.triangles.clone()]
                    .iter()
                    .map(|t| {
                        [t.verts.x, t.verts.y, t.verts.z].map(|v| v - body.vertices.start as u32)
                    })
                    .collect();
                let mut local = analyze_with_source(
                    &points,
                    &triangles,
                    &AtomicBool::new(false),
                    Some(&mut step),
                )
                .unwrap();
                local.extend(cylinders(&local, Some(&mut step)));
                let mut index = Index::new(local, 0.);
                for (i, f) in index.features.iter().enumerate() {
                    index.step.record(i, f, step.matched(i));
                }
                index
            })
            .collect()
    }

    #[test]
    fn step_trim_lengths_and_rotated_placements_survive_readback() {
        let indices = step_features(b"DATA;
#1=CARTESIAN_POINT('',(0.,0.,0.));
#2=DIRECTION('',(0.,0.,1.));
#3=DIRECTION('',(1.,0.,0.));
#4=AXIS2_PLACEMENT_3D('',#1,#2,#3);
#5=SHAPE_REPRESENTATION('',(#4),#99);
#6=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#4,#15),#99);
#7=ITEM_DEFINED_TRANSFORMATION('','',#4,#4);
#8=(REPRESENTATION_RELATIONSHIP('','',#6,#5)REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#7)SHAPE_REPRESENTATION_RELATIONSHIP());
#9=CARTESIAN_POINT('',(12.34567891,20.,30.));
#10=AXIS2_PLACEMENT_3D('',#9,#3,#2);
#11=ITEM_DEFINED_TRANSFORMATION('','',#4,#10);
#12=(REPRESENTATION_RELATIONSHIP('','',#6,#5)REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#11)SHAPE_REPRESENTATION_RELATIONSHIP());
#15=MANIFOLD_SOLID_BREP('',#16);
#16=CLOSED_SHELL('',(#17));
#17=ADVANCED_FACE('',(#18),#19,.T.);
#18=FACE_OUTER_BOUND('',#20,.F.);
#19=PLANE('',#4);
#20=EDGE_LOOP('',(#21,#22));
#21=ORIENTED_EDGE('',*,*,#23,.T.);
#22=ORIENTED_EDGE('',*,*,#24,.T.);
#23=EDGE_CURVE('',#25,#26,#27,.T.);
#24=EDGE_CURVE('',#26,#25,#28,.T.);
#25=VERTEX_POINT('',#29);
#26=VERTEX_POINT('',#30);
#27=CIRCLE('',#4,5.123456789);
#28=LINE('',#30,#31);
#29=CARTESIAN_POINT('',(5.123456789,0.,0.));
#30=CARTESIAN_POINT('',(-5.123456789,0.,0.));
#31=VECTOR('',#3,1.);
ENDSEC;");
        assert_eq!(indices.len(), 2);
        let mut rotated = false;
        for index in indices {
            let arc = index
                .features
                .iter()
                .find(|f| f.circle().is_some())
                .unwrap();
            let line = index
                .features
                .iter()
                .find(|f| matches!(f, Feature::Line { .. }))
                .unwrap();
            assert!(index.is_step(arc) && index.is_step(line));
            let c = arc.circle().unwrap();
            assert!(!c.exact);
            assert_eq!(c.radius, 5.123456789);
            assert!((arc.length() - PI * 5.123456789).abs() < 1e-12);
            assert!((line.length() - 10.246913578).abs() < 1e-12);
            if c.center[0] > 1. {
                rotated = true;
                assert_eq!(c.center, [12.34567891, 20., 30.]);
                assert_eq!(c.normal(), [1., 0., 0.]);
            }
        }
        assert!(rotated);
    }

    #[test]
    fn cylinder_requires_a_common_step_surface_not_just_two_source_rims() {
        let input = "DATA;
#1=CARTESIAN_POINT('',(0.,0.,0.));
#2=DIRECTION('',(0.,0.,1.));
#3=DIRECTION('',(1.,0.,0.));
#4=AXIS2_PLACEMENT_3D('',#1,#2,#3);
#5=CARTESIAN_POINT('',(0.,0.,11.123456789));
#6=AXIS2_PLACEMENT_3D('',#5,#2,#3);
#7=CARTESIAN_POINT('',(3.14592651,0.,0.));
#8=CARTESIAN_POINT('',(3.14592651,0.,11.123456789));
#9=VERTEX_POINT('',#7);
#10=VERTEX_POINT('',#8);
#11=CIRCLE('',#4,3.14592651);
#12=CIRCLE('',#6,3.14592651);
#13=LINE('',#7,#14);
#14=VECTOR('',#2,1.);
#15=MANIFOLD_SOLID_BREP('',#16);
#16=CLOSED_SHELL('',(#17,#18,#19));
#17=ADVANCED_FACE('',(#20),#23,.T.);
#18=ADVANCED_FACE('',(#21),#24,.F.);
#19=ADVANCED_FACE('',(#22),#25,.T.);
#20=FACE_BOUND('',#26,.T.);
#21=FACE_BOUND('',#27,.F.);
#22=FACE_BOUND('',#28,.T.);
#23=CYLINDRICAL_SURFACE('',#4,3.14592653);
#24=PLANE('',#4);
#25=PLANE('',#6);
#26=EDGE_LOOP('',(#29,#30,#31,#32));
#27=EDGE_LOOP('',(#31));
#28=EDGE_LOOP('',(#33));
#29=ORIENTED_EDGE('',*,*,#34,.F.);
#30=ORIENTED_EDGE('',*,*,#35,.F.);
#31=ORIENTED_EDGE('',*,*,#36,.T.);
#32=ORIENTED_EDGE('',*,*,#35,.T.);
#33=ORIENTED_EDGE('',*,*,#34,.T.);
#34=EDGE_CURVE('',#10,#10,#12,.T.);
#35=EDGE_CURVE('',#9,#10,#13,.T.);
#36=EDGE_CURVE('',#9,#9,#11,.T.);
ENDSEC;";
        for wall in [true, false] {
            let model = if wall {
                input.to_owned()
            } else {
                input.replace("(#17,#18,#19)", "(#18,#19)")
            };
            let index = step_features(model.as_bytes()).pop().unwrap();
            let rings: Vec<_> = index
                .features
                .iter()
                .filter(|f| matches!(f, Feature::Circle(_)))
                .collect();
            assert_eq!(rings.len(), 2);
            assert!(rings.iter().all(|f| index.is_step(f)));
            let cylinder = index
                .features
                .iter()
                .find(|f| matches!(f, Feature::Cylinder { .. }))
                .unwrap();
            assert_eq!(index.is_step(cylinder), wall);
            // The wall and its edge definitions differ below f32 precision.
            assert_eq!(rings[0].circle().unwrap().radius, 3.14592651);
            assert_eq!(
                cylinder.circle().unwrap().radius,
                if wall { 3.14592653 } else { 3.14592651 }
            );
            assert_eq!(cylinder.length(), 11.123456789);
        }
        // A nearby/unused CIRCLE is not evidence for an ellipse, even if the
        // latter's samples fit a perfect ring in exactly the same location.
        let ellipse = input.replace(
            "#11=CIRCLE",
            "#11=ELLIPSE('',#4,3.14592651,3.14592651);\n#37=CIRCLE",
        );
        let index = step_features(ellipse.as_bytes()).pop().unwrap();
        let lower = index
            .features
            .iter()
            .find(|f| matches!(f, Feature::Circle(c) if c.center[2].abs() < 1e-6))
            .unwrap();
        assert!(!index.is_step(lower) && !lower.circle().unwrap().exact);
    }

    #[test]
    fn transforms_preserve_real_circles_and_reject_nonuniform_ellipses() {
        let c = Feature::Circle(fit_circle(&ring(5., 0.), 1e-6).unwrap());
        let uniform = [[0., -2., 0., 10.], [2., 0., 0., 20.], [0., 0., 2., 30.]];
        let f = transform_feature(&c, uniform).unwrap();
        assert!((f.circle().unwrap().radius - 10.).abs() < 1e-8);
        let nonuniform = [[2., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]];
        assert!(transform_feature(&c, nonuniform).is_none());
    }
    #[test]
    fn tangent_outline_splits_into_a_line_and_a_real_quarter_arc() {
        let mut path = vec![[5., -5., 0.], [5., -3., 0.], [5., 0., 0.]];
        path.extend((1..=32).map(|i| {
            let t = i as f64 * PI / 64.;
            [5. * t.cos(), 5. * t.sin(), 0.]
        }));
        let mut out = Vec::new();
        path_features(&path, 1e-6, &mut out);
        assert!(out.iter().any(|f| matches!(f, Feature::Line { .. })));
        assert!(out
            .iter()
            .any(|f| f.circle().is_some_and(|c| (c.radius - 5.).abs() < 1e-8)));
    }
    #[test]
    fn cancellation_stops_mesh_analysis() {
        assert!(analyze_mesh(
            &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            &[[0, 1, 2]],
            &AtomicBool::new(true)
        )
        .is_err());
    }
    #[test]
    fn a_helical_edge_is_one_curve_and_not_a_circle_or_many_selectable_facets() {
        let path: Vec<_> = (0..100)
            .map(|i| {
                let t = i as f64 * TAU / 100.;
                [5. * t.cos(), 5. * t.sin(), t * 0.08]
            })
            .collect();
        let mut out = Vec::new();
        path_features(&path, 1e-6, &mut out);
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0],Feature::Curve{points} if points.len()==100));
        assert_eq!(out[0].anchors().len(), 3);
        assert!(out[0].length() > 30.);
    }
    #[test]
    fn rejected_arc_at_the_end_of_a_path_is_bounded() {
        let mut path: Vec<_> = (0..100)
            .map(|i| {
                let a = i as f64 * PI / 200.;
                [5. * a.cos(), 5. * a.sin(), 0.]
            })
            .collect();
        path.last_mut().unwrap()[2] = 0.01;
        let mut features = Vec::new();
        path_features(&path, 1e-6, &mut features);
        assert!(!features.is_empty());
    }
}
