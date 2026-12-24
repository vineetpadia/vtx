//! Section handle. Only the grip is an egui widget; the guides are paint only.
use super::{
    camera::{aspect, Camera},
    model::Scene,
    section,
};
use egui::{pos2, vec2, Color32, Stroke, Vec2};
use nalgebra_glm as glm;

struct Axis {
    direction: Vec2,
    travel: f32,
    depth: f32,
}

impl Axis {
    // At the current cut, projected displacement for a normalized step t is
    // tangent * t / (1 + depth * t). Invert it for perspective-correct dragging.
    fn new(tangent: Vec2, depth: f32) -> Self {
        let length = tangent.length();
        if length < 12. {
            // End-on: the projected normal has no reliable direction.
            Self {
                direction: vec2(0., -1.),
                travel: 220.,
                depth: 0.,
            }
        } else {
            Self {
                direction: tangent / length,
                travel: length.max(72.),
                depth,
            }
        }
    }

    fn drag(&self, position: f32, delta: Vec2, fine: bool) -> f32 {
        let d = delta.dot(self.direction) * if fine { 0.1 } else { 1. };
        (position + d / (self.travel - d * self.depth).max(0.001)).clamp(0., 1.)
    }
}

pub fn show(
    ctx: &egui::Context,
    scene: &Scene,
    camera: &Camera,
    size: [u32; 2],
    normal: [f32; 3],
    position: &mut f32,
    flip: bool,
) -> bool {
    let clip = ctx.available_rect();
    let grip = Vec2::splat(28.);
    let [min, max] = section::projection_bounds(scene, camera, normal);
    let span = max - min;
    if size.contains(&0)
        || clip.width() < grip.x
        || clip.height() < grip.y
        || !span.is_finite()
        || span <= 0.
        || !position.is_finite()
    {
        return false;
    }
    let bounds = scene.exploded_bounds(camera.explode, camera.legacy_explode);
    let [lo, hi] = bounds.map(glm::Vec3::from);
    let center = lo + (hi - lo) * 0.5;
    let n = glm::Vec3::from(normal);
    let anchor = |t: f32| center + n * ((min + t * span - center.dot(&n)) / n.norm_squared());
    let ppp = ctx.pixels_per_point();
    let project = |p: glm::Vec3| {
        let [x, y] = camera.project(p.into(), scene, size)?;
        (x.is_finite() && y.is_finite()).then(|| pos2(x / ppp, y / ppp))
    };
    let p = anchor(*position);
    let Some(screen) = project(p) else {
        return false;
    };
    let advance = n * (span / n.norm_squared());
    let (_, w) = camera.view_point(p.into(), scene, aspect(size));
    let (_, next_w) = camera.view_point((p + advance).into(), scene, aspect(size));
    let step = glm::quat_rotate_vec3(&camera.rotation, &advance);
    let scale = 1. / (camera.per_pixel(scene.diameter, size) * ppp * w);
    let depth = (next_w - w) / w;
    let origin = pos2(size[0] as f32, size[1] as f32) / (2. * ppp);
    let axis = Axis::new(
        vec2(step.x, -step.y) * scale - (screen - origin) * depth,
        depth,
    );
    let inset = clip.shrink(grip.x * 0.5);
    let before = *position;
    let response = egui::Area::new(egui::Id::new("section_grip"))
        .fixed_pos(inset.clamp(screen) - grip * 0.5)
        .default_size(grip)
        .movable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.allocate_exact_size(grip, egui::Sense::click_and_drag())
                .1
        })
        .inner;
    let dragging = response.dragged_by(egui::PointerButton::Primary);
    if response.double_clicked() {
        *position = 0.5;
    } else if dragging && !ctx.input(|i| i.pointer.primary_pressed()) {
        *position = axis.drag(
            before,
            response.drag_delta(),
            ctx.input(|i| i.modifiers.shift),
        );
    }
    let changed = *position != before;
    if changed {
        ctx.request_repaint();
    }

    let painter = ctx.layer_painter(response.layer_id).with_clip_rect(clip);
    let (ink, accent) = if camera.light_background {
        (Color32::WHITE, Color32::from_rgb(0, 104, 151))
    } else {
        (
            Color32::from_rgb(18, 30, 42),
            Color32::from_rgb(100, 211, 255),
        )
    };
    let cut = anchor(*position);
    let at = inset.clamp(project(cut).unwrap_or(screen));
    let active = dragging || response.hovered();
    if active {
        ctx.set_cursor_icon(if dragging {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });
        let polygon = contour(lo, hi, n, cut);
        // Independent segments avoid miter spikes as the plane turns edge-on.
        for (a, b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
            if let (Some(a), Some(b)) = (project(*a), project(*b)) {
                if a.distance(b) > 0.5 {
                    painter.line_segment([a, b], Stroke::new(1.3, accent.gamma_multiply(0.72)));
                }
            }
        }
    }
    // The stronger arrow points toward the removed side. Flip never changes
    // the position coordinate or reverses the drag gesture.
    for sign in [-1., 1.] {
        let u = axis.direction * sign;
        let side = vec2(-u.y, u.x) * 3.5;
        let tip = at + u * if active { 25. } else { 12. };
        let base = tip - u * 4.;
        let color = if (sign < 0.) == flip {
            accent
        } else {
            accent.gamma_multiply(0.65)
        };
        for stroke in [Stroke::new(3.6, ink), Stroke::new(1.9, color)] {
            for end in [at, base + side, base - side] {
                painter.line_segment([tip, end], stroke);
            }
        }
    }
    painter.circle(
        at,
        if active { 6. } else { 4.5 },
        accent,
        Stroke::new(1.5, ink),
    );
    changed
}

