use std::collections::{HashMap, HashSet};
use std::convert::TryInto;

use nalgebra_glm as glm;
use glm::{DVec3, DVec4, DMat4, U32Vec3};
use log::{info, warn, error};

#[cfg(feature = "rayon")]
use rayon::prelude::*;

use step::{
    ap214, ap214::*, step_file::{FromEntity, StepFile}, id::Id, ap214::Entity,
};
use crate::{
    Error,
    analytic::{Geometry, Placement, Span, Trace},
    curve::Curve,
    mesh, mesh::{Mesh, Triangle},
    stats::Stats,
    surface::Surface
};
use nurbs::{BSplineSurface, SampledCurve, SampledSurface, NURBSSurface, KnotVector};

const UNSTYLED: DVec3 = DVec3::new(-1.0, -1.0, -1.0);
const DEFAULT_COLOR: DVec3 = DVec3::new(0.5, 0.5, 0.5);

type SurfaceColors = HashMap<usize, (bool, DVec3)>;

fn surface_colors(s: &StepFile) -> SurfaceColors {
    let mut colors = SurfaceColors::new();
    for entity in &s.0 {
        let (target, assignments, overriding) = match entity {
            Entity::StyledItem(item) => (item.item.0, &item.styles, false),
            Entity::OverRidingStyledItem(item) => (item.item.0, &item.styles, true),
            _ => continue,
        };
        if !overriding && colors.get(&target).is_some_and(|&(overridden, _)| overridden) {
            continue;
        }
        if let Some(color) = assignments.iter().find_map(|&assignment| presentation_style_color(s, assignment)) {
            colors.insert(target, (overriding, color));
        }
    }
    colors
}

fn surface_color(colors: &SurfaceColors, id: usize) -> Option<DVec3> {
    colors.get(&id).map(|&(_, color)| color)
}

fn representation_items<'a>(entity: &'a Entity<'a>) -> Option<&'a [RepresentationItem<'a>]> {
    match entity {
        Entity::AdvancedBrepShapeRepresentation(rep) => Some(&rep.items),
        Entity::ShapeRepresentation(rep) => Some(&rep.items),
        Entity::ManifoldSurfaceShapeRepresentation(rep) => Some(&rep.items),
        _ => None,
    }
}

/// `TransformStack` is a mapping of representations to transformed children.
type TransformStack<'a> =
    HashMap<Representation<'a>, Vec<(Representation<'a>, DMat4, usize)>>;
fn build_transform_stack<'a>(s: &'a StepFile, flip: bool) -> TransformStack<'a> {
    // Store a map of parent -> (child, transform)
    let mut transform_stack: HashMap<_, Vec<_>> = HashMap::new();
    for (entity, r) in s.0.iter().enumerate()
        .filter_map(|(i, e)|
            Some((i, RepresentationRelationshipWithTransformation_::try_from_entity(e)?)))
    {
        let (a, b) = if flip {
            (r.rep_2, r.rep_1)
        } else {
            (r.rep_1, r.rep_2)
        };
        let mut mat = item_defined_transformation(s, r.transformation_operator.cast());
        if flip {
            mat = mat.try_inverse().expect("Could not invert transform matrix");
        }

        transform_stack.entry(b)
            .or_default()
            .push((a, mat, entity));
    }
    transform_stack
}

fn transform_stack_roots<'a>(transform_stack: &TransformStack<'a>) -> Vec<Representation<'a>> {
    let children: HashSet<_> = transform_stack
        .values()
        .flat_map(|v| v.iter())
        .map(|v| v.0)
        .collect();
    let mut roots: Vec<_> = transform_stack
        .keys()
        .filter(|k| !children.contains(k))
        .copied()
        .collect();
    roots.sort_unstable_by_key(|id| id.0);
    roots
}

pub fn triangulate(s: &StepFile) -> (Mesh, Stats) {
    triangulate_inner(s, false)
}

