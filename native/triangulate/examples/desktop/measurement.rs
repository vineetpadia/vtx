//! Physical values and anchors are kept in model units until display time.
use super::super::{
    dimensions::Value,
    model::Scene,
    picking::Hit,
    section::Plane,
    step_geometry,
    vec3::{add, cross, dot, length, mul, sub, P},
};
use super::{angle, distance, Camera, Feature, Mode, Tools};

type Point = [f32; 3];
fn point(p: P) -> Point {
    p.map(|v| v as f32)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Reading {
    pub label: &'static str,
    pub source: &'static str,
    pub value: Value,
    pub ends: [Point; 2],
}

fn mesh_plane(hit: Hit) -> Option<Plane> {
    Plane::through(hit.normal?.map(f64::from), hit.point.map(f64::from))
}

fn planes(
    first: Hit,
    second: Hit,
    point_first: bool,
    first_plane: Option<Plane>,
    second_plane: Option<Plane>,
) -> Option<Reading> {
    let source = match (point_first, first_plane, second_plane) {
        (true, _, Some(_)) => "Picked point to infinite STEP plane · approximate",
        (true, _, None) => "Picked point to mesh triangle plane · approximate",
        (false, Some(_), Some(_)) => "Analytic STEP planes · not finite-face clearance",
        (false, None, None) => "Mesh triangle planes · approximate, not face clearance",
        _ => "STEP and mesh planes · approximate, not face clearance",
    };
    let target = second_plane.or_else(|| mesh_plane(second))?;
    let n = target.normal;
    let mut a = first.point.map(f64::from);
    let mut offset = dot(a, n) - target.offset;
    if !point_first {
        let start = first_plane.or_else(|| mesh_plane(first))?;
        let m = start.normal;
        let sine = length(cross(m, n));
        let cosine = dot(m, n);
        // Only raster normals need the wider parallelism tolerance.
        let analytic = first_plane.is_some() && second_plane.is_some();
        let threshold = if analytic { 1e-12 } else { 0.001 };
        if sine > threshold {
            return Some(Reading {
                label: "Face angle",
                source,
                value: Value::Angle(sine.atan2(cosine.abs()).to_degrees()),
                ends: [first.point, second.point],
            });
        }
        // Correct the leader anchor, but never use a rounded pick to measure
        // two source planes. Opposite normals also reverse the signed offset.
        a = sub(a, mul(m, dot(a, m) - start.offset));
        offset = if analytic {
            cosine.signum() * start.offset - target.offset
        } else {
            dot(a, n) - target.offset
        };
    }
    Some(Reading {
        label: if point_first {
            "Point to plane"
        } else {
            "Plane separation"
        },
        source,
        value: Value::Length(offset.abs()),
        ends: [point(a), point(sub(a, mul(n, offset)))],
    })
}

impl Tools {
    pub fn face_pick(&mut self, hit: Option<Hit>, scene: &Scene) {
        self.pending = false;
        let point_first = self.mode == Mode::PointFace;
        let Some(hit) =
            hit.filter(|h| h.normal.is_some() || (point_first && self.first_face.is_none()))
        else {
            self.message = "Pick a visible mesh surface.".into();
            return;
        };
        self.message.clear();
        self.selected_edges.clear();
        self.selected = None;
        self.pair = None;
        self.hovered = None;
        self.face_result = None;
        self.history.clear_current();
        if let Some(first) = self.first_face.take() {
            self.face_result = planes(
                first,
                hit,
                point_first,
                self.first_plane.take(),
                step_geometry::plane_at(scene, hit),
            );
            if self.face_result.is_none() {
                self.message = "No usable surface normal here.".into();
            }
        } else {
            self.first_face = Some(hit);
            let details = if point_first {
                None
            } else {
                step_geometry::plane_details(scene, hit)
            };
            self.first_plane = details.map(|(plane, _)| plane);
            self.face_metrics = details.and_then(|(_, metrics)| metrics);
        }
        self.reading_changed = true;
    }

    pub fn smart_edges(&self) -> bool {
        self.mode == Mode::Smart && self.first_face.is_none()
    }

    fn is_step_feature(&self, feature: &Feature) -> bool {
        self.index.as_ref().is_some_and(|i| i.is_step(feature))
    }

    fn feature_source(&self, feature: &Feature) -> &'static str {
        let step = self.is_step_feature(feature);
        match feature {
            Feature::Line { .. } if step => "Analytic STEP line",
            Feature::Circle(_) if step => "Analytic STEP circle / arc",
            Feature::Cylinder { .. } if step => "Analytic STEP cylinder",
            Feature::Circle(c) if c.exact => "Exact DXF circle / arc",
            Feature::Circle(_) => "Fitted mesh circle / arc · approximate",
            Feature::Cylinder { .. } => "Fitted mesh cylinder · approximate",
            _ => "Mesh edge · approximate",
        }
    }

    pub(super) fn reading(&self) -> Option<Reading> {
        let length = |label, value, ends, source| {
            Some(Reading {
                label,
                source,
                value: Value::Length(value),
                ends,
            })
        };
        match self.mode {
            Mode::Smart if self.selected.is_none() => self.face_result,
            Mode::Faces | Mode::PointFace => self.face_result,
            Mode::Distance if self.points.len() == 2 => {
                let (a, b) = (self.points[0], self.points[1]);
                length(
                    "Distance",
                    distance(a, b),
                    [a, b],
                    "Picked points · approximate",
                )
            }
            Mode::Angle if self.points.len() == 3 => {
                let (a, b, c) = (self.points[0], self.points[1], self.points[2]);
                Some(Reading {
                    label: "Angle",
                    source: "Picked points · approximate",
                    value: Value::Angle(angle(a, b, c)?),
                    ends: [b, b],
                })
            }
            Mode::Diameter => {
                let feature = self.selected.as_ref()?;
                let c = feature.circle()?;
                length(
                    "Diameter",
                    c.radius * 2.,
                    [
                        point(c.at(c.start)),
                        point(c.at(c.start + std::f64::consts::PI)),
                    ],
                    self.feature_source(feature),
                )
            }
            Mode::Edge | Mode::Smart => {
                if let Some(pair) = &self.pair {
                    let [a, b] = self.selected_edges.as_slice() else {
                        return None;
                    };
                    let (label, source) = if pair.curved {
                        ("Approx. gap", "Sampled edge paths · approximate")
                    } else {
                        match (self.is_step_feature(a), self.is_step_feature(b)) {
                            (true, true) => ("Minimum gap", "Two analytic STEP line segments"),
                            (false, false) => ("Approx. gap", "Mesh segments · approximate"),
                            _ => ("Approx. gap", "STEP and mesh segments · approximate"),
                        }
                    };
                    return length(label, pair.distance, [point(pair.a), point(pair.b)], source);
                }
                let f = self.selected.as_ref()?;
                let source = self.feature_source(f);
                let ends = match f {
                    Feature::Line { a, b } => [point(*a), point(*b)],
                    Feature::Curve { points } => [point(*points.first()?), point(*points.last()?)],
                    Feature::Circle(c) => [point(c.at(c.start)), point(c.at(c.start + c.sweep))],
                    Feature::Cylinder { rim, height } => {
                        let a = rim.at(rim.start);
                        let b = add(a, mul(rim.normal(), *height));
                        return length("Cylinder height", f.length(), [point(a), point(b)], source);
                    }
                };
                length("Edge length", f.length(), ends, source)
            }
            _ => None,
        }
    }

    pub(super) fn refresh_reading(&mut self, camera: &Camera) {
        if !std::mem::take(&mut self.reading_changed) {
            return;
        }
        if let Some(r) = self.reading() {
            self.history.record(r.label, r.value, Some(r.ends), camera);
        } else {
            self.history.clear_current();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hit(point: Point, normal: Point) -> Hit {
        Hit {
            point,
            normal: Some(normal),
            component: None,
        }
    }
    #[test]
    fn separation_uses_plane_not_click_distance() {
        let a = hit([1., 2., 7.], [0., 0., -1.]);
        let b = hit([10., 9., 2.], [0., 0., 1.]);
        let r = planes(a, b, false, None, None).unwrap();
        assert!(r.source.contains("Mesh"));
        assert_eq!(r.value, Value::Length(5.));
        assert_eq!(r.ends[1], [1., 2., 2.]);
    }
    #[test]
    fn point_and_face_modes_interpret_the_same_hits_differently() {
        let a = hit([3., 0., 0.], [0., 1., 0.]);
        let b = hit([0., 0., 0.], [1., 0., 0.]);
        assert_eq!(
            planes(a, b, false, None, None).unwrap().value,
            Value::Angle(90.)
        );
        assert_eq!(
            planes(a, b, true, None, None).unwrap().value,
            Value::Length(3.)
        );
        assert!(planes(a, hit([0.; 3], [0.; 3]), true, None, None).is_none());
    }

    #[test]
    fn step_separation_uses_signed_offsets_even_when_picks_round_together() {
        let a = hit([0., 0., 1e7], [0., 0., -1.]);
        let b = hit([3., 4., 1e7], [0., 0., 1.]);
        let start = Plane::new([0., 0., -1.], -10_000_000.125);
        let target = Plane::new([0., 0., 1.], 10_000_000.375);
        let r = planes(a, b, false, start, target).unwrap();
        assert_eq!(r.value, Value::Length(0.25));
        assert!(r.source.contains("Analytic STEP"));
        let r = planes(a, b, true, start, target).unwrap();
        assert_eq!(r.value, Value::Length(0.375));
        assert!(r.source.contains("Picked point"));
        for (first, second, distance) in [(start, None, 0.125), (None, target, 0.375)] {
            let r = planes(a, b, false, first, second).unwrap();
            assert_eq!(r.value, Value::Length(distance));
            assert!(r.source.contains("approximate"));
        }
    }

    #[test]
    fn exact_dxf_diameter_does_not_make_a_sampled_gap_exact() {
        let mut tools = Tools::default();
        let circle = |exact| {
            Feature::Circle(super::super::super::features::Circle {
                center: [0.; 3],
                u: [1., 0., 0.],
                v: [0., 1., 0.],
                radius: 1.,
                start: 0.,
                sweep: std::f64::consts::TAU,
                deviation: 0.,
                samples: 16,
                exact,
                step: 0.,
            })
        };
        tools.mode = Mode::Diameter;
        tools.selected = Some(circle(false));
        assert!(tools.reading().unwrap().source.contains("Fitted"));
        tools.selected = Some(circle(true));
        assert!(tools.reading().unwrap().source.contains("Exact DXF"));
        tools.mode = Mode::Edge;
        let line = Feature::Line {
            a: [2., 0., 0.],
            b: [3., 0., 0.],
        };
        tools.pair = Some(super::super::edges::gap(&line, &circle(true)));
        tools.selected_edges = vec![line, circle(true)];
        assert!(tools.reading().unwrap().source.contains("approximate"));
    }

    #[test]
    fn slight_step_tilt_is_not_parallel_despite_identical_raster_normals() {
        let a = hit([0.; 3], [0., 0., 1.]);
        let b = hit([0., 0., 1.], [0., 0., 1.]);
        let start = Plane::new([0., 0., 1.], 0.);
        let target = Plane::new([1e-5, 0., 1.], 1.);
        let r = planes(a, b, false, start, target).unwrap();
        let Value::Angle(angle) = r.value else {
            panic!("expected an angle")
        };
        assert!((angle - 1e-5_f64.atan().to_degrees()).abs() < 1e-12);
    }
}
