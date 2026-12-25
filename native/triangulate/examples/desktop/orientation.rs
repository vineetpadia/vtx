//! Orthographic view cube. Rendering and hit testing use the same nine regions per face.
use super::{axes::Change, camera::Camera, model::Scene};
use egui::{vec2, Align2, Color32, FontId, Mesh, Painter, Pos2, Sense, Stroke, Vec2};
use nalgebra_glm as glm;

const HALF: f32 = 32.;
const CUT: f32 = 0.53;
const AMBER: Color32 = Color32::from_rgb(246, 187, 117);
const SIZE: f32 = 144.;

pub fn show(ctx: &egui::Context, camera: &mut Camera, scene: &Scene) -> (Option<Change>, bool) {
    let screen = ctx.screen_rect();
    let canvas = ctx.available_rect();
    if scene.plan_view
        || screen.width() < 400.
        || screen.height() < 300.
        || canvas.width() < SIZE + 24.
        || canvas.height() < SIZE + 32.
    {
        return (None, false);
    }
    let mut four_views = false;
    let size = Vec2::splat(SIZE);
    // The inspector may grow under the cube. Never let its hit area cover a panel.
    let mut change = None;
    let pos = canvas.right_top() + vec2(-18. - SIZE, 6.);
    egui::Area::new(egui::Id::new("orientation_cube"))
        .fixed_pos(pos)
        .default_size(size)
        .movable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    true,
                    "Orientation cube · Fit model",
                )
            });
            let center = rect.center();
            let painter = ui.painter_at(rect);
            let fit = rect.right_bottom() - Vec2::splat(14.);
            let pointer = response
                .interact_pointer_pos()
                .or_else(|| response.hover_pos());
            let on_fit = pointer.is_some_and(|p| p.distance(fit) <= 14.);
            let four = rect.left_bottom() + vec2(14., -14.);
            let on_four = pointer.is_some_and(|p| p.distance(four) <= 14.);
            if response.dragged() {
                let d = response.drag_delta();
                camera.orbit([d.x, d.y], 2.);
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            }
            // The cube shows the viewer's directions; only the axes are the model's.
            let turned = |camera: &Camera| camera.rotation * glm::quat_conjugate(&camera.base);
            let mut faces = visible_faces(&turned(camera), center);
            let mut hover = pointer
                .filter(|_| !on_fit && !on_four && !response.dragged())
                .and_then(|p| pick(&faces, p));
            if response.hovered() && !response.dragged() {
                ctx.set_cursor_icon(if on_fit || on_four || hover.is_some() {
                    egui::CursorIcon::PointingHand
                } else {
                    egui::CursorIcon::Grab
                });
            }
            four_views = response.clicked() && on_four;
            if response.clicked() && !on_four && (pointer.is_none() || on_fit || hover.is_some()) {
                if let Some(direction) = hover.take() {
                    camera.rotation = snap(direction) * camera.base;
                    faces = visible_faces(&turned(camera), center);
                }
                camera.frame(scene, screen.width() / screen.height());
            }
            paint_cube(
                &painter,
                center,
                &turned(camera),
                &camera.base,
                &faces,
                hover,
                camera.light_background,
            );
            fit_button(
                &painter,
                fit,
                response.has_focus() || (on_fit && response.hovered()),
            );
            four_button(&painter, four, on_four && response.hovered());
            response.context_menu(|ui| change = menu(ui, camera));
            if on_four {
                response.clone().on_hover_text("Four views · 4");
            }
            if on_fit {
                response.on_hover_text("Fit model");
            }
        });
    (change, four_views)
}

fn four_button(painter: &Painter, center: Pos2, hover: bool) {
    painter.circle_filled(center, 13., if hover { AMBER } else { Color32::from_rgb(233, 239, 245) });
    let stroke = Stroke::new(1.25, Color32::from_rgb(59, 78, 96));
    for x in [-3.4, 3.4] {
        for y in [-3.4, 3.4] {
            let cell = egui::Rect::from_center_size(center + vec2(x, y), Vec2::splat(4.8));
            painter.rect_stroke(cell, 0.5, stroke, egui::StrokeKind::Middle);
        }
    }
}