fn triangulate_inner(s: &StepFile, capture: bool) -> (Mesh, Stats) {
    let colors = surface_colors(s);

    // Store a map of parent -> (child, transform)
    let mut transform_stack = build_transform_stack(s, false);
    let mut roots = transform_stack_roots(&transform_stack);
    // The transformation graph isn't directional (because STEP is a Good File
    // Format), so if it's got more than one root, assume it's backwards.  We
    // are assuming that directions in the graph are consistent within the file,
    // until we find a counterexample.
    if roots.len() > 1 {
        info!("Flipping transform stack");
        transform_stack = build_transform_stack(s, true);
        roots = transform_stack_roots(&transform_stack);
    }
    let mut todo: Vec<_> = roots.into_iter()
        .map(|v| (v, DMat4::identity(), None, 0))
        .collect();
    let mut occurrences = assembly::Occurrences::new(s);
    if todo.len() > 1 {
        warn!("Transformation stack has more than one root!");
    }

    // Store a map of ShapeRepresentationRelationships, which some models
    // use to map from axes to specific instances
    let mut shape_rep_relationship: HashMap<Id<_>, Vec<Id<_>>> = HashMap::new();
    for (r1, r2) in s.0.iter()
        .filter_map(|e| ShapeRepresentationRelationship_::try_from_entity(e))
        .map(|e| (e.rep_1, e.rep_2))
    {
        shape_rep_relationship.entry(r1).or_default().push(r2);
    }

    let mut to_mesh: HashMap<Id<_>, Vec<_>> = HashMap::new();
    while let Some((id, mat, inherited, node)) = todo.pop() {
        let color = surface_color(&colors, id.0).or(inherited);
        for child in shape_rep_relationship.get(&id).unwrap_or(&vec![]) {
            todo.push((*child, mat, color, node));
        }
        if let Some(children) = transform_stack.get(&id) {
            let nodes = occurrences.enter(node, children.iter()
                .map(|(child, _, entity)| (*entity, transform_stack.contains_key(child))));
            for ((child, next_mat, _), node) in children.iter().zip(nodes) {
                todo.push((*child, mat * next_mat, color, node));
            }
        } else {
            // Bind this transform to the RepresentationItem, which is
            // either a ManifoldSolidBrep or a ShellBasedSurfaceModel
            let Some(items) = representation_items(&s[id]) else {
                warn!("Skipping {:?} (not a shape representation)", &s[id]);
                continue;
            };

            for m in items.iter() {
                match &s[*m] {
                    Entity::ManifoldSolidBrep(_)
                    | Entity::BrepWithVoids(_)
                    | Entity::ShellBasedSurfaceModel(_) => {
                        occurrences.add_solid(node);
                        to_mesh.entry(*m).or_default().push((mat, color, node));
                    },
                    Entity::Axis2Placement3d(_) => (),
                    e => warn!("Skipping {:?}", e),
                }
            }
        }
    }
    // If there are items in breps that aren't attached to a transformation
    // chain, then draw them individually (with an identity matrix)
    if to_mesh.is_empty() {
        s.0.iter()
            .enumerate()
            .filter(|(_i, e)|
                match e {
                    Entity::ManifoldSolidBrep(_)
                    | Entity::BrepWithVoids(_)
                    | Entity::ShellBasedSurfaceModel(_) => true,
                    _ => false,
                }
            )
            .map(|(i, _e)| Id::new(i))
            .for_each(|i| to_mesh.entry(i).or_default().push((DMat4::identity(), None, 0)));
        if !colors.is_empty() {
            for (id, entity) in s.0.iter().enumerate() {
                let Some(items) = representation_items(entity) else { continue };
                let Some(color) = surface_color(&colors, id) else { continue };
                for item in items {
                    if let Some(placements) = to_mesh.get_mut(item) {
                        placements[0].1.get_or_insert(color);
                    }
                }
            }
        }
    }

    let profile = std::env::var_os("STEPFLASH_PROFILE").is_some();
    let (to_mesh_iter, empty) = {
        #[cfg(feature = "rayon")]
        { (to_mesh.par_iter(), || (Mesh::default(), Stats::profile(profile))) }
        #[cfg(not(feature = "rayon"))]
        { (to_mesh.iter(), (Mesh::default(), Stats::profile(profile))) }
    };
    let mesh_fold = to_mesh_iter
        .fold(
            // Empty constructor
            empty,

            // Fold operation
            |(mut mesh, mut stats), (id, placements)| {
                let v_start = mesh.verts.len();
                let t_start = mesh.triangles.len();
                let torus_start = stats.torus_triangles;
                let style = FaceStyle { capture, colors: &colors, inherited: surface_color(&colors, id.0) };
                let name = match &s[*id] {
                    Entity::ManifoldSolidBrep(b) => {
                        closed_shell(s, b.outer, &mut mesh, &mut stats, style);
                        b.name.0
                    },
                    Entity::ShellBasedSurfaceModel(b) => {
                        for v in &b.sbsm_boundary {
                            shell(s, *v, &mut mesh, &mut stats, style);
                        }
                        b.name.0
                    },
                    Entity::BrepWithVoids(b) => {
                        // TODO: handle voids
                        closed_shell(s, b.outer, &mut mesh, &mut stats, style);
                        b.name.0
                    },
                    _ => {
                        warn!("Skipping {:?} (not a known solid)", s[*id]);
                        return (mesh, stats);
                    },
                };

                let source = capture.then(|| std::sync::Arc::new(
                    Geometry::collect(s, std::mem::take(&mut mesh.traces))));
                // Copy the untransformed body for each later placement, then
                // transform the original in place for the first one.
                let (v_end, t_end) = (mesh.verts.len(), mesh.triangles.len());
                let copies = placements.len().saturating_sub(1);
                stats.torus_triangles += (stats.torus_triangles - torus_start) * copies;
                for placement in (1..placements.len()).chain([0]) {
                    let (mat, inherited, node) = placements[placement];
                    let (vertices, triangles) = if placement == 0 {
                        (v_start..v_end, t_start..t_end)
                    } else {
                        let (copy_v, copy_t) = (mesh.verts.len(), mesh.triangles.len());
                        mesh.verts.extend_from_within(v_start..v_end);
                        let offset = (copy_v - v_start) as u32;
                        mesh.triangles.extend_from_within(t_start..t_end);
                        for t in &mut mesh.triangles[copy_t..] {
                            t.verts.add_scalar_mut(offset);
                        }
                        (copy_v..mesh.verts.len(), copy_t..mesh.triangles.len())
                    };
                    let fallback = inherited.unwrap_or(DEFAULT_COLOR);
                    mesh.has_colors |= inherited.is_some();
                    for v in &mut mesh.verts[vertices.clone()] {
                        v.pos = (mat * DVec4::new(v.pos.x, v.pos.y, v.pos.z, 1.0)).xyz();
                        if v.color.x < 0.0 {
                            v.color = fallback;
                        }
                    }
                    if t_start != t_end {
                        mesh.bodies.push(mesh::PlacedBody {
                            entity: id.0, name: occurrences.label(node, name), placement, vertices, triangles,
                            analytic: source.as_ref().map(|g| std::sync::Arc::new(Placement {
                                geometry: g.clone(), matrix: mat,
                            })),
                        });
                    }
                }
                (mesh, stats)
            });

    let (mesh, stats) = {
        #[cfg(feature = "rayon")]
        { mesh_fold.reduce(empty, |(a, left), (b, right)| {
            let mut stats = Stats::combine(left, right);
            (merge_mesh(a, b, &mut stats), stats)
        }) }
        #[cfg(not(feature = "rayon"))]
        {
            mesh_fold
        }
    };

    info!("num_shells: {}", stats.num_shells);
    info!("num_faces: {}", stats.num_faces);
    info!("num_errors: {}", stats.num_errors);
    info!("num_panics: {}", stats.num_panics);
    if let Some(times) = stats.face_times {
        eprintln!("STEP merge_worker_ms={:.2} torus_triangles={} triangles={}",
            stats.merge_time.as_secs_f64() * 1000., stats.torus_triangles, mesh.triangles.len());
        let [surface, contours, projection, cdt] = times.map(|time| time.as_secs_f64() * 1000.0);
        eprintln!("Face phases (summed worker ms): surface={surface:.2}, contours={contours:.2}, projection={projection:.2}, cdt={cdt:.2}");
    }
    (mesh, stats)
}

