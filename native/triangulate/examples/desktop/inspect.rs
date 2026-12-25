//! What a plain click found: a part and the hole, edge or face under the
//! pointer, or how two of them relate. Model units throughout.
use super::{
    dimensions::Value,
    edges,
    features::{Circle, Feature, Index},
    model::Scene,
    picking::Hit,
    section::Plane,
    step_geometry,
    vec3::{add, cross, dot, length, mul, sub, unit, P},
};

#[derive(Clone)]
pub struct Item {
    /// Absent when a part was chosen from a list instead of clicked.
    pub hit: Option<Hit>,
    pub part: Option<usize>,
    feature: Option<Feature>,
    plane: Option<Plane>,
    area: Option<f64>,
    outline: Vec<Vec<P>>,
    /// Material lies outside, as around a drilled hole. Known for STEP only.
    hole: Option<bool>,
    same: usize,
    exact: bool,
}

/// The geometry two items are compared by.
enum Shape {
    Round { center: P, axis: P, radius: f64 },
    Line(P, P),
    Flat(Plane),
    Point(P),
}

#[derive(Clone, Debug)]
pub struct Relation {
    pub label: &'static str,
    pub value: Value,
    pub ends: [P; 2],
    pub rows: Vec<(&'static str, Value)>,
    pub exact: bool,
}

/// How far from parallel or square still counts, for exact and meshed geometry.
fn tolerance(exact: bool) -> f64 {
    if exact { 1e-6 } else { 2e-3 }
}

fn mesh_plane(hit: Hit) -> Option<Plane> {
    Plane::through(hit.normal?.map(f64::from), hit.point.map(f64::from))
}

fn full(circle: &Circle) -> bool {
    circle.sweep.abs() > std::f64::consts::TAU - 0.02
}

impl Item {
    /// Everything known without analyzing edges, so the answer starts at once.
    pub fn new(scene: &Scene, part: Option<usize>, hit: Option<Hit>) -> Self {
        let mut item = Self {
            hit, part, feature: None, plane: None, area: None, outline: Vec::new(), hole: None, same: 0, exact: false,
        };
        let Some(hit) = hit else { return item };
        if let Some((plane, metrics)) = step_geometry::plane_details(scene, hit) {
            item.plane = Some(plane);
            item.area = metrics.map(|(area, _)| area);
            item.outline = step_geometry::plane_outline(scene, hit);
            item.exact = true;
        } else if scene.parts.iter().all(|p| p.step.is_none()) {
            item.plane = mesh_plane(hit);
        }
        item
    }

    /// Name the edge that was clicked, or the round wall under the pointer.
    pub fn refine(&mut self, scene: &Scene, index: &Index, edge: Option<Feature>, wall: Option<Feature>) {
        let Some(found) = edge.or(wall) else { return };
        // The rim of a hole stands for the hole.
        let feature = match &found {
            Feature::Circle(rim) if full(rim) => index.features.iter().find(|f| borders(f, rim)).cloned().unwrap_or(found),
            _ => found,
        };
        self.exact = index.is_step(&feature);
        self.outline = match &feature {
            // The far rim is usually out of sight inside the part.
            Feature::Cylinder { rim, height } => vec![self.near_rim(rim, *height).polyline()],
            _ => feature.paths(),
        };
        self.plane = None;
        self.area = None;
        if let Feature::Cylinder { rim, height } = &feature {
            self.hole = step_geometry::wall_faces_out(scene, self.part, rim).map(|out| !out);
            self.same = index.features.iter().filter(|f| matches!(f, Feature::Cylinder { rim: r, height: h }
                if (r.radius - rim.radius).abs() <= rim.radius * 1e-4 && (h.abs() - height.abs()).abs() <= height.abs() * 1e-3)).count();
        }
        self.feature = Some(feature);
    }

    fn near_rim(&self, rim: &Circle, height: f64) -> Circle {
        let far = add(rim.center, mul(rim.normal(), height));
        let nearer = self.hit.map(|h| h.point.map(f64::from))
            .is_some_and(|p| length(sub(p, far)) < length(sub(p, rim.center)));
        Circle { center: if nearer { far } else { rim.center }, ..rim.clone() }
    }

