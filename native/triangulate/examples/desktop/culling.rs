//! Conservative placement rejection, shared by the mesh passes and surface picking.
use super::{camera::Camera, model::Scene, parts::Batch};
use nalgebra_glm::{vec3, Vec3};
use std::ops::Range;

type Bounds = [[f32; 3]; 2];

struct Frustum {
    origin: Vec3,
    scale: f32,
    planes: [(Vec3, f32); 6],
}

impl Frustum {
    fn new(camera: &Camera, center: [f32; 3], diameter: f32, aspect: f32) -> Self {
        let [x, y, z, scale] = camera.framing(center, diameter, aspect);
        // mesh.wgsl::project: ±clip.xy <= w, with w = 1 - eye.z/4 in perspective.
        // Rotate plane normals back once, not eight vertices per placement. Never
        // divide by w: bounds may straddle the eye or the near plane.
        let k = if camera.orthographic { 0. } else { 0.25 };
        let side = |x, y| (camera.to_world(vec3(x, y, k)), 1.);
        let z_axis = camera.to_world(vec3(0., 0., 1.));
        Self {
            origin: vec3(x, y, z),
            scale,
            planes: [
                side(1.85 / aspect, 0.),
                side(-1.85 / aspect, 0.),
                side(0., 1.85),
                side(0., -1.85),
                (z_axis, if camera.orthographic { 4. } else { 3.95 }),
                (-z_axis, 96.1), // allow cancellation in depth - w at the far plane
            ],
        }
    }

    // Use the minimum plane projection for rejection, the maximum for the
    // whole-scene fast path. Expand for f32 placement and projection roundoff.
    fn accepts(&self, bounds: Bounds, shift: [f32; 3], entire: bool) -> bool {
        let shift = Vec3::from(shift);
        let [lo, hi] = bounds.map(|p| (Vec3::from(p) + shift - self.origin) * self.scale);
        let center = (lo + hi) * 0.5;
        let magnitude = lo.amax() + hi.amax() + (self.origin.amax() + shift.amax()) * self.scale;
        let pad = 64. * f32::EPSILON * (1. + magnitude);
        let half = (hi - lo).abs() * 0.5 + Vec3::repeat(pad);
        !self.planes.iter().any(|(n, limit)| {
            let radius = n.abs().dot(&half);
            n.dot(&center) + (if entire { radius } else { -radius }) > *limit
        })
    }
}

// Only override the review batches of parts with actual rejections. An empty
// slice skips the part entirely. Keep original GPU instance indices, paint
// offsets, review flags and the winding boundary when splitting surviving runs.
#[derive(Default)]
pub(super) struct Visibility {
    model: Option<wgpu::Buffer>,
    revision: u64,
    spans: Vec<Option<Range<usize>>>,
    runs: Vec<Batch>,
    pub culled: usize,
}

fn model_id(scene: &Scene) -> Option<&wgpu::Buffer> {
    let first = scene.parts.first()?;
    Some(
        first
            .instances
            .as_ref()
            .map_or(&first.positions, |b| &b.transforms),
    )
}

impl Visibility {
    pub fn update(&mut self, scene: Option<&Scene>, camera: &Camera, aspect: f32) {
        self.spans.clear();
        self.runs.clear();
        self.culled = 0;
        self.model = None;
        let Some(scene) = scene else { return };
        // Skip tiny static models; a single draw can still be a large assembly.
        if scene.parts.len() < 8
            && scene.triangles < 1024
            && scene.parts.iter().all(|part| part.instances.is_none())
        {
            return;
        }
        // The normal fitted view needs no placement scan or allocations.
        let frustum = Frustum::new(camera, scene.center, scene.diameter, aspect);
        if frustum.accepts(
            scene.exploded_bounds(camera.explode, camera.legacy_explode),
            [0.; 3],
            true,
        ) {
            return;
        }
        let review = scene.parts_review.state();
        let explosion = scene.explosion.as_ref().filter(|_| camera.explode != 0.);
        self.spans.reserve(scene.parts.len());
        for (index, part) in scene.parts.iter().enumerate() {
            // Strokes expand in screen space; leave them and point sprites alone.
            if part.lines || part.points {
                self.spans.push(None);
                continue;
            }
            let start = self.runs.len();
            let before = self.culled;
            if let Some(instances) = &part.instances {
                let full = [Batch {
                    start: 0,
                    end: instances.count,
                    highlighted: false,
                    transparent: false,
                }];
                for &batch in review.batches(index).unwrap_or(&full) {
                    self.filter(batch, instances.positive_count, |i| {
                        let shift = explosion
                            .and_then(|e| {
                                instances.components.get(i).map(|&id| e.applied_offset(id))
                            })
                            .unwrap_or([0.; 3]);
                        frustum.accepts(instances.bounds[i], shift, false)
                    });
                }
            } else if !frustum.accepts(part.bounds, [0.; 3], false) {
                self.culled += 1;
            }
            if before == self.culled {
                self.runs.truncate(start);
                self.spans.push(None);
            } else {
                self.spans.push(Some(start..self.runs.len()));
            }
        }
        if self.culled == 0 {
            self.spans.clear();
        } else {
            self.model = model_id(scene).cloned();
            self.revision = scene.parts_review.visibility_revision();
        }
    }