/// A triangulated STEP model with its declared length unit.
pub struct Triangulated {
    pub mesh: Mesh,
    pub stats: Stats,
    pub meters_per_unit: Option<f64>,
    /// Time spent flattening, parsing and triangulating.
    pub phases: [std::time::Duration; 3],
}

/// Flattens, parses and triangulates STEP file contents. The input is
/// dropped once flattened, before the larger parse and mesh allocations.
pub fn triangulate_step(input: impl AsRef<[u8]>) -> Triangulated {
    triangulate_step_inner(input, false)
}

/// Same single parse as `triangulate_step`, with body-local measurement provenance.
pub fn triangulate_step_with_geometry(input: impl AsRef<[u8]>) -> Triangulated {
    triangulate_step_inner(input, true)
}

fn triangulate_step_inner(input: impl AsRef<[u8]>, capture: bool) -> Triangulated {
    let start = std::time::Instant::now();
    let flat = StepFile::strip_flatten(input.as_ref());
    drop(input);
    let flattened = start.elapsed();
    let step = StepFile::parse(&flat);
    let parsed = start.elapsed();
    let (mesh, stats) = triangulate_inner(&step, capture);
    Triangulated {
        mesh,
        stats,
        meters_per_unit: StepFile::length_unit(&flat),
        phases: [flattened, parsed - flattened, start.elapsed() - parsed],
    }
}

fn item_defined_transformation(s: &StepFile, t: Id<ItemDefinedTransformation_>) -> DMat4 {
    let i = s.entity(t).expect("Could not get ItemDefinedTransform");

    let (location, axis, ref_direction) = axis2_placement_3d(s,
        i.transform_item_1.cast());
    let t1 = Surface::make_affine_transform(axis,
        ref_direction,
        axis.cross(&ref_direction),
        location);

    let (location, axis, ref_direction) = axis2_placement_3d(s,
        i.transform_item_2.cast());
    let t2 = Surface::make_affine_transform(axis,
        ref_direction,
        axis.cross(&ref_direction),
        location);

    t2 * t1.try_inverse().expect("Could not invert transform matrix")
}

fn style_entity<'a, T: FromEntity<'a>>(s: &'a StepFile<'a>, id: Id<T>) -> Option<&'a T> {
    s.0.get(id.0).and_then(T::try_from_entity)
}

fn presentation_style_color(s: &StepFile, p: PresentationStyleAssignment)
    -> Option<DVec3>
{
    style_entity(s, p)?.styles.iter().find_map(|style| {
        let usage = match style {
            // Bare reference IDs in this select parse as its first variant.
            PresentationStyleSelect::PreDefinedPresentationStyle(id) => id.cast(),
            PresentationStyleSelect::SurfaceStyleUsage(id) => *id,
            _ => return None,
        };
        let side = style_entity(s, style_entity(s, usage)?.style.cast::<SurfaceSideStyle_>())?;
        side.styles.iter().find_map(|style| match s.0.get(style.0)? {
            Entity::SurfaceStyleRendering(rendering) => step_color(s, rendering.surface_colour),
            Entity::SurfaceStyleRenderingWithProperties(rendering) => step_color(s, rendering.surface_colour),
            Entity::SurfaceStyleFillArea(area) => style_entity(s, area.fill_area)?.fill_styles.iter().find_map(|style| {
                let fill = style_entity(s, style.cast::<FillAreaStyleColour_>())?;
                step_color(s, fill.fill_colour)
            }),
            _ => None,
        })
    })
}