    /// Positions no longer hold; the part still does.
    pub fn forget_place(&mut self) {
        *self = Self {
            hit: None, part: self.part, feature: None, plane: None, area: None, outline: Vec::new(), hole: None, same: 0, exact: false,
        };
    }

    pub fn outline(&self) -> &[Vec<P>] {
        &self.outline
    }

    pub fn located(&self) -> bool {
        self.feature.is_some() || self.plane.is_some() || self.hit.is_some()
    }

    pub fn exact(&self) -> bool {
        self.exact
    }

    /// A name, its leading value, and further rows. None when only the part is known.
    pub fn facts(&self) -> Option<(&'static str, Fact, Vec<(&'static str, Fact)>)> {
        use Fact::*;
        let Some(feature) = &self.feature else {
            return self.area.map(|area| ("Flat face", Area(area), Vec::new()));
        };
        Some(match feature {
            Feature::Cylinder { rim, height } => {
                let (name, size) = match self.hole {
                    Some(true) => ("Hole", "Depth"),
                    Some(false) => ("Shaft", "Length"),
                    None => ("Cylinder", "Length"),
                };
                let mut rows = vec![(size, Length(height.abs()))];
                if self.same > 1 {
                    rows.push(("Same size", Count(self.same)));
                }
                (name, Diameter(rim.radius * 2.), rows)
            }
            Feature::Circle(c) if full(c) => ("Circle", Diameter(c.radius * 2.), Vec::new()),
            Feature::Circle(c) => ("Arc", Radius(c.radius), vec![("Length", Length(feature.length()))]),
            Feature::Line { .. } => ("Edge", Length(feature.length()), Vec::new()),
            Feature::Curve { .. } => ("Curved edge", Length(feature.length()), Vec::new()),
        })
    }

