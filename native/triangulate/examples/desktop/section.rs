//! Mesh-face section planes in the same world coordinates returned by `picking::Pending`.
//! Plane convention: dot(normal, world_position) = offset, with a unit normal.
//! The existing clip shader keeps dot(normal, position) <= offset.
//! Readback is synchronous and on demand, not suitable for every redraw. Call after
//! `Explosion::apply` for the picked frame, before changing the explosion amount.
//! Live instance buffers already contain both placement and explosion translation.

use std::convert::TryInto;

pub type Point = [f64; 3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    pub normal: Point,
    pub offset: f64,
}

impl Plane {
    /// Construct a normalized arbitrary plane. Offset is scaled with the normal.
    pub fn new(normal: Point, offset: f64) -> Option<Self> {
        let scale = normal.iter().copied().map(f64::abs).fold(0., f64::max);
        if !finite(normal) || !offset.is_finite() || scale == 0. {
            return None;
        }
        let scaled = normal.map(|v| v / scale);
        let length = dot(scaled, scaled).sqrt();
        let offset = (offset / scale) / length;
        offset.is_finite().then_some(Self {
            normal: scaled.map(|v| v / length),
            offset,
        })
    }

    pub fn through(normal: Point, point: Point) -> Option<Self> {
        let mut plane = Self::new(normal, 0.)?;
        plane.offset = dot(plane.normal, point);
        (finite(point) && plane.offset.is_finite()).then_some(plane)
    }

    pub fn flipped(self) -> Self {
        Self {
            normal: self.normal.map(|v| -v),
            offset: -self.offset,
        }
    }