fn step_color(s: &StepFile, color: Colour) -> Option<DVec3> {
    let rgb = style_entity(s, color.cast::<ColourRgb_>())?;
    let values = DVec3::new(rgb.red, rgb.green, rgb.blue);
    values.iter().all(|value| value.is_finite() && (0.0..=1.0).contains(value)).then_some(values)
}

fn cartesian_point(s: &StepFile, a: Id<CartesianPoint_>) -> DVec3 {
    let p = s.entity(a).expect("Could not get cartesian point");
    DVec3::new(p.coordinates[0].0, p.coordinates[1].0, p.coordinates[2].0)
}

fn direction(s: &StepFile, a: Direction) -> DVec3 {
    let p = s.entity(a).expect("Could not get cartesian point");
    DVec3::new(p.direction_ratios[0],
               p.direction_ratios[1],
               p.direction_ratios[2])
}

pub(crate) fn axis2_placement_3d(s: &StepFile, t: Id<Axis2Placement3d_>) -> (DVec3, DVec3, DVec3) {
    let a = s.entity(t).expect("Could not get Axis2Placement3d");
    let location = cartesian_point(s, a.location);
    let (axis, ref_direction) = placement_axes(
        a.axis.map(|d| direction(s, d)),
        a.ref_direction.map(|d| direction(s, d)));
    (location, axis, ref_direction)
}

/// Unit Z axis and perpendicular unit X axis of a placement, following
/// `build_axes` in ISO 10303-42: a missing axis is +Z, and a missing ref
/// direction (or one parallel to the axis) is replaced by a perpendicular.
fn placement_axes(axis: Option<DVec3>, ref_direction: Option<DVec3>) -> (DVec3, DVec3) {
    let unit = |v: DVec3| (v.norm() > 0.0 && v.iter().all(|c| c.is_finite())).then(|| v.normalize());
    let axis = axis.and_then(unit).unwrap_or_else(|| DVec3::new(0.0, 0.0, 1.0));
    let perpendicular = |v: DVec3| {
        let p = v - axis * v.dot(&axis);
        (p.norm() > 1e-9).then(|| p.normalize())
    };
    let ref_direction = ref_direction.and_then(unit).and_then(perpendicular)
        .or_else(|| perpendicular(DVec3::new(1.0, 0.0, 0.0)))
        .or_else(|| perpendicular(DVec3::new(0.0, 1.0, 0.0)))
        .unwrap();
    (axis, ref_direction)
}

#[derive(Clone, Copy)]
struct FaceStyle<'a> {
    capture: bool,
    colors: &'a SurfaceColors,
    inherited: Option<DVec3>,
}

impl FaceStyle<'_> {
    fn with_item(self, id: usize) -> Self {
        Self { inherited: surface_color(self.colors, id).or(self.inherited), ..self }
    }
}

fn shell(s: &StepFile, c: Shell, mesh: &mut Mesh, stats: &mut Stats, style: FaceStyle) {
    match &s[c] {
        Entity::ClosedShell(_) => closed_shell(s, c.cast(), mesh, stats, style),
        Entity::OpenShell(_) => open_shell(s, c.cast(), mesh, stats, style),
        h => warn!("Skipping {:?} (unknown Shell type)", h),
    }
}

fn open_shell(s: &StepFile, c: OpenShell, mesh: &mut Mesh, stats: &mut Stats, style: FaceStyle) {
    let cs = s.entity(c).expect("Could not get OpenShell");
    mesh_shell_faces(s, &cs.cfs_faces, mesh, stats, style.with_item(c.0));
}

fn closed_shell(s: &StepFile, c: ClosedShell, mesh: &mut Mesh, stats: &mut Stats, style: FaceStyle) {
    let cs = s.entity(c).expect("Could not get ClosedShell");
    mesh_shell_faces(s, &cs.cfs_faces, mesh, stats, style.with_item(c.0));
}

#[cfg(feature = "rayon")]
fn merge_mesh(a: Mesh, b: Mesh, stats: &mut Stats) -> Mesh {
    let start = stats.face_times.as_ref().map(|_| std::time::Instant::now());
    let mesh = Mesh::combine(a, b);
    if let Some(start) = start { stats.merge_time += start.elapsed(); }
    mesh
}

fn mesh_shell_faces(s: &StepFile, faces: &[Face], mesh: &mut Mesh, stats: &mut Stats, style: FaceStyle) {
    // Small shells already run in parallel with one another. Split large
    // shells so that an expensive solid cannot leave the rest of the pool idle.
    #[cfg(feature = "rayon")]
    if faces.len() >= 16 {
        let profile = stats.face_times.is_some();
        let chunks: Vec<_> = faces.par_chunks(4).map(|chunk| {
            let mut part = Mesh::default();
            let mut counts = Stats::profile(profile);
            mesh_face_range(s, chunk, &mut part, &mut counts, style);
            (part, counts)
        }).collect();
        for (part, counts) in chunks {
            *mesh = merge_mesh(std::mem::take(mesh), part, stats);
            *stats = Stats::combine(std::mem::take(stats), counts);
        }
    } else {
        mesh_face_range(s, faces, mesh, stats, style);
    }
    #[cfg(not(feature = "rayon"))]
    mesh_face_range(s, faces, mesh, stats, style);
    stats.num_shells += 1;
}