/// Choices shared by the Views menu and the cube.
pub fn menu(ui: &mut egui::Ui, camera: &Camera) -> Option<Change> {
    use super::axes;
    let mut change = None;
    for (label, target, choice) in [("Y up", axes::y_up(), Change::YUp), ("Z up", axes::z_up(), Change::ZUp)] {
        if ui.selectable_label(axes::same(&camera.base, &target), label).clicked() {
            change = Some(choice);
        }
    }
    if ui.button("Use this view as Front").clicked() {
        change = Some(Change::ThisView);
    }
    if ui.button("Reset orientation").clicked() {
        change = Some(Change::Reset);
    }
    ui.separator();
    ui.weak("Or right-click a face:\nSet as Top, Set as Front");
    if change.is_some() {
        ui.close();
    }
    change
}

// Match the Views menu: identity is Front, positive pitch is Top.
fn snap(n: glm::Vec3) -> glm::Quat {
    let horizontal = n.x.hypot(n.z);
    let yaw = if horizontal == 0. {
        0.
    } else {
        (-n.x).atan2(n.z)
    };
    glm::quat_angle_axis(n.y.atan2(horizontal), &glm::vec3(1., 0., 0.))
        * glm::quat_angle_axis(yaw, &glm::vec3(0., 1., 0.))
}

fn project(rotation: &glm::Quat, v: glm::Vec3) -> Vec2 {
    let p = glm::quat_rotate_vec3(rotation, &v);
    vec2(p.x, -p.y)
}

struct Face {
    normal: glm::Vec3,
    center: Pos2,
    right: Vec2,
    down: Vec2,
    u: glm::Vec3,
    v: glm::Vec3,
    label: &'static str,
    shade: u8,
}

fn visible_faces(rotation: &glm::Quat, center: Pos2) -> Vec<Face> {
    let mut faces = Vec::with_capacity(3);
    for (i, labels) in [["Left", "Right"], ["Bottom", "Top"], ["Back", "Front"]]
        .iter()
        .enumerate()
    {
        let mut normal = glm::Vec3::zeros();
        normal[i] = 1.;
        let mut view = glm::quat_rotate_vec3(rotation, &normal);
        if view.z.abs() * HALF < 0.25 {
            continue;
        }
        if view.z < 0. {
            normal = -normal;
            view = -view;
        }
        let u = match i {
            0 => glm::vec3(0., 0., -normal.x),
            1 => glm::vec3(1., 0., 0.),
            _ => glm::vec3(normal.z, 0., 0.),
        };
        let v = u.cross(&normal);
        faces.push(Face {
            normal,
            u,
            v,
            center: center + vec2(view.x, -view.y) * HALF,
            right: project(rotation, u),
            down: project(rotation, v),
            label: labels[usize::from(normal[i] > 0.)],
            shade: (206. + view.y * 27. - view.x * 19. + view.z * 12.) as u8,
        });
    }
    faces
}

impl Face {
    fn point(&self, x: f32, y: f32) -> Pos2 {
        self.center + (self.right * x + self.down * y) * HALF
    }

    // Explicit triangles avoid the unbounded stroke miters of a nearly edge-on polygon.
    fn quad(&self, mesh: &mut Mesh, x: [f32; 2], y: [f32; 2], color: Color32) {
        let i = mesh.vertices.len() as u32;
        for (a, b) in [(0, 0), (1, 0), (1, 1), (0, 1)] {
            mesh.colored_vertex(self.point(x[a], y[b]), color);
        }
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i, i + 2, i + 3);
    }

    fn label(&self, painter: &Painter) {
        if cross(self.right, self.down) < 0.29 {
            return;
        }
        let text = painter.layout_no_wrap(
            self.label.into(),
            FontId::proportional(12.),
            Color32::from_rgb(41, 56, 71),
        );
        let [w, h] = painter.ctx().fonts(|f| f.font_image_size());
        let row = &text.rows[0];
        let mut mesh = row.visuals.mesh.clone();
        let middle = row.visuals.mesh_bounds.center();
        let scale = (2. * HALF * CUT / row.size.x).min(1.);
        for vertex in &mut mesh.vertices {
            let d = (vertex.pos - middle) * scale;
            vertex.pos = self.center + self.right * d.x + self.down * d.y;
            vertex.uv.x /= w as f32;
            vertex.uv.y /= h as f32;
        }
        painter.add(mesh);
    }
}