    fn filter(&mut self, batch: Batch, split: u32, visible: impl Fn(usize) -> bool) {
        let mut start = batch.start;
        for i in batch.start..batch.end {
            let keep = visible(i as usize);
            if !keep || i == split {
                if start < i {
                    self.runs.push(Batch {
                        start,
                        end: i,
                        ..batch
                    });
                }
                start = i + u32::from(!keep);
                self.culled += usize::from(!keep);
            }
        }
        if start < batch.end {
            self.runs.push(Batch { start, ..batch });
        }
    }

    // The picker uses the last submitted camera. Never reuse its filtered
    // runs for a different upload (e.g. comparison panes) or hidden set.
    pub fn matches(&self, scene: &Scene) -> bool {
        self.model.is_some()
            && self.model.as_ref() == model_id(scene)
            && self.revision == scene.parts_review.visibility_revision()
    }

    pub fn batches(&self, index: usize) -> Option<&[Batch]> {
        Some(&self.runs[self.spans.get(index)?.clone()?])
    }

    pub fn visible(&self, index: usize, instance: u32) -> bool {
        self.batches(index).is_none_or(|runs| {
            let i = runs.partition_point(|b| b.end <= instance);
            runs.get(i).is_some_and(|b| b.start <= instance)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> Camera {
        Camera {
            rotation: nalgebra_glm::quat_identity(),
            ..Camera::default()
        }
    }

    #[test]
    fn rotated_panned_zoomed_view_keeps_crossing_silhouettes() {
        let mut c = camera();
        c.look_at_plane([1., 0., 0.], false);
        c.pan = [0., -4., 2.];
        c.zoom = 2.;
        // World Z maps to horizontal; at eye.z=0 the half-width is 1/1.85.
        let f = Frustum::new(&c, [1., 4., -2.], 0.9, 2.);
        let visible = |bounds| f.accepts(bounds, [0.; 3], false);
        assert!(visible([[1., 0., 0.]; 2]));
        assert!(!visible([[1., 0., 0.55]; 2]));
        assert!(!visible([[1., -0.28, 0.]; 2]));
        assert!(visible([[1., 0., 1. / 1.85], [1., 0., 3.]]));
        let spans_view = [[1., -2., -2.], [1., 2., 2.]];
        assert!(visible(spans_view)); // no corner inside
        assert!(!f.accepts(spans_view, [0.; 3], true));
        assert!(f.accepts([[0.9, -0.1, -0.1], [1.1, 0.1, 0.1]], [0.; 3], true));
    }

    #[test]
    fn exploded_bounds_can_enter_or_leave_the_view() {
        let f = Frustum::new(&camera(), [0.; 3], 0.9, 1.);
        let part = [[2., 0., 0.], [2.1, 0.1, 0.1]];
        assert!(!f.accepts(part, [0.; 3], false));
        assert!(f.accepts(part, [-2., 0., 0.], false));
        assert!(!f.accepts([[0.; 3]; 2], [2., 0., 0.], false));
    }

    #[test]
    fn near_and_far_planes_and_orthographic_depth() {
        for orthographic in [false, true] {
            let c = Camera {
                orthographic,
                ..camera()
            };
            let f = Frustum::new(&c, [0.; 3], 0.9, 1.);
            let visible = |bounds| f.accepts(bounds, [0.; 3], false);
            assert!(visible([[0., 0., 3.95], [0.1, 0.1, 4.2]]));
            assert!(!visible([[0., 0., 4.1]; 2]));
            assert_eq!(visible([[0., 0., 3.97]; 2]), orthographic);
            assert_eq!(visible([[0.4, 0., 2.]; 2]), orthographic);
            assert_eq!(visible([[0.8, 0., -4.]; 2]), !orthographic);
            assert!(visible([[0., 0., -96.]; 2]));
            assert!(!visible([[0., 0., -97.]; 2]));
        }
    }

    #[test]
    fn filtered_batches_preserve_review_flags_and_mirror_split() {
        let mut v = Visibility::default();
        let batch = Batch {
            start: 1,
            end: 8,
            highlighted: true,
            transparent: true,
        };
        v.filter(batch, 4, |i| i != 2 && i != 7);
        v.spans.push(Some(0..v.runs.len()));
        assert_eq!(v.culled, 2);
        assert_eq!(
            v.runs,
            vec![
                Batch { end: 2, ..batch },
                Batch {
                    start: 3,
                    end: 4,
                    ..batch
                },
                Batch {
                    start: 4,
                    end: 7,
                    ..batch
                },
            ]
        );
        assert!(!v.visible(0, 2));
        assert!(v.visible(0, 4));
        assert!(!v.visible(0, 7));
    }
}