fn mesh_face_range(s: &StepFile, faces: &[Face], mesh: &mut Mesh, stats: &mut Stats, style: FaceStyle) {
    for face in faces {
        let start = mesh.verts.len();
        let triangles = mesh.triangles.len();
        let mut trace = style.capture.then(|| Trace {
            face: face.0, vertices: 0, edges: Vec::new(), closed: true,
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || advanced_face(s, face.cast(), mesh, stats, trace.as_mut())));
        if !matches!(result, Ok(Ok(()))) {
            match result {
                Ok(Err(err)) => {
                    stats.num_errors += 1;
                    error!("Failed to triangulate face #{}: {}", face.0, err);
                }
                _ => {
                    stats.num_panics += 1;
                    error!("Got panic while triangulating face #{}", face.0);
                }
            }
            mesh.verts.truncate(start);
            mesh.triangles.truncate(triangles);
            continue;
        }
        if let Some(mut trace) = trace {
            trace.vertices = mesh.verts.len() - start;
            if triangles == mesh.triangles.len() || !trace.closed { trace.edges.clear(); }
            if trace.vertices > 0 { mesh.traces.push(trace); }
        }
        let color = style.with_item(face.0).inherited;
        mesh.has_colors |= color.is_some();
        for vertex in &mut mesh.verts[start..] {
            vertex.color = color.unwrap_or(UNSTYLED);
        }
    }
}

mod assembly;
mod full_sphere;

fn advanced_face(s: &StepFile, f: AdvancedFace, mesh: &mut Mesh,
                 stats: &mut Stats, mut trace: Option<&mut Trace>) -> Result<(), Error>
{
    stats.num_faces += 1;
    let Some(face) = s.entity(f) else {
        return Err(Error::MissingAdvancedFace);
    };

    let mut checkpoint = stats.face_times.as_ref().map(|_| std::time::Instant::now());
    let mut mark = |phase: usize| {
        if let (Some(start), Some(times)) = (&mut checkpoint, &mut stats.face_times) {
            let now = std::time::Instant::now();
            times[phase] += now - *start;
            *start = now;
        }
    };

    // Grab the surface, returning early if it's unimplemented
    let surf = get_surface(s, face.face_geometry);
    mark(0);
    let mut surf = surf?;
    if let Surface::Sphere { location, radius, .. } = &surf {
        if face.bounds.len() == 1 && full_sphere::is_pole(s, face.bounds[0]) {
            full_sphere::append(mesh, *location, *radius, face.same_sense);
            mark(3);
            return Ok(());
        }
    }

    // This is the starting point at which we insert new vertices
    let offset = mesh.verts.len();

    // For each contour, project from 3D down to the surface, then
    // start collecting them as constrained edges for triangulation
    let mut edges = Vec::new();
    let v_start = mesh.verts.len();
    let mut num_pts = 0;
    for b in &face.bounds {
        let bound_contours = face_bound(s, *b, num_pts as u32, trace.as_deref_mut())?;

        match bound_contours.len() {
            // We should always have non-zero items in the contour
            0 => panic!("Got empty contours for {:?}", face),

            // Special case for a single-vertex point, which shows up in
            // cones: we push it as a Steiner point, but without any
            // associated contours.
            1 => {
                num_pts += 1;
                mesh.verts.push(mesh::Vertex {
                    pos: bound_contours[0],
                    color: DVec3::new(0.0, 0.0, 0.0),
                });
            },

            // Default for lists of contour points
            _ => {
                // Record the initial point to close the loop
                let start = num_pts;
                for pt in bound_contours {
                    // The contour marches forward!
                    edges.push((num_pts, num_pts + 1));

                    // Also store this vertex in the 3D triangulation
                    mesh.verts.push(mesh::Vertex {
                        pos: pt,
                        color: DVec3::new(0.0, 0.0, 0.0),
                    });
                    num_pts += 1;
                }
                // The last point is a duplicate, because it closes the
                // contours, so we skip it here and reattach the contour to
                // the start.
                num_pts -= 1;
                mesh.verts.pop();

                // Close the loop by returning to the starting point
                edges.pop();
                edges.last_mut().unwrap().1 = start;
            }
        }
    }

    // We inject Stiner points based on the surface type to improve curvature,
    // e.g. for spherical sections.  However, we don't want triagulation to
    // _fail_ due to these points, so if that happens, we nuke the point (by
    // assigning it to the first point in the list, which causes it to get
    // deduplicated), then retry.
    mark(1);
    let projected = surf.lower_verts(&mut mesh.verts[v_start..]);
    if projected.is_err() { mark(2); }
    let mut pts = projected?;
    let bonus_points = pts.len();
    let sampled = surf.add_steiner_points(&mut pts, &mut mesh.verts);
    mark(2);
    sampled?;
    if mesh.verts[v_start..].iter().any(|v| {
        v.pos.iter().any(|&coordinate| !(coordinate as f32).is_finite())
    }) || pts.iter().any(|point| !point.0.is_finite() || !point.1.is_finite()) {
        return Err(Error::InvalidFacePosition);
    }
    let result = loop {
        let mut t = match cdt::Triangulation::new_with_edges(&pts, &edges) {
            Err(e) => break Err(e),
            Ok(t) => t,
        };
        match t.run() {
            Ok(()) => break Ok(t),
            // If triangulation failed due to a Steiner point on a fixed
            // edge, then reassign that point to pts[0] (so it will be
            // ignored as a duplicate)
            Err(cdt::Error::PointOnFixedEdge(p)) if p >= bonus_points => {
                pts[p] = pts[0];
                continue;
            },
            Err(e) => break Err(e),
        }
    };
    mark(3);
    match result {
        Ok(t) => {
            let first = mesh.triangles.len();
            for (a, b, c) in t.triangles() {
                let a = (a + offset) as u32;
                let b = (b + offset) as u32;
                let c = (c + offset) as u32;
                mesh.triangles.push(Triangle { verts:
                    if face.same_sense {
                        U32Vec3::new(a, b, c)
                    } else {
                        U32Vec3::new(a, c, b)
                    }
                });
            }
            if matches!(surf, Surface::Torus { .. }) {
                stats.torus_triangles += mesh.triangles.len() - first;
            }
        },
        Err(e) => {
            error!("Got error while triangulating {}: {:?}",
                   face.face_geometry.0, e);
            stats.num_errors += 1;
            mesh.verts.truncate(v_start);
        },
    }
    Ok(())
}