    /// Suitable for Camera::clip, provided world coordinates fit in f32.
    pub fn clip(self) -> [f32; 4] {
        [
            self.normal[0] as f32,
            self.normal[1] as f32,
            self.normal[2] as f32,
            self.offset as f32,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FacePlane {
    pub plane: Plane,
    pub closest_point: Point,
    pub distance: f64,
    pub part: usize,
    /// Index in the sorted instance buffer, not a component ID.
    pub instance: Option<usize>,
    pub triangle: usize,
}

fn finite(p: Point) -> bool {
    p.iter().all(|v| v.is_finite())
}
fn sub(a: Point, b: Point) -> Point {
    [0, 1, 2].map(|i| a[i] - b[i])
}
fn add(a: Point, b: Point) -> Point {
    [0, 1, 2].map(|i| a[i] + b[i])
}
fn mul(a: Point, s: f64) -> Point {
    a.map(|v| v * s)
}
fn dot(a: Point, b: Point) -> f64 {
    (0..3).map(|i| a[i] * b[i]).sum()
}
fn cross(a: Point, b: Point) -> Point {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn segment(p: Point, a: Point, b: Point) -> Point {
    let ab = sub(b, a);
    add(a, mul(ab, (dot(sub(p, a), ab) / dot(ab, ab)).clamp(0., 1.)))
}

/// Closest finite triangle, not merely its infinite plane. Degenerate and
/// non-finite triangles are ignored. Equal distances retain the first triangle.
/// Normals follow vertex winding. Call `flipped` to choose the retained side.
pub fn nearest_triangle_plane(
    point: Point,
    triangles: impl IntoIterator<Item = [Point; 3]>,
) -> Option<FacePlane> {
    if !finite(point) {
        return None;
    }
    let mut best: Option<FacePlane> = None;
    for (triangle, [a, b, c]) in triangles.into_iter().enumerate() {
        if !finite(a) || !finite(b) || !finite(c) {
            continue;
        }
        let ab = sub(b, a);
        let ac = sub(c, a);
        // Scale edges first to avoid underflow for small meshes.
        let scale = ab
            .iter()
            .chain(&ac)
            .copied()
            .map(f64::abs)
            .fold(0., f64::max);
        if scale == 0. || !scale.is_finite() {
            continue;
        }
        let n = cross(mul(ab, 1. / scale), mul(ac, 1. / scale));
        if dot(n, n) <= 1e-28 {
            continue;
        }
        let Some(plane) = Plane::through(n, a) else {
            continue;
        };
        let projected = sub(point, mul(plane.normal, dot(plane.normal, sub(point, a))));
        let inside = [(a, b), (b, c), (c, a)]
            .iter()
            .copied()
            .all(|(u, v)| dot(cross(sub(v, u), sub(projected, u)), plane.normal) >= 0.);
        let closest_point = if inside {
            projected
        } else {
            [(a, b), (b, c), (c, a)]
                .iter()
                .copied()
                .map(|(u, v)| segment(point, u, v))
                .min_by(|&u, &v| {
                    dot(sub(point, u), sub(point, u)).total_cmp(&dot(sub(point, v), sub(point, v)))
                })?
        };
        let distance = dot(sub(point, closest_point), sub(point, closest_point)).sqrt();
        if distance.is_finite() && best.as_ref().is_none_or(|old| distance < old.distance) {
            best = Some(FacePlane {
                plane,
                closest_point,
                distance,
                part: 0,
                instance: None,
                triangle,
            });
        }
    }
    best
}

/// Conservative projection interval of an AABB along a normalized arbitrary
/// normal. Returns None for invalid bounds or a zero/non-finite normal.
pub fn aabb_projection_bounds(bounds: [[f32; 3]; 2], normal: Point) -> Option<[f64; 2]> {
    let n = Plane::new(normal, 0.)?.normal;
    let mut result = [0.; 2];
    for i in 0..3 {
        let lo = f64::from(bounds[0][i]);
        let hi = f64::from(bounds[1][i]);
        if !lo.is_finite() || !hi.is_finite() || lo > hi {
            return None;
        }
        let (a, b) = (n[i] * lo, n[i] * hi);
        result[0] += a.min(b);
        result[1] += a.max(b);
    }
    Some(result)
}

// GPU integration begins here.
/// Projection interval includes exploded geometry, using the existing scene
/// bounds policy. This is conservative and includes hidden parts.
pub fn scene_projection_bounds(
    scene: &super::model::Scene,
    normal: Point,
    explode: f32,
    legacy: bool,
) -> Option<[f64; 2]> {
    if !explode.is_finite() {
        return None;
    }
    aabb_projection_bounds(scene.exploded_bounds(explode, legacy), normal)
}

pub fn projection_bounds(scene: &super::model::Scene, camera: &super::camera::Camera, normal: [f32; 3]) -> [f32; 2] {
    scene_projection_bounds(scene, normal.map(f64::from), camera.explode, camera.legacy_explode)
        .unwrap_or([0., 0.]).map(|v| v as f32)
}

/// Resolve a GPU-picked world point to the nearest visible mesh triangle.
/// Handles indexed, non-indexed, OBJ corner, mirrored and instanced meshes.
/// Reads *current* instance matrices, including explosion. Do not call while
/// another thread changes instance buffers. Points and line primitives are skipped.
/// None means no valid triangle. Callers may impose a scale-relative maximum
/// distance to reject a stale pick. Clipping is not re-evaluated here, so at an
/// exact shared edge an equally close adjacent face may win.
pub fn nearest_face_plane(
    scene: &super::model::Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    point: [f32; 3],
) -> Result<Option<FacePlane>, String> {
    let point = point.map(f64::from);
    if !finite(point) {
        return Ok(None);
    }
    let review = scene.parts_review.state();
    let mut best: Option<FacePlane> = None;
    for (part_index, part) in scene.parts.iter().enumerate() {
        if part.points || part.lines {
            continue;
        }
        let batches = review.batches(part_index);
        if batches.is_some_and(<[_]>::is_empty) {
            continue;
        }
        let bytes = read(&part.positions, device, queue)?;
        let positions = if let Some(source) = &part.source_positions {
            read(source, device, queue)?
        } else {
            bytes.clone()
        };
        let local: Vec<Point> = positions
            .chunks_exact(12)
            .map(|b| {
                [0, 1, 2]
                    .map(|i| f64::from(f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())))
            })
            .collect();
        let indices: Vec<usize> = if part.obj_corners {
            bytes
                .chunks_exact(8)
                .take(part.count as usize)
                .map(|b| u32::from_le_bytes(b[..4].try_into().unwrap()) as usize)
                .collect()
        } else if let Some(buffer) = &part.indices {
            read(buffer, device, queue)?
                .chunks_exact(4)
                .take(part.count as usize)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
                .collect()
        } else {
            (0..(part.count as usize).min(local.len())).collect()
        };
        let matrices = part
            .instances
            .as_ref()
            .map(|instances| read(&instances.transforms, device, queue))
            .transpose()?;
        let count = part.instances.as_ref().map_or(1, |i| i.count);
        for instance in super::parts::pick_ranges(batches, count).flatten() {
            let matrix = if let Some(bytes) = &matrices {
                let start = instance as usize * 48;
                let bytes = bytes
                    .get(start..start + 48)
                    .ok_or("Invalid instance matrix buffer")?;
                Some([0, 1, 2].map(|r| {
                    [0, 1, 2, 3].map(|c| {
                        let i = (r * 4 + c) * 4;
                        f64::from(f32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()))
                    })
                }))
            } else {
                None
            };
            let transform = |p: Point| {
                matrix.map_or(p, |m| {
                    [0, 1, 2].map(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
                })
            };
            for (triangle, ids) in indices.chunks_exact(3).enumerate() {
                let (Some(&a), Some(&b), Some(&c)) =
                    (local.get(ids[0]), local.get(ids[1]), local.get(ids[2]))
                else {
                    return Err("Invalid mesh triangle index".into());
                };
                let Some(mut hit) =
                    nearest_triangle_plane(point, [[transform(a), transform(b), transform(c)]])
                else {
                    continue;
                };
                // Match mirrored GPU winding. An all-mirrored batch already has
                // reversed primary indices. Mixed batches reverse their second draw.
                if part
                    .instances
                    .as_ref()
                    .is_some_and(|i| i.positive_count > 0 && instance >= i.positive_count)
                {
                    hit.plane = hit.plane.flipped();
                }
                hit.part = part_index;
                hit.instance = part.instances.as_ref().map(|_| instance as usize);
                hit.triangle = triangle;
                if best.as_ref().is_none_or(|old| hit.distance < old.distance) {
                    best = Some(hit);
                }
            }
        }
    }
    Ok(best.filter(|hit| hit.distance <= f64::from(scene.diameter) * 1e-4)
        .map(|mut hit| {
            hit.plane.offset = dot(hit.plane.normal, point);
            hit
        }))
}

fn read(
    buffer: &wgpu::Buffer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> Result<Vec<u8>, String> {
    if buffer.size() == 0 {
        return Ok(Vec::new());
    }
    if buffer.size() > 384 * 1024 * 1024 {
        return Err("Section geometry buffer exceeds 384 MiB readback limit".into());
    }
    if !buffer.usage().contains(wgpu::BufferUsages::COPY_SRC) {
        return Err("Section geometry buffer is not readable".into());
    }
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("VTX section face readback"),
        size: buffer.size(),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(buffer, 0, &staging, 0, buffer.size());
    queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::Wait)
        .map_err(|e| e.to_string())?;
    rx.recv()
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let bytes = staging.slice(..).get_mapped_range().to_vec();
    staging.unmap();
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    const TRI: [Point; 3] = [[0., 0., 2.], [2., 0., 2.], [0., 2., 2.]];
    #[test]
    fn plane_offset_winding_and_projection() {
        let hit = nearest_triangle_plane([0.5, 0.5, 2.1], [TRI]).unwrap();
        assert_eq!(hit.plane.normal, [0., 0., 1.]);
        assert_eq!(hit.plane.offset, 2.);
        assert!((hit.distance - 0.1).abs() < 1e-12);
        assert_eq!(hit.closest_point, [0.5, 0.5, 2.]);
        assert_eq!(hit.plane.flipped().clip(), [-0., -0., -1., -2.]);
    }
    #[test]
    fn finite_triangle_distance_not_infinite_plane() {
        let distant = TRI.map(|p| add(p, [100., 0., 0.]));
        let near = TRI.map(|p| add(p, [0., 0., 0.2]));
        assert_eq!(
            nearest_triangle_plane([0.5, 0.5, 2.], [distant, near])
                .unwrap()
                .triangle,
            1
        );
        let hit = nearest_triangle_plane([2., 2., 2.], [TRI]).unwrap();
        assert_eq!(hit.closest_point, [1., 1., 2.]);
    }
    #[test]
    fn arbitrary_normal_and_translated_geometry() {
        let t = [[3., 4., 5.], [4., 3., 5.], [3., 3., 6.]];
        let hit = nearest_triangle_plane([3.25, 3.25, 5.5], [t]).unwrap();
        assert!(hit.distance < 1e-12);
        assert!(hit
            .plane
            .normal
            .iter()
            .all(|v| (v.abs() - 1. / 3f64.sqrt()).abs() < 1e-12));
        let shifted = t.map(|p| add(p, [20., -5., 9.]));
        let moved = nearest_triangle_plane([23.25, -1.75, 14.5], [shifted]).unwrap();
        assert!(moved.distance < 1e-12);
        assert!(
            (moved.plane.offset - hit.plane.offset - dot(hit.plane.normal, [20., -5., 9.])).abs()
                < 1e-12
        );
    }
    #[test]
    fn bounds_and_invalid_inputs() {
        assert_eq!(
            aabb_projection_bounds([[0., 1., 2.], [2., 3., 4.]], [0., 0., 2.]),
            Some([2., 4.])
        );
        let b = aabb_projection_bounds([[0.; 3], [1.; 3]], [1., -1., 1.]).unwrap();
        assert!((b[0] + 1. / 3f64.sqrt()).abs() < 1e-12);
        assert!((b[1] - 2. / 3f64.sqrt()).abs() < 1e-12);
        assert!(Plane::new([0.; 3], 0.).is_none());
        assert_eq!(Plane::new([0., 0., 2.], 6.).unwrap().offset, 3.);
        assert!(nearest_triangle_plane([0.; 3], [[[0.; 3]; 3]]).is_none());
        assert!(nearest_triangle_plane([f64::NAN; 3], [TRI]).is_none());
        assert!(aabb_projection_bounds([[1.; 3], [0.; 3]], [1.; 3]).is_none());
    }
}
