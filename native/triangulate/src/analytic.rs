//! Optional, body-local STEP provenance. A span describes the samples of a
//! trimmed EDGE_CURVE in the actual tessellation (including loop wraparound).
//! Repeated placements share all geometry; no triangles or sample arrays survive.
use crate::triangulate::{axis2_placement_3d, vertex_point};
use nalgebra_glm::{DMat4, DVec3, DVec4};
use std::{collections::HashMap, f64::consts::TAU, ops::Range, sync::Arc};
use step::{
    ap214::{AdvancedFace_, Axis2Placement3d, EdgeCurve_, Entity},
    id::Id,
    step_file::StepFile,
};

type P = [f64; 3];
fn xyz(v: DVec3) -> P {
    [v.x, v.y, v.z]
}

#[derive(Clone)]
pub struct Placement {
    pub geometry: Arc<Geometry>,
    /// Body-local to world transform, retained exactly in the desktop STEP cache.
    pub matrix: DMat4,
}
impl Placement {
    pub fn point(&self, [x, y, z]: P) -> P {
        xyz((self.matrix * DVec4::new(x, y, z, 1.)).xyz())
    }
    pub fn vector(&self, [x, y, z]: P) -> P {
        xyz((self.matrix * DVec4::new(x, y, z, 0.)).xyz())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub first: u32,
    pub last: u32,
    pub segments: u32,
}
#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub span: Span,
    pub ends: [P; 2],
}
#[derive(Clone, Copy, Debug)]
pub struct ArcEdge {
    pub span: Span,
    pub center: P,
    pub axis: P,
    pub radius: f64,
    /// Original trim vertices, ordered for a positive sweep about axis.
    pub ends: [P; 2],
    pub sweep: f64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Edge {
    Line(u32),
    Arc(u32),
}

pub struct Face {
    pub origin: P,
    pub axis: P,
    pub edges: Range<usize>,
    /// Number of declared bounds, including any unsupported vertex-only loops.
    pub bounds: usize,
}
pub struct Cylinder {
    pub face: Face,
    pub radius: f64,
    /// Material lies inside, as on a shaft. False for the wall of a hole.
    pub outward: bool,
}
#[derive(Default)]
pub struct Geometry {
    pub lines: Vec<Line>,
    pub arcs: Vec<ArcEdge>,
    pub boundaries: Vec<Edge>,
    pub planes: Vec<Face>,
    pub cylinders: Vec<Cylinder>,
}

// Transient, indexed relative to a face so parallel chunk reduction needs no
// rebasing. Only successful faces contribute to the placed body's metadata.
pub(crate) struct Trace {
    pub face: usize,
    pub vertices: usize,
    pub closed: bool,
    pub edges: Vec<(usize, Span)>,
}

// Do not attribute the tessellator's fallback axis to invalid STEP data.
fn frame(s: &StepFile, id: Axis2Placement3d) -> Option<(DVec3, DVec3)> {
    if let Some(direction) = s.entity(id)?.axis {
        let r = &s.entity(direction)?.direction_ratios;
        let norm = r.iter().map(|x| x * x).sum::<f64>();
        if r.len() != 3 || !(norm > 0. && norm.is_finite()) {
            return None;
        }
    }
    let (origin, axis, _) = axis2_placement_3d(s, id);
    origin
        .iter()
        .all(|x| x.is_finite())
        .then_some((origin, axis))
}

pub(crate) fn unwrap_curve<'a>(
    s: &StepFile<'a>,
    mut curve: step::ap214::Curve<'a>,
) -> Option<step::ap214::Curve<'a>> {
    // Malformed surface/seam wrappers can reference themselves or each other.
    // Bound the walk without allocating a visited set for every ordinary edge.
    let mut depth = 0;
    loop {
        if depth == 32 {
            return None;
        }
        depth += 1;
        curve = match s.0.get(curve.0)? {
            Entity::SurfaceCurve(v) => v.curve_3d,
            Entity::SeamCurve(v) => v.curve_3d,
            _ => return Some(curve),
        };
    }
}