fn get_surface(s: &StepFile, surf: ap214::Surface) -> Result<Surface, Error> {
    match &s[surf] {
        Entity::CylindricalSurface(c) => {
            let (location, axis, ref_direction) = axis2_placement_3d(s, c.position);
            Ok(Surface::new_cylinder(axis, ref_direction, location, c.radius.0.0.0))
        },
        Entity::ToroidalSurface(c) => {
            let (location, axis, _ref_direction) = axis2_placement_3d(s, c.position);
            Ok(Surface::new_torus(location, axis, c.major_radius.0.0.0, c.minor_radius.0.0.0))
        },
        Entity::Plane(p) => {
            // We'll ignore axis and ref_direction in favor of building an
            // orthonormal basis later on
            let (location, axis, ref_direction) = axis2_placement_3d(s, p.position);
            Ok(Surface::new_plane(axis, ref_direction, location))
        },
        // We treat cones like planes, since that's a valid mapping into 2D
        Entity::ConicalSurface(c) => {
            let (location, axis, ref_direction) = axis2_placement_3d(s, c.position);
            Ok(Surface::new_cone(axis, ref_direction, location, c.semi_angle.0))
        },
        Entity::SphericalSurface(c) => {
            // We'll ignore axis and ref_direction in favor of building an
            // orthonormal basis later on
            let (location, _axis, _ref_direction) = axis2_placement_3d(s, c.position);
            Ok(Surface::new_sphere(location, c.radius.0.0.0))
        },
        Entity::BSplineSurfaceWithKnots(b) =>
        {
            let u_knot_vec = knot_vector(b.u_degree, &b.u_knots, &b.u_multiplicities);
            let v_knot_vec = knot_vector(b.v_degree, &b.v_knots, &b.v_multiplicities);

            let control_points_list = control_points_2d(s, &b.control_points_list);

            let surf = BSplineSurface::new(
                b.u_closed.0.unwrap() == false,
                b.v_closed.0.unwrap() == false,
                u_knot_vec,
                v_knot_vec,
                control_points_list,
            );
            Ok(Surface::BSpline(SampledSurface::new(surf)))
        },
        Entity::ComplexEntity(v) if v.len() == 2 => {
            let bspline = if let Entity::BSplineSurfaceWithKnots(b) = &v[0] {
                b
            } else {
                warn!("Could not get BSplineCurveWithKnots from {:?}", v[0]);
                return Err(Error::UnknownCurveType)
            };
            let rational = if let Entity::RationalBSplineSurface(b) = &v[1] {
                b
            } else {
                warn!("Could not get RationalBSplineCurve from {:?}", v[1]);
                return Err(Error::UnknownCurveType)
            };

            let u_knot_vec = knot_vector(bspline.u_degree, &bspline.u_knots, &bspline.u_multiplicities);
            let v_knot_vec = knot_vector(bspline.v_degree, &bspline.v_knots, &bspline.v_multiplicities);

            let control_points_list = control_points_2d(
                    s, &bspline.control_points_list)
                .into_iter()
                .zip(rational.weights_data.iter())
                .map(|(ctrl, weight)|
                    ctrl.into_iter()
                        .zip(weight.into_iter())
                        .map(|(p, w)| DVec4::new(p.x * w, p.y * w, p.z * w, *w))
                        .collect())
                .collect();

            let surf = NURBSSurface::new(
                bspline.u_closed.0.unwrap() == false,
                bspline.v_closed.0.unwrap() == false,
                u_knot_vec,
                v_knot_vec,
                control_points_list,
            );
            Ok(Surface::NURBS(SampledSurface::new(surf)))

        },
        e => {
            warn!("Could not get surface from {:?}", e);
            Err(Error::UnknownSurfaceType)
        },
    }
}