fn cross(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

fn pick(faces: &[Face], p: Pos2) -> Option<glm::Vec3> {
    for face in faces {
        let d = (p - face.center) / HALF;
        let area = cross(face.right, face.down);
        let x = cross(d, face.down) / area;
        let y = cross(face.right, d) / area;
        if x.abs() <= 1.001 && y.abs() <= 1.001 {
            let zone = |v: f32| if v.abs() <= CUT { 0. } else { v.signum() };
            return Some(face.normal + face.u * zone(x) + face.v * zone(y));
        }
    }
    None
}

fn paint_cube(
    painter: &Painter,
    center: Pos2,
    rotation: &glm::Quat,
    base: &glm::Quat,
    faces: &[Face],
    hover: Option<glm::Vec3>,
    light: bool,
) {
    let mut mesh = Mesh::default();
    for face in faces {
        let c = face.shade;
        face.quad(
            &mut mesh,
            [-1., 1.],
            [-1., 1.],
            Color32::from_rgb(c, c + 6, c + 13),
        );
        if let Some(n) = hover.filter(|n| n.dot(&face.normal) > 0.) {
            let span = |a: f32| {
                if a < 0. {
                    [-1., -CUT]
                } else if a > 0. {
                    [CUT, 1.]
                } else {
                    [-CUT, CUT]
                }
            };
            face.quad(&mut mesh, span(n.dot(&face.u)), span(n.dot(&face.v)), AMBER);
        }
    }
    painter.add(mesh);
    for face in faces {
        for s in [-CUT, CUT] {
            let grid = Stroke::new(0.65, Color32::from_black_alpha(26));
            painter.line_segment([face.point(s, -1.), face.point(s, 1.)], grid);
            painter.line_segment([face.point(-1., s), face.point(1., s)], grid);
        }
        face.label(painter);
    }
    axes(painter, center, rotation, base, light);
}

fn axes(painter: &Painter, center: Pos2, rotation: &glm::Quat, base: &glm::Quat, light: bool) {
    let colors = if light {
        [[197, 83, 81], [56, 150, 88], [92, 102, 195]]
    } else {
        [[232, 140, 138], [135, 207, 148], [156, 160, 240]]
    };
    let basis = [glm::Vec3::x(), glm::Vec3::y(), glm::Vec3::z()];
    let depth = basis.map(|axis| glm::quat_rotate_vec3(rotation, &axis).z);
    for (name, axis) in basis.iter().enumerate() {
        // Follow a cube edge when the model axis is parallel to one.
        let model = glm::quat_rotate_vec3(base, axis);
        let along = (0..3).find(|&i| model[i].abs() > 0.9999);
        let i = along.unwrap_or(0);
        let d = project(rotation, if along.is_some() { basis[i] } else { model });
        if d.length() < 0.2 {
            continue;
        }
        // Use the nearest parallel edge if the negative corner is hidden.
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        let mut origin = glm::vec3(-1., -1., -1.);
        if depth[j] > 0. && depth[k] > 0. {
            // When all three positive faces are visible, alternate silhouette
            // edges so arrowheads cannot meet at the same cube corner.
            let side = if depth[i] > 0. || depth[k] >= depth[j] {
                k
            } else {
                j
            };
            origin[side] = 1.;
        }
        let mut start = center + project(rotation, origin) * HALF;
        let mut end = start + d * (HALF * 2.);
        if along.is_none() {
            (start, end) = (center, center + d * (HALF * 1.6));
        } else if model[i] < 0. {
            std::mem::swap(&mut start, &mut end);
        }
        let dir = (end - start).normalized();
        let side = dir.rot90() * 3.5;
        let [r, g, b] = colors[name];
        let color = Color32::from_rgb(r, g, b);
        painter.line_segment([start, end], Stroke::new(2.5, color));
        let mut tip = Mesh::default();
        for point in [end - side, end + side, end + dir * 8.] {
            tip.colored_vertex(point, color);
        }
        tip.add_triangle(0, 1, 2);
        painter.add(tip);
        painter.text(
            end + dir * 13.,
            Align2::CENTER_CENTER,
            ["x", "y", "z"][name],
            FontId::proportional(12.),
            color,
        );
    }
}

fn fit_button(painter: &Painter, center: Pos2, hover: bool) {
    painter.circle_filled(
        center,
        13.,
        if hover {
            AMBER
        } else {
            Color32::from_rgb(233, 239, 245)
        },
    );
    let stroke = Stroke::new(1.25, Color32::from_rgb(59, 78, 96));
    for x in [-1., 1.] {
        for y in [-1., 1.] {
            let p = center + vec2(x, y) * 7.;
            painter.line_segment([p, p - vec2(x * 3., 0.)], stroke);
            painter.line_segment([p, p - vec2(0., y * 3.)], stroke);
        }
    }
    let ring = [
        vec2(0., -5.),
        vec2(4., -2.5),
        vec2(4., 2.5),
        vec2(0., 5.),
        vec2(-4., 2.5),
        vec2(-4., -2.5),
    ];
    for i in 0..6 {
        let p = center + ring[i];
        painter.line_segment([p, center + ring[(i + 1) % 6]], stroke);
        if i % 2 == 1 {
            painter.line_segment([center, p], stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_26_targets_pick_and_snap_toward_the_viewer() {
        for x in -1..=1 {
            for y in -1..=1 {
                for z in -1..=1 {
                    if (x, y, z) == (0, 0, 0) {
                        continue;
                    }
                    let n = glm::vec3(x as f32, y as f32, z as f32);
                    let v = glm::quat_rotate_vec3(&snap(n), &n.normalize());
                    assert!((v - glm::vec3(0., 0., 1.)).norm() < 1e-5);
                    let faces = visible_faces(&snap(n), Pos2::ZERO);
                    assert_eq!(pick(&faces, Pos2::ZERO), Some(n));
                }
            }
        }
    }
    #[test]
    fn grazing_faces_stay_inside_the_widget_at_any_roll() {
        let ctx = egui::Context::default();
        for angle in [0., 0.001, 0.008, 0.01, 0.02, 0.05, 0.1] {
            let q = glm::quat_angle_axis(0.33, &glm::Vec3::z())
                * glm::quat_angle_axis(angle, &glm::Vec3::y());
            let center = egui::pos2(160., 160.);
            let faces = visible_faces(&q, center);
            let output = ctx.run(Default::default(), |ctx| {
                paint_cube(
                    &ctx.debug_painter(),
                    center,
                    &q,
                    &glm::quat_identity(),
                    &faces,
                    Some(glm::vec3(1., 1., 1.)),
                    true,
                );
            });
            for shape in ctx.tessellate(output.shapes, output.pixels_per_point) {
                if let egui::epaint::Primitive::Mesh(mesh) = shape.primitive {
                    for v in mesh.vertices {
                        assert!(
                            (v.pos - center).abs().max_elem() <= SIZE / 2. + 1.,
                            "outlier: {:?}",
                            v.pos
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn positive_x_is_right_when_front_faces_the_viewer() {
        let label = |n| visible_faces(&snap(n), Pos2::ZERO)[0].label;
        assert_eq!(label(glm::Vec3::z()), "Front");
        assert!(project(&glm::quat_identity(), glm::Vec3::x()).x > 0.);
        assert_eq!(label(glm::Vec3::x()), "Right");
        assert_eq!(label(-glm::Vec3::x()), "Left");
        assert_eq!(label(glm::Vec3::y()), "Top");
    }
    #[test]
    fn face_edge_and_corner_have_distinct_targets() {
        let faces = visible_faces(&glm::quat_identity(), Pos2::ZERO);
        let target = |x, y| pick(&faces, egui::pos2(x, y));
        assert_eq!(target(0., 0.), Some(glm::vec3(0., 0., 1.)));
        assert_eq!(target(HALF - 5., 0.), Some(glm::vec3(1., 0., 1.)));
        assert_eq!(target(HALF - 5., -HALF + 5.), Some(glm::vec3(1., 1., 1.)));
        assert_eq!(target(HALF + 10., 0.), None);
    }
}