fn edge(s: &StepFile, id: usize, span: Span, g: &mut Geometry) -> Option<Edge> {
    let e = s.entity(Id::<EdgeCurve_>::new(id))?;
    let curve = unwrap_curve(s, e.edge_geometry)?;
    // These endpoints and circle placements have already been read successfully
    // by the tessellator. A LINE's defining vector, however, was not needed there.
    let a = vertex_point(s, e.edge_start);
    let b = vertex_point(s, e.edge_end);
    if !a.iter().chain(b.iter()).all(|x| x.is_finite()) {
        return None;
    }
    match s.0.get(curve.0)? {
        Entity::Line(l) if span.segments == 1 => {
            let p = &s.entity(l.pnt)?.coordinates;
            let v = s.entity(l.dir)?;
            let d = &s.entity(v.orientation)?.direction_ratios;
            if p.len() != 3 || d.len() != 3 || !v.magnitude.0.is_finite() || v.magnitude.0 <= 0. {
                return None;
            }
            let origin = DVec3::new(p[0].0, p[1].0, p[2].0);
            let dir = DVec3::new(d[0], d[1], d[2]).normalize();
            let length = (b - a).norm();
            let tol = length * 1e-7 + (origin.norm() + a.norm() + b.norm()) * 1e-14;
            if !(length > 0.
                && ((b - a).dot(&dir) > 0.) == e.same_sense
                && (a - origin).cross(&dir).norm() <= tol
                && (b - origin).cross(&dir).norm() <= tol)
            {
                return None;
            }
            let key = Edge::Line(g.lines.len() as u32);
            g.lines.push(Line {
                span,
                ends: [xyz(a), xyz(b)],
            });
            Some(key)
        }
        Entity::Circle(c) => {
            let (center, axis) = frame(s, c.position.cast())?;
            let radius = c.radius.0 .0 .0;
            if !radius.is_finite() || radius <= 0. {
                return None;
            }
            let radial = |p: DVec3| {
                let d = p - center;
                let z = d.dot(&axis);
                let r = d - axis * z;
                let tol = radius * 1e-7 + center.norm() * 1e-14;
                (z.abs() <= tol && (r.norm() - radius).abs() <= tol).then(|| r.normalize())
            };
            let (u, v) = if e.same_sense {
                (radial(a)?, radial(b)?)
            } else {
                (radial(b)?, radial(a)?)
            };
            let sweep = if e.edge_start == e.edge_end {
                TAU
            } else {
                axis.dot(&u.cross(&v)).atan2(u.dot(&v)).rem_euclid(TAU)
            };
            if !sweep.is_finite() || sweep <= 1e-10 {
                return None;
            }
            let key = Edge::Arc(g.arcs.len() as u32);
            g.arcs.push(ArcEdge {
                span,
                center: xyz(center),
                axis: xyz(axis),
                radius,
                ends: if e.same_sense {
                    [xyz(a), xyz(b)]
                } else {
                    [xyz(b), xyz(a)]
                },
                sweep,
            });
            Some(key)
        }
        _ => None,
    }
}

impl Geometry {
    pub(crate) fn collect(s: &StepFile, traces: Vec<Trace>) -> Self {
        let mut g = Self::default();
        let mut ids = HashMap::new();
        let mut base = 0;
        for trace in traces {
            let offset = base;
            base += trace.vertices;
            let start = g.boundaries.len();
            let mut complete = !trace.edges.is_empty();
            for (id, mut span) in trace.edges {
                span.first += offset as u32;
                span.last += offset as u32;
                if let Some(e) = *ids.entry(id).or_insert_with(|| edge(s, id, span, &mut g)) {
                    g.boundaries.push(e);
                } else {
                    complete = false;
                }
            }
            if complete {
                let edges = start..g.boundaries.len();
                let face = |position, bounds| {
                    let (p, n) = frame(s, position)?;
                    Some(Face {
                        origin: xyz(p),
                        axis: xyz(n),
                        edges: edges.clone(),
                        bounds,
                    })
                };
                if let Some(f) = s.entity(Id::<AdvancedFace_>::new(trace.face)) {
                    match &s[f.face_geometry] {
                        Entity::Plane(p) => {
                            if let Some(plane) = face(p.position, f.bounds.len()) {
                                g.planes.push(plane);
                                continue;
                            }
                        }
                        Entity::CylindricalSurface(c) => {
                            if let Some(face) = face(c.position, f.bounds.len()) {
                                g.cylinders.push(Cylinder {
                                    face,
                                    radius: c.radius.0 .0 .0,
                                    outward: f.same_sense,
                                });
                                continue;
                            }
                        }
                        _ => (),
                    }
                }
            }
            g.boundaries.truncate(start);
        }
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_surface_and_seam_wrappers_have_no_analytic_edge() {
        let s = StepFile::parse(
            b"DATA;#1=EDGE_CURVE('',#4,#5,#2,.T.);\
            #2=SURFACE_CURVE('',#3,(#6,#7),.PCURVE_S1.);\
            #3=SEAM_CURVE('',#2,(#6,#7),.PCURVE_S1.);ENDSEC;",
        );
        assert!(matches!(s.0[1], Entity::EdgeCurve(_)));
        assert!(matches!(s.0[2], Entity::SurfaceCurve(_)));
        assert!(matches!(s.0[3], Entity::SeamCurve(_)));
        let span = Span {
            first: 0,
            last: 1,
            segments: 1,
        };
        assert!(edge(&s, 1, span, &mut Geometry::default()).is_none());
    }
}