fn knot_vector(degree: i64, knots: &[ParameterValue], multiplicities: &[i64]) -> KnotVector {
    let knots: Vec<f64> = knots.iter().map(|k| k.0).collect();
    let multiplicities: Vec<usize> = multiplicities.iter()
        .map(|&k| k.try_into().expect("Got negative multiplicity"))
        .collect();
    KnotVector::from_multiplicities(degree.try_into().expect("Got negative degree"), &knots, &multiplicities)
}

fn control_points_1d(s: &StepFile, row: &Vec<CartesianPoint>) -> Vec<DVec3> {
    row.iter().map(|p| cartesian_point(s, *p)).collect()
}

fn control_points_2d(s: &StepFile, rows: &Vec<Vec<CartesianPoint>>) -> Vec<Vec<DVec3>> {
    rows.iter()
        .map(|row| control_points_1d(s, row))
        .collect()
}

fn face_bound(s: &StepFile, b: FaceBound, first: u32,
              mut trace: Option<&mut Trace>) -> Result<Vec<DVec3>, Error> {
    let (bound, orientation) = match &s[b] {
        Entity::FaceBound(b) => (b.bound, b.orientation),
        Entity::FaceOuterBound(b) => (b.bound, b.orientation),
        e => panic!("Could not get bound from {:?} at {:?}", e, b),
    };
    match &s[bound] {
        Entity::EdgeLoop(e) => {
            let start = trace.as_ref().map_or(0, |v| v.edges.len());
            let mut d = edge_loop(s, &e.edge_list, trace.as_deref_mut())?;
            if !orientation { d.reverse(); }
            if let Some(trace) = trace {
                trace.closed &= d.first() == d.last();
                let spans = &mut trace.edges[start..];
                if !orientation { spans.reverse(); }
                let mut next = first;
                for (_, span) in spans.iter_mut() {
                    span.first = next;
                    next += span.segments;
                    span.last = next;
                }
                // The duplicate final vertex of each loop is removed above.
                if let Some((_, span)) = spans.last_mut() { span.last = first; }
            }
            Ok(d)
        },
        Entity::VertexLoop(v) => {
            Ok(vec![vertex_point(s, v.loop_vertex)])
        }
        e => panic!("{:?} is not an EdgeLoop", e),
    }
}

fn edge_loop(s: &StepFile, edge_list: &[OrientedEdge], mut trace: Option<&mut Trace>)
    -> Result<Vec<DVec3>, Error>
{
    let mut out = Vec::new();
    for (i, e) in edge_list.iter().enumerate() {
        // Remove the last item from the list, since it's the beginning
        // of the following list (hopefully)
        let previous = if i > 0 { out.pop() } else { None };
        let edge = s.entity(*e).expect("Could not get OrientedEdge");
        let o = edge_curve(s, edge.edge_element.cast(), edge.orientation)?;
        if let Some(trace) = trace.as_deref_mut() {
            // The renderer tolerates broken loops. Their synthetic closing
            // segments must never be interpreted as valid STEP geometry.
            trace.closed &= i == 0 || previous.as_ref() == o.first();
            trace.edges.push((edge.edge_element.0, Span {
                first: 0, last: 0, segments: o.len().saturating_sub(1) as u32,
            }));
        }
        out.extend(o.into_iter());
    }
    Ok(out)
}

fn edge_curve(s: &StepFile, e: EdgeCurve, orientation: bool) -> Result<Vec<DVec3>, Error> {
    let edge_curve = s.entity(e).expect("Could not get EdgeCurve");
    let curve = curve(s, edge_curve, edge_curve.edge_geometry, orientation)?;

    let (start, end) = if orientation {
        (edge_curve.edge_start, edge_curve.edge_end)
    } else {
        (edge_curve.edge_end, edge_curve.edge_start)
    };
    let u = vertex_point(s, start);
    let v = vertex_point(s, end);
    Ok(curve.build(u, v))
}