    fn shape(&self) -> Option<Shape> {
        let hit = self.hit.map(|h| h.point.map(f64::from));
        Some(match &self.feature {
            Some(Feature::Cylinder { rim, height }) => {
                // Two holes in one face compare at that face, whatever their depths.
                Shape::Round { center: self.near_rim(rim, *height).center, axis: unit(rim.normal())?, radius: rim.radius }
            }
            Some(Feature::Circle(c)) => Shape::Round { center: c.center, axis: unit(c.normal())?, radius: c.radius },
            Some(Feature::Line { a, b }) => Shape::Line(*a, *b),
            Some(Feature::Curve { .. }) => Shape::Point(hit?),
            None => match self.plane {
                Some(plane) => Shape::Flat(plane),
                None => Shape::Point(hit?),
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fact {
    Length(f64),
    Diameter(f64),
    Radius(f64),
    Area(f64),
    Count(usize),
}

impl Fact {
    pub fn text(self, scale: f64, unit: &str) -> String {
        match self {
            Self::Length(v) => format!("{:.3} {unit}", v * scale),
            Self::Diameter(v) => format!("Ø {:.3} {unit}", v * scale),
            Self::Radius(v) => format!("R {:.3} {unit}", v * scale),
            Self::Area(v) => format!("{:.2} {unit}²", v * scale * scale),
            Self::Count(n) => format!("{n} in this part"),
        }
    }
}

fn borders(wall: &Feature, circle: &Circle) -> bool {
    let Feature::Cylinder { rim, height } = wall else { return false };
    let near = circle.radius * 1e-3;
    (rim.radius - circle.radius).abs() <= near
        && [rim.center, add(rim.center, mul(rim.normal(), *height))].iter().any(|&end| length(sub(end, circle.center)) <= near)
}

fn away(from: P, plane: &Plane) -> (f64, P) {
    let offset = dot(from, plane.normal) - plane.offset;
    (offset.abs(), sub(from, mul(plane.normal, offset)))
}

fn degrees(sine: f64, cosine: f64) -> Value {
    Value::Angle(sine.atan2(cosine.abs()).to_degrees())
}

pub fn relate(first: &Item, second: &Item) -> Option<Relation> {
    let exact = first.exact && second.exact;
    let tol = tolerance(exact);
    let done = |label, value, ends, rows| Some(Relation { label, value, ends, rows, exact });
    use Shape::*;
    let (a, b) = (first.shape()?, second.shape()?);
    // Handle each unordered combination once, keeping the ends in click order.
    if let (Some(a), Some(b)) = (&first.feature, &second.feature) {
        if matches!(a, Feature::Curve { .. }) || matches!(b, Feature::Curve { .. }) {
            // Free-form edges are sampled, so their gap is never exact.
            let gap = edges::gap(a, b);
            return Some(Relation { label: "Nearest gap", value: Value::Length(gap.distance), ends: [gap.a, gap.b], rows: Vec::new(), exact: false });
        }
    }
    let flip = |r: Option<Relation>| r.map(|mut r| { r.ends.reverse(); r });
    match (a, b) {
        (Round { center: c, axis: u, radius: r }, Round { center: d, axis: v, radius: s }) => {
            let across = sub(d, c);
            let sine = length(cross(u, v));
            if sine > tol {
                return done("Between centres", Value::Length(length(across)), [c, d], vec![("Angle", degrees(sine, dot(u, v)))]);
            }
            let along = dot(across, u);
            let side = sub(across, mul(u, along));
            let apart = length(side);
            let small = (r + s) * tol.max(1e-6);
            if apart <= small {
                return done("On one axis", Value::Length(along.abs()), [c, d], Vec::new());
            }
            let mut rows = Vec::new();
            if apart > r + s {
                rows.push(("Edge to edge", Value::Length(apart - r - s)));
            }
            if along.abs() <= small {
                done("Between centres", Value::Length(apart), [c, d], rows)
            } else {
                rows.push(("Along the axis", Value::Length(along.abs())));
                done("Between axes", Value::Length(apart), [c, add(c, side)], rows)
            }
        }
        (Round { center, radius, .. }, Flat(plane)) => {
            let (apart, foot) = away(center, &plane);
            let rows = if apart > radius { vec![("Edge to face", Value::Length(apart - radius))] } else { Vec::new() };
            done("Centre to face", Value::Length(apart), [center, foot], rows)
        }
        (Round { center, radius, .. }, Line(p, q)) => {
            let along = unit(sub(q, p))?;
            let foot = add(p, mul(along, dot(sub(center, p), along)));
            let apart = length(sub(center, foot));
            let rows = if apart > radius { vec![("Edge to edge", Value::Length(apart - radius))] } else { Vec::new() };
            done("Centre to edge", Value::Length(apart), [center, foot], rows)
        }
        (Flat(p), Flat(q)) => {
            let (from, to) = (first.hit?.point.map(f64::from), second.hit?.point.map(f64::from));
            let sine = length(cross(p.normal, q.normal));
            if sine > tol {
                return done("Between faces", degrees(sine, dot(p.normal, q.normal)), [from, to], Vec::new());
            }
            let from = away(from, &p).1;
            let (apart, foot) = away(from, &q);
            done("Between faces", Value::Length(apart), [from, foot], Vec::new())
        }
        (Line(p, q), Flat(plane)) => {
            let along = unit(sub(q, p))?;
            let sine = dot(along, plane.normal).abs();
            if sine > tol {
                let to = second.hit?.point.map(f64::from);
                let cosine = (1. - sine * sine).max(0.).sqrt();
                return done("Edge to face", degrees(sine, cosine), [mul(add(p, q), 0.5), to], Vec::new());
            }
            let middle = mul(add(p, q), 0.5);
            let (apart, foot) = away(middle, &plane);
            done("Edge to face", Value::Length(apart), [middle, foot], Vec::new())
        }
        (Line(..), Line(..)) => {
            let gap = edges::gap(first.feature.as_ref()?, second.feature.as_ref()?);
            let angle = gap.angle.map(Value::Angle);
            let size = first.feature.as_ref()?.length().max(second.feature.as_ref()?.length());
            match angle {
                Some(angle) if gap.distance <= size * 1e-6 => done("Between edges", angle, [gap.a, gap.b], Vec::new()),
                _ => done("Between edges", Value::Length(gap.distance), [gap.a, gap.b], angle.map(|v| ("Angle", v)).into_iter().collect()),
            }
        }
        (Point(p), Flat(plane)) => {
            let (apart, foot) = away(p, &plane);
            done("Point to face", Value::Length(apart), [p, foot], Vec::new())
        }
        (Point(p), Point(q)) => done("Between points", Value::Length(length(sub(q, p))), [p, q], Vec::new()),
        (Point(p), Round { center, .. }) => done("Point to centre", Value::Length(length(sub(center, p))), [p, center], Vec::new()),
        (Point(p), Line(a, b)) => {
            let along = unit(sub(b, a))?;
            let foot = add(a, mul(along, dot(sub(p, a), along)));
            done("Point to edge", Value::Length(length(sub(foot, p))), [p, foot], Vec::new())
        }
        (Flat(_), Round { .. } | Line(..) | Point(_)) | (Line(..), Round { .. } | Point(_)) | (Round { .. }, Point(_)) => {
            flip(relate(second, first))
        }
    }
}

/// What clicks collect while Measure is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Probe {
    #[default]
    Auto,
    Points,
    Angle,
}

/// One or two items, in click order.
#[derive(Default)]
pub struct Inspect {
    pub probe: Probe,
    points: Vec<P>,
    items: Vec<Item>,
    relation: Option<Relation>,
}

impl Inspect {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn relation(&self) -> Option<&Relation> {
        self.relation.as_ref()
    }

    pub fn clear(&mut self) {
        *self = Self { probe: self.probe, ..Self::default() };
    }

    pub fn start(&mut self, probe: Probe) {
        *self = Self { probe, ..Self::default() };
    }

    pub fn points(&self) -> &[P] {
        &self.points
    }

    pub fn prompt(&self) -> &'static str {
        match (self.probe, self.points.len()) {
            (Probe::Auto, _) if self.items.len() == 1 => "Click a second thing",
            (Probe::Auto, _) => "Click two things",
            (Probe::Points, 1) => "Click the second point",
            (Probe::Points, _) => "Click two points",
            (Probe::Angle, 1) => "Click the corner",
            (Probe::Angle, 2) => "Click the third point",
            (Probe::Angle, _) => "Click three points",
        }
    }

    /// With Measure open, a second plain click completes the pair.
    pub fn wants_second(&self) -> bool {
        self.probe == Probe::Auto && self.items.len() == 1 && self.items[0].located()
    }

    pub fn add_point(&mut self, p: P) {
        let wanted = if self.probe == Probe::Angle { 3 } else { 2 };
        if self.points.len() >= wanted {
            self.points.clear();
        }
        self.items.clear();
        self.points.push(p);
        self.relation = match self.points.as_slice() {
            &[a, b] if wanted == 2 => {
                let d = sub(b, a).map(|v| Value::Length(v.abs()));
                Some(Relation {
                    label: "Between points", value: Value::Length(length(sub(b, a))), ends: [a, b],
                    rows: vec![("Along X", d[0]), ("Along Y", d[1]), ("Along Z", d[2])], exact: false,
                })
            }
            &[a, b, c] => {
                let (u, v) = (sub(a, b), sub(c, b));
                let value = Value::Angle(length(cross(u, v)).atan2(dot(u, v)).to_degrees());
                Some(Relation { label: "Angle", value, ends: [b, b], rows: Vec::new(), exact: false })
            }
            _ => None,
        };
    }

    /// A model axis and point for a cut that shows what was clicked: along a
    /// hole, or across a face. Prefers the cut that faces the viewer.
    pub fn cut_through(&self, toward: [f32; 3]) -> Option<(usize, P)> {
        let (along, at) = match self.items.first()?.shape()? {
            Shape::Round { center, axis, .. } => (axis, center),
            Shape::Flat(plane) => (plane.normal, self.items[0].hit?.point.map(f64::from)),
            _ => return None,
        };
        (0..3).filter(|&i| along[i].abs() < 1e-3)
            .max_by(|&a, &b| toward[a].abs().total_cmp(&toward[b].abs()))
            .map(|i| (i, at))
    }

    pub fn put(&mut self, item: Item, additive: bool) {
        if additive && self.items.first().is_some_and(Item::located) {
            self.items.truncate(1);
        } else {
            self.items.clear();
        }
        self.items.push(item);
        self.update();
    }

    pub fn refine_last(&mut self, scene: &Scene, index: &Index, edge: Option<Feature>, wall: Option<Feature>) {
        if let Some(item) = self.items.last_mut() {
            item.refine(scene, index, edge, wall);
        }
        self.update();
    }

    fn update(&mut self) {
        self.relation = match self.items.as_slice() {
            [a, b] => relate(a, b),
            _ => None,
        };
    }

    /// Follow a part chosen elsewhere, such as the parts list or a pane.
    pub fn follow(&mut self, selected: Option<usize>) {
        let current = self.items.first().map(|item| item.part);
        match selected {
            Some(id) if current != Some(Some(id)) => {
                self.clear();
                self.items.push(Item {
                    hit: None, part: Some(id), feature: None, plane: None, area: None, outline: Vec::new(), hole: None, same: 0, exact: false,
                });
            }
            None if current.is_some_and(|part| part.is_some()) => self.clear(),
            _ => (),
        }
    }

    pub fn forget_places(&mut self) {
        self.items.truncate(1);
        self.items.iter_mut().for_each(Item::forget_place);
        self.relation = None;
        self.points.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn item(feature: Option<Feature>, plane: Option<Plane>, at: [f32; 3]) -> Item {
        Item {
            hit: Some(Hit { point: at, component: None, normal: None }),
            part: None, feature, plane, area: None, outline: Vec::new(), hole: None, same: 0, exact: true,
        }
    }
    fn rim(center: P, radius: f64) -> Circle {
        Circle { center, u: [1., 0., 0.], v: [0., 1., 0.], radius, start: 0., sweep: TAU, deviation: 0., samples: 0, exact: false, step: 0. }
    }
    fn hole(x: f64, radius: f64, depth: f64) -> Item {
        item(Some(Feature::Cylinder { rim: rim([x, 0., 0.], radius), height: -depth }), None, [x as f32, 0., 0.])
    }
    fn face(normal: P, offset: f64, at: [f32; 3]) -> Item {
        item(None, Plane::new(normal, offset), at)
    }
    fn line(a: P, b: P) -> Item {
        item(Some(Feature::Line { a, b }), None, a.map(|v| v as f32))
    }
    fn value(r: &Relation) -> f64 {
        match r.value { Value::Length(v) | Value::Angle(v) => v }
    }
    fn check(a: &Item, b: &Item, label: &str, expected: f64) -> Relation {
        for (a, b) in [(a, b), (b, a)] {
            let r = relate(a, b).unwrap();
            assert_eq!(r.label, label);
            assert!((value(&r) - expected).abs() < 1e-9, "{label}: {r:?}");
        }
        relate(a, b).unwrap()
    }

    #[test]
    fn hole_spacing_ignores_depth_and_reports_the_wall_between() {
        let r = check(&hole(0., 1., 3.), &hole(31., 2., 8.), "Between centres", 31.);
        assert_eq!(r.rows, [("Edge to edge", Value::Length(28.))]);
        assert_eq!(r.ends, [[0.; 3], [31., 0., 0.]]);
        // A step along the axis does not lengthen the spacing.
        let mut deeper = hole(31., 2., 8.);
        deeper.feature = Some(Feature::Cylinder { rim: rim([31., 0., 5.], 2.), height: 1. });
        let r = check(&hole(0., 1., 3.), &deeper, "Between axes", 31.);
        assert!(r.rows.contains(&("Along the axis", Value::Length(5.))));
        assert_eq!(r.ends[1], [31., 0., 0.]);
        let mut bore = hole(0., 5., 2.);
        bore.feature = Some(Feature::Circle(rim([0., 0., 7.], 5.)));
        check(&hole(0., 1., 3.), &bore, "On one axis", 7.);
    }

    #[test]
    fn holes_faces_and_edges_measure_square_to_each_other() {
        let side = face([1., 0., 0.], 10., [10., 4., -2.]);
        let r = check(&hole(3., 1., 3.), &side, "Centre to face", 7.);
        assert_eq!(r.rows, [("Edge to face", Value::Length(6.))]);
        let edge = line([10., -5., 0.], [10., 5., 0.]);
        check(&hole(3., 1., 3.), &edge, "Centre to edge", 7.);
        check(&edge, &face([1., 0., 0.], 4., [4., 0., 0.]), "Edge to face", 6.);
        check(&edge, &face([0., 1., 0.], 4., [0., 4., 0.]), "Edge to face", 90.);
    }

    #[test]
    fn faces_give_a_distance_when_parallel_and_an_angle_otherwise() {
        // The two clicks are far apart sideways; only the separation counts.
        let top = face([0., 0., 1.], 9., [50., 0., 9.]);
        check(&top, &face([0., 0., -1.], -2., [0., 7., 2.]), "Between faces", 7.);
        check(&top, &face([1., 0., 1.], 0., [0.; 3]), "Between faces", 45.);
    }

    #[test]
    fn touching_edges_give_their_angle() {
        let a = line([0.; 3], [10., 0., 0.]);
        check(&a, &line([0.; 3], [0., 5., 0.]), "Between edges", 90.);
        check(&a, &line([0., 4., 0.], [10., 4., 0.]), "Between edges", 4.);
    }

    #[test]
    fn points_give_a_distance_with_offsets_and_a_corner_angle() {
        let mut inspect = Inspect::default();
        inspect.start(Probe::Points);
        inspect.add_point([1., 1., 1.]);
        assert!(inspect.relation().is_none());
        inspect.add_point([4., 5., 1.]);
        let r = inspect.relation().unwrap();
        assert_eq!(r.value, Value::Length(5.));
        assert_eq!(r.rows[1], ("Along Y", Value::Length(4.)));
        inspect.add_point([0.; 3]);
        assert!(inspect.points().len() == 1 && inspect.relation().is_none(), "a third click starts over");
        inspect.start(Probe::Angle);
        for p in [[2., 0., 0.], [0.; 3], [0., 3., 0.]] { inspect.add_point(p); }
        assert!((value(inspect.relation().unwrap()) - 90.).abs() < 1e-9);
        inspect.clear();
        assert_eq!(inspect.probe, Probe::Angle, "clearing keeps the chosen kind");
    }

    #[test]
    fn a_cut_runs_along_the_clicked_hole_and_faces_the_viewer() {
        let mut inspect = Inspect::default();
        assert!(inspect.cut_through([1., 0., 0.]).is_none());
        inspect.put(hole(15.5, 1., 3.), false);
        assert_eq!(inspect.cut_through([0.6, 0.3, 0.7]), Some((0, [15.5, 0., 0.])));
        assert_eq!(inspect.cut_through([0.1, 0.9, 0.7]).unwrap().0, 1);
        inspect.put(face([0., 0., 1.], 9., [50., 2., 9.]), false);
        assert_eq!(inspect.cut_through([0.6, 0.3, 0.7]), Some((0, [50., 2., 9.])));
    }

    #[test]
    fn a_second_click_compares_and_a_plain_click_starts_over() {
        let mut inspect = Inspect::default();
        inspect.put(hole(0., 1., 3.), true);
        assert_eq!(inspect.items().len(), 1);
        inspect.put(hole(31., 1., 3.), true);
        assert!((value(inspect.relation().unwrap()) - 31.).abs() < 1e-9);
        inspect.put(hole(10., 1., 3.), true);
        assert_eq!(inspect.items().len(), 2);
        assert!((value(inspect.relation().unwrap()) - 10.).abs() < 1e-9);
        inspect.put(hole(5., 1., 3.), false);
        assert!(inspect.items().len() == 1 && inspect.relation().is_none());
        // A part picked from the list has no place to measure from.
        inspect.follow(Some(4));
        assert!(inspect.items()[0].facts().is_none());
        inspect.put(hole(5., 1., 3.), true);
        assert_eq!(inspect.items().len(), 1);
        inspect.follow(None);
        assert_eq!(inspect.items().len(), 1, "a single body has no part to lose");
    }
}