// Intersect the plane with the twelve exploded-box edges. Sort in plane
// coordinates, not projected space, so edge-on views retain the same order.
fn contour(lo: glm::Vec3, hi: glm::Vec3, n: glm::Vec3, cut: glm::Vec3) -> Vec<glm::Vec3> {
    let mut points = Vec::with_capacity(6);
    for i in 0..3 {
        if n[i] == 0. {
            continue;
        }
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        for a in [lo[j], hi[j]] {
            for b in [lo[k], hi[k]] {
                let mut p = cut;
                p[j] = a;
                p[k] = b;
                p[i] = cut[i] - n.dot(&(p - cut)) / n[i];
                if (lo[i]..=hi[i]).contains(&p[i]) && !points.contains(&p) {
                    points.push(p);
                }
            }
        }
    }
    if points.len() >= 3 {
        let center = points.iter().copied().sum::<glm::Vec3>() / points.len() as f32;
        let u = points[0] - center;
        let v = n.cross(&u);
        let angle = |p: &glm::Vec3| (p - center).dot(&v).atan2((p - center).dot(&u));
        points.sort_by(|a, b| angle(a).total_cmp(&angle(b)));
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_motion_and_precision() {
        let axis = Axis::new(vec2(200., 0.), 0.);
        assert_eq!(axis.drag(0.37, Vec2::ZERO, true), 0.37);
        assert_eq!(axis.drag(0.5, vec2(50., 80.), false), 0.75);
        assert_eq!(axis.drag(0.5, vec2(50., 80.), true), 0.525);
        assert_eq!(axis.drag(0.5, vec2(-500., 0.), false), 0.);
    }

    #[test]
    fn perspective_and_end_on() {
        let axis = Axis::new(vec2(180., 0.), -0.4);
        assert!((axis.drag(0.5, vec2(50., 0.), false) - 0.75).abs() < 1e-6);
        let end = Axis::new(Vec2::ZERO, 0.5);
        assert_eq!(end.drag(0.5, vec2(0., -55.), false), 0.75);
    }

    #[test]
    fn box_plane_intersections() {
        let lo = glm::Vec3::zeros();
        let hi = glm::Vec3::repeat(2.);
        let mid = hi * 0.5;
        assert_eq!(contour(lo, hi, glm::vec3(1., 0., 0.), lo).len(), 4);
        let hex = contour(lo, hi, mid, mid);
        assert_eq!(hex.len(), 6);
        for p in hex {
            assert_eq!(p.dot(&mid), 3.);
        }
    }
}