fn curve(s: &StepFile, edge_curve: &ap214::EdgeCurve_,
         curve_id: ap214::Curve, orientation: bool) -> Result<Curve, Error>
{
    let curve_id = crate::analytic::unwrap_curve(s, curve_id).ok_or(Error::UnknownCurveType)?;
    Ok(match &s[curve_id] {
        Entity::Circle(c) => {
            let (location, axis, ref_direction) = axis2_placement_3d(s, c.position.cast());
            Curve::new_circle(location, axis, ref_direction, c.radius.0.0.0,
                              edge_curve.edge_start == edge_curve.edge_end,
                              edge_curve.same_sense ^ !orientation)
        },
        Entity::Ellipse(c) => {
            let (location, axis, ref_direction) = axis2_placement_3d(s, c.position.cast());
            Curve::new_ellipse(location, axis, ref_direction,
                               c.semi_axis_1.0.0.0, c.semi_axis_2.0.0.0,
                               edge_curve.edge_start == edge_curve.edge_end,
                               edge_curve.same_sense ^ !orientation)
        },
        Entity::BSplineCurveWithKnots(c) => {
            if c.closed_curve.0 != Some(false) {
                return Err(Error::ClosedCurve);
            } else if c.self_intersect.0 != Some(false) {
                return Err(Error::SelfIntersectingCurve);
            }

            let control_points_list = control_points_1d(
                s, &c.control_points_list);

            let knot_vec = knot_vector(c.degree, &c.knots, &c.knot_multiplicities);

            let curve = nurbs::BSplineCurve::new(
                c.closed_curve.0.unwrap() == false,
                knot_vec,
                control_points_list,
            );
            Curve::BSplineCurveWithKnots(SampledCurve::new(curve))
        },
        Entity::ComplexEntity(v) if v.len() == 2 => {
            let bspline = if let Entity::BSplineCurveWithKnots(b) = &v[0] {
                b
            } else {
                warn!("Could not get BSplineCurveWithKnots from {:?}", v[0]);
                return Err(Error::UnknownCurveType)
            };
            let rational = if let Entity::RationalBSplineCurve(b) = &v[1] {
                b
            } else {
                warn!("Could not get RationalBSplineCurve from {:?}", v[1]);
                return Err(Error::UnknownCurveType)
            };
            let knot_vec = knot_vector(bspline.degree, &bspline.knots, &bspline.knot_multiplicities);

            let control_points_list = control_points_1d(
                    s, &bspline.control_points_list)
                .into_iter()
                .zip(rational.weights_data.iter())
                .map(|(p, w)| DVec4::new(p.x * w, p.y * w, p.z * w, *w))
                .collect();

            let curve = nurbs::NURBSCurve::new(
                bspline.closed_curve.0.unwrap() == false,
                knot_vec,
                control_points_list,
            );
            Curve::NURBSCurve(SampledCurve::new(curve))
        },
        // The Line type ignores pnt / dir and just uses u and v
        Entity::Line(_) => Curve::new_line(),
        e => {
            warn!("Could not get edge from {:?}", e);
            return Err(Error::UnknownCurveType);
        },
    })
}

pub(crate) fn vertex_point(s: &StepFile, v: Vertex) -> DVec3 {
    cartesian_point(s,
        s.entity(v.cast::<VertexPoint_>())
            .expect("Could not get VertexPoint")
            .vertex_geometry
            .cast())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: DVec3, b: DVec3) -> bool {
        (a - b).norm() < 1e-12
    }

    #[test]
    fn placement_defaults_follow_build_axes() {
        let (x, y, z) = (DVec3::x(), DVec3::y(), DVec3::z());
        let (axis, r) = placement_axes(None, None);
        assert!(close(axis, z) && close(r, x));
        // A missing or parallel ref direction must still give a frame.
        let (axis, r) = placement_axes(Some(-x), None);
        assert!(close(axis, -x) && close(r, y));
        let (axis, r) = placement_axes(Some(x * 2.0), Some(-x));
        assert!(close(axis, x) && close(r, y));
        // The ref direction is projected onto the plane normal to the axis.
        let (axis, r) = placement_axes(Some(z), Some(DVec3::new(1.0, 0.0, 1.0)));
        assert!(close(axis, z) && close(r, x));
    }

    #[test]
    fn axis_along_x_without_ref_direction_meshes_circle() {
        let (axis, r) = placement_axes(Some(DVec3::x()), None);
        let circle = Curve::new_circle(DVec3::zeros(), axis, r, 1.0, true, true);
        let points = circle.build(DVec3::y(), DVec3::y());
        assert!(points.len() > 4 && points.iter().all(|p| (p.norm() - 1.0).abs() < 1e-9 && p.x.abs() < 1e-9));
    }

    #[test]
    fn non_solid_representation_in_assembly_is_skipped() {
        let flat = StepFile::strip_flatten(b"DATA;
#1=CARTESIAN_POINT('',(0.,0.,0.));
#2=DIRECTION('',(0.,0.,1.));
#3=DIRECTION('',(1.,0.,0.));
#4=AXIS2_PLACEMENT_3D('',#1,#2,#3);
#5=SHAPE_REPRESENTATION('',(#4),#99);
#6=SHAPE_REPRESENTATION('',(#4),#99);
#7=ITEM_DEFINED_TRANSFORMATION('','',#4,#4);
#8=(REPRESENTATION_RELATIONSHIP('','',#6,#5)REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#7)SHAPE_REPRESENTATION_RELATIONSHIP());
#9=GEOMETRICALLY_BOUNDED_SURFACE_SHAPE_REPRESENTATION('',(#4),#99);
#10=SHAPE_REPRESENTATION_RELATIONSHIP('','',#6,#9);
ENDSEC;");
        let step = StepFile::parse(&flat);
        assert!(matches!(step.0[9], Entity::GeometricallyBoundedSurfaceShapeRepresentation(_)));
        let (mesh, _) = triangulate(&step);
        assert!(mesh.triangles.is_empty());
    }
}
