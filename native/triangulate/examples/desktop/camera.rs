use super::model::Scene;
use nalgebra_glm as glm;
use serde::{Deserialize, Serialize};

#[derive(Debug, Copy, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayStyle {
    #[default]
    Original,
    Monochrome,
    Components,
    XRay,
}

impl DisplayStyle {
    pub const ALL: [Self;4] = [Self::Original, Self::Monochrome, Self::Components, Self::XRay];
    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original colors", Self::Monochrome => "Monochrome",
            Self::Components => "Colors by component", Self::XRay => "X-ray",
        }
    }
}

/// Additional restrictions on the retained half-space, in world units.
/// A zero camera.clip disables the whole volume, including during face picks.
#[derive(Debug, Copy, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum SectionVolume {
    #[default]
    Plane,
    Slab { thickness: f32 },
    Box { min: [f32; 3], max: [f32; 3] },
}

impl SectionVolume {
    pub fn valid(self) -> bool {
        match self {
            Self::Plane => true,
            Self::Slab { thickness } => thickness.is_finite() && thickness > 0.,
            Self::Box { min, max } => (0..3).all(|i| {
                min[i].is_finite() && max[i].is_finite() && min[i] <= max[i]
            }),
        }
    }
}

#[derive(Clone)]
pub struct Camera {
    pub rotation: glm::Quat,
    /// Which way the model stands; see `axes`. Named views are relative to it.
    pub base: glm::Quat,
    pub zoom: f32,
    pub edges: bool,
    pub light_background: bool,
    pub cad_lighting: bool,
    pub pan: [f32; 3],
    pub clip: [f32; 4],
    pub style: DisplayStyle,
    pub section_volume: SectionVolume,
    pub orthographic: bool,
    pub explode: f32,
    pub legacy_explode: bool,
}
/// Named views as (name, yaw, pitch). Front looks along -Z with +Y up.
pub const VIEWS: [(&str, f32, f32); 7] = {
    use std::f32::consts::{FRAC_PI_2, PI};
    [
        ("Isometric", -0.6, 0.4),
        ("Front", 0., 0.),
        ("Back", PI, 0.),
        ("Left", FRAC_PI_2, 0.),
        ("Right", -FRAC_PI_2, 0.),
        ("Top", 0., FRAC_PI_2),
        ("Bottom", 0., -FRAC_PI_2),
    ]
};
pub fn view_rotation(name: &str) -> Option<glm::Quat> {
    let (_, yaw, pitch) = VIEWS.iter().find(|(label, _, _)| label.eq_ignore_ascii_case(name))?;
    Some(glm::quat_angle_axis(*pitch, &glm::vec3(1., 0., 0.)) * glm::quat_angle_axis(*yaw, &glm::vec3(0., 1., 0.)))
}
/// Width over height of a viewport in pixels.
pub fn aspect(size: [u32; 2]) -> f32 {
    size[0] as f32 / size[1].max(1) as f32
}
fn initial_rotation() -> glm::Quat {
    glm::quat_angle_axis(0.4, &glm::vec3(1., 0., 0.))
        * glm::quat_angle_axis(-0.6, &glm::vec3(0., 1., 0.))
}
impl Default for Camera {
    fn default() -> Self {
        let classic = std::env::var("VTX_VIEW_STYLE").is_ok_and(|s| s == "classic");
        Self {
            rotation: initial_rotation(),
            base: glm::quat_identity(),
            zoom: 1.,
            edges: !classic,
            light_background: !classic,
            cad_lighting: !classic,
            pan: [0.; 3],
            clip: [0.; 4],
            style: DisplayStyle::default(),
            section_volume: SectionVolume::default(),
            orthographic: false,
            explode: 0.,
            legacy_explode: false,
        }
    }
}
impl Camera {
    pub fn style_controls(&mut self, ui: &mut egui::Ui) -> bool {
        let before = self.style;
        ui.separator();
        for style in DisplayStyle::ALL {
            if ui.selectable_value(&mut self.style, style, style.label()).clicked() {
                ui.close();
            }
        }
        before != self.style
    }

    pub fn section_controls(&mut self, ui: &mut egui::Ui, scene: &Scene) -> bool {
        use SectionVolume::*;
        let before = self.section_volume;
        let [lo, hi] = scene.exploded_bounds(self.explode, self.legacy_explode);
        let span = (0..3).map(|i| hi[i] - lo[i]).fold(0., f32::max).max(f32::EPSILON);
        ui.separator();
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.section_volume, Plane, "Single cut");
            let slab = matches!(before, Slab { .. });
            let boxed = matches!(before, Box { .. });
            if ui.selectable_label(slab, "Slab").clicked() && !slab {
                let [x, y, z, _] = self.clip;
                let [a, b] = super::section::projection_bounds(scene, self, [x, y, z]);
                let depth = if b > a { b - a } else { span };
                self.section_volume = Slab { thickness: depth * 0.2 };
            }
            if ui.selectable_label(boxed, "Box").clicked() && !boxed {
                self.section_volume = Box {
                    min: lo,
                    max: [0, 1, 2].map(|i| hi[i] - (hi[i] - lo[i]) * 0.2),
                };
            }
        });
        let (scale, unit) = scene.meters_per_unit.map_or((1., "model units"), |m| (m * 1000., "mm"));
        match &mut self.section_volume {
            Plane => (),
            Slab { thickness } => {
                ui.label(format!("Thickness ({unit})"));
                let mut value = f64::from(*thickness) * scale;
                let extent = f64::from(span) * scale;
                ui.scope(|ui| {
                    ui.spacing_mut().slider_width = (ui.available_width() - 92.).max(64.);
                    if ui.add(egui::Slider::new(&mut value, extent * 1e-5..=extent * 2.)
                        .logarithmic(true).max_decimals(6)).changed() {
                        *thickness = (value / scale) as f32;
                    }
                });
                ui.small("Uncapped · thickness extends into the kept side. Flip to reverse.");
            }
            Box { min, max } => {
                ui.label(format!("Box limits · min / max ({unit})"));
                for (i, axis) in ["X", "Y", "Z"].iter().copied().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(axis);
                        let edit = |ui: &mut egui::Ui, end: &mut f32, low: f32, high: f32| {
                            let mut value = f64::from(*end) * scale;
                            if ui.add(egui::DragValue::new(&mut value)
                                .speed(f64::from((hi[i] - lo[i]).max(span * 1e-5)) * scale / 500.)
                                .range(f64::from(low) * scale..=f64::from(high) * scale)
                                .max_decimals(6)).changed() {
                                *end = (value / scale) as f32;
                            }
                        };
                        let (low, high) = (lo[i].min(min[i]), hi[i].max(max[i]));
                        edit(ui, &mut min[i], low, max[i]);
                        edit(ui, &mut max[i], min[i], high);
                    });
                }
                if ui.button("Fit box to model").clicked() {
                    *min = lo;
                    *max = hi;
                }
                ui.small("Uncapped · keep the part of the cut inside this box. Drag limits or click to type.");
            }
        }
        self.section_volume != before
    }

    /// Match the origin and scale sent to mesh.wgsl, including f32 rounding.
    pub(super) fn framing(&self, center: [f32; 3], diameter: f32, aspect: f32) -> [f32; 4] {
        let [x, y, z] = center;
        [x + self.pan[0], y + self.pan[1], z + self.pan[2], 0.9 * aspect.min(1.) * self.zoom / diameter]
    }

    /// A model point in view space after the framing scale, and its
    /// perspective divisor (1 in orthographic views).
    pub fn view_point(&self, point: [f32; 3], scene: &Scene, aspect: f32) -> (glm::Vec3, f32) {
        let scale = 0.9 * aspect.min(1.) * self.zoom / scene.diameter;
        let p = glm::vec3(
            point[0] - scene.center[0] - self.pan[0],
            point[1] - scene.center[1] - self.pan[1],
            point[2] - scene.center[2] - self.pan[2],
        ) * scale;
        let p = glm::quat_rotate_vec3(&self.rotation, &p);
        (p, if self.orthographic { 1. } else { (4. - p.z) * 0.25 })
    }
    pub fn project(&self, point: [f32; 3], scene: &Scene, size: [u32; 2]) -> Option<[f32; 2]> {
        let aspect = aspect(size);
        let (p, w) = self.view_point(point, scene, aspect);
        if w <= 0.01 {
            return None;
        }
        Some([
            (p.x * 1.85 / aspect / w + 1.) * size[0] as f32 * 0.5,
            (1. - p.y * 1.85 / w) * size[1] as f32 * 0.5,
        ])
    }
    pub fn project_f64(&self, point: [f64; 3], scene: &Scene, size: [u32; 2]) -> Option<[f64; 2]> {
        self.project(point.map(|v| v as f32), scene, size)
            .map(|p| p.map(f64::from))
    }
    /// Extra GPU clip parameters, also part of the screen-edge cache key.
    pub(super) fn volume_params(&self) -> [f32; 8] {
        if self.clip[..3] == [0.; 3] {
            return [0.; 8];
        }
        match self.section_volume {
            SectionVolume::Plane => [0.; 8],
            SectionVolume::Slab { thickness } => [0., 0., 0., thickness, 0., 0., 0., 1.],
            SectionVolume::Box { min, max } => [min[0], min[1], min[2], 0., max[0], max[1], max[2], 2.],
        }
    }
    /// Evaluate each half-space separately: an edge can enter through one
    /// face and leave through another, even with both endpoints outside.
    pub(super) fn cut_distances(&self, p: [f64; 3]) -> impl Iterator<Item = f64> {
        let [x, y, z, offset] = self.clip.map(f64::from);
        let mut d = [0.; 7];
        let mut count = 0;
        if [x, y, z] != [0.; 3] {
            d[0] = x * p[0] + y * p[1] + z * p[2] - offset;
            count = 1;
            match self.section_volume {
                SectionVolume::Plane => (),
                SectionVolume::Slab { thickness } => {
                    d[1] = -d[0] - f64::from(thickness);
                    count = 2;
                }
                SectionVolume::Box { min, max } => {
                    for i in 0..3 {
                        d[1 + i] = f64::from(min[i]) - p[i];
                        d[4 + i] = p[i] - f64::from(max[i]);
                    }
                    count = 7;
                }
            }
        }
        IntoIterator::into_iter(d).take(count)
    }
    pub fn beyond_cut(&self, p: [f64; 3]) -> Option<f64> {
        self.cut_distances(p).reduce(f64::max)
    }
    pub fn clipped(&self, p: [f64; 3]) -> bool {
        self.beyond_cut(p).is_some_and(|d| d > 0.)
    }
    pub(super) fn to_world(&self, v: glm::Vec3) -> glm::Vec3 {
        glm::quat_rotate_vec3(&glm::quat_conjugate(&self.rotation), &v)
    }
    /// Model units per physical pixel on the view plane.
    pub(super) fn per_pixel(&self, diameter: f32, size: [u32; 2]) -> f32 {
        let aspect = size[0].max(1) as f32 / size[1].max(1) as f32;
        diameter / (0.9 * aspect.min(1.) * self.zoom) * 2. / (1.85 * size[1].max(1) as f32)
    }
    pub fn pan_by(&mut self, delta: [f32; 2], diameter: f32, size: [u32; 2]) {
        let unit = self.per_pixel(diameter, size);
        let offset = self.to_world(glm::vec3(-delta[0] * unit, delta[1] * unit, 0.));
        for i in 0..3 {
            self.pan[i] += offset[i];
        }
    }
    pub fn orbit(&mut self, delta: [f32; 2], speed: f32) {
        let axis = glm::vec3(delta[1], delta[0], 0.);
        let distance = axis.norm();
        if distance > 0. {
            self.rotate(glm::quat_angle_axis(
                distance * 0.008 * speed,
                &(axis / distance),
            ));
        }
    }
    pub fn roll(&mut self, delta: f32, speed: f32) {
        self.rotate(glm::quat_angle_axis(
            -delta * 0.008 * speed,
            &glm::vec3(0., 0., 1.),
        ));
    }
    fn rotate(&mut self, delta: glm::Quat) {
        // Keep the model's projected center stationary after panning. Rotation
        // is about the model, rather than making it orbit the screen center.
        let screen_pan = glm::quat_rotate_vec3(
            &self.rotation,
            &glm::vec3(self.pan[0], self.pan[1], self.pan[2]),
        );
        self.rotation = glm::quat_normalize(&(delta * self.rotation));
        self.pan = self.to_world(screen_pan).into();
    }
    /// The rotation of a named view for this model.
    pub fn view(&self, name: &str) -> Option<glm::Quat> {
        view_rotation(name).map(|rotation| rotation * self.base)
    }
    pub fn look_at_plane(&mut self, normal: [f32; 3], flipped: bool) {
        let sign = if flipped { -1. } else { 1. };
        let n = glm::vec3(normal[0] * sign, normal[1] * sign, normal[2] * sign);
        let n = glm::quat_rotate_vec3(&self.base, &n);
        let z = glm::vec3(0., 0., 1.);
        let dot = glm::dot(&n, &z).clamp(-1., 1.);
        let turn = if dot > 0.999999 {
            glm::quat_identity()
        } else if dot < -0.999999 {
            glm::quat_angle_axis(std::f32::consts::PI, &glm::vec3(0., 1., 0.))
        } else {
            glm::quat_angle_axis(dot.acos(), &glm::normalize(&glm::cross(&n, &z)))
        };
        self.rotation = turn * self.base;
    }
    pub fn zoom_at(
        &mut self,
        exponent: f32,
        anchor: Option<[f32; 2]>,
        diameter: f32,
        size: [u32; 2],
    ) {
        let before = self.per_pixel(diameter, size);
        self.zoom = (self.zoom * exponent.clamp(-10., 10.).exp()).clamp(0.05, 30.);
        if let Some([x, y]) = anchor {
            let change = before - self.per_pixel(diameter, size);
            let offset = self.to_world(glm::vec3(
                (x - size[0] as f32 * 0.5) * change,
                (size[1] as f32 * 0.5 - y) * change,
                0.,
            ));
            for i in 0..3 {
                self.pan[i] += offset[i];
            }
        }
    }
    pub fn fit(&mut self, scene: &Scene, aspect: f32) {
        self.rotation = if scene.plan_view {
            glm::quat_identity()
        } else {
            initial_rotation() * self.base
        };
        self.frame(scene, aspect);
    }
    pub fn frame(&mut self, scene: &Scene, aspect: f32) {
        self.pan = [0.; 3];
        self.zoom = 1.;
        if !self.cad_lighting && !scene.plan_view {
            return;
        }
        let bounds = scene.exploded_bounds(self.explode, self.legacy_explode);
        if self.explode > 0. {
            self.pan = [0, 1, 2].map(|axis| bounds[0][axis] * 0.5 + bounds[1][axis] * 0.5 - scene.center[axis]);
        }
        self.frame_zoom(scene, bounds, aspect, 8.);
    }
    /// Fit into the part of the window right of `left` pixels, beside a panel.
    pub fn frame_beside(&mut self, scene: &Scene, size: [u32; 2], left: u32) {
        let [width, height] = size;
        let free = [width.saturating_sub(left), height];
        // A sliver is not worth fitting to.
        if left == 0 || free[0] < 200 {
            self.frame(scene, aspect(size));
            return;
        }
        self.frame(scene, aspect(free));
        // Zoom is relative to the shape of the whole window.
        self.zoom *= aspect(free).min(1.) / aspect(size).min(1.);
        self.pan_by([left as f32 * 0.5, 0.], scene.diameter, size);
    }
    /// Center a model-space region without changing orientation or projection.
    pub fn fit_bounds(&mut self, scene: &Scene, bounds: [[f32; 3]; 2], aspect: f32) {
        if !aspect.is_finite() || aspect <= 0. || !bounds.iter().flatten().all(|x| x.is_finite()) {
            return;
        }
        self.pan = [0, 1, 2].map(|a| bounds[0][a] * 0.5 + bounds[1][a] * 0.5 - scene.center[a]);
        // Small selections may need the full interactive zoom range.
        self.frame_zoom(scene, bounds, aspect, 30.);
    }
    fn frame_zoom(&mut self, scene: &Scene, bounds: [[f32; 3]; 2], aspect: f32, mut high: f32) {
        let mut low = 0.;
        for _ in 0..24 {
            let zoom = (low + high) * 0.5;
            self.zoom = zoom;
            let mut fits = true;
            for corner in 0..8 {
                let corner = [0, 1, 2].map(|a| bounds[(corner >> a) & 1][a]);
                let (p, w) = self.view_point(corner, scene, aspect);
                fits &= w > 0.05
                    && (p.x * 1.85 / aspect / w).abs() < 0.84
                    && (p.y * 1.85 / w).abs() < 0.84;
            }
            if fits {
                low = zoom;
            } else {
                high = zoom;
            }
        }
        self.zoom = low.max(0.05);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_scene() -> Scene {
        Scene {
            explosion: None,
            parts_review: Default::default(),
            raster_size: None,
            curves: Vec::new(),
            meters_per_unit: None,
            bounds: [[0.; 3], [100.; 3]],
            parts: Vec::new(),
            center: [50.; 3],
            diameter: 173.205,
            triangles: 0,
            points: 0,
            lines: 0,
            plan_view: false,
            issues: 0,
            notice: None,
            retain_saved_preview: false,
            diagnostics: Vec::new(),
            upload_ms: 0.,
            gpu_wait_ms: 0.,
        }
    }

    #[test]
    fn a_fit_beside_a_panel_stays_clear_of_it() {
        let scene = Scene { bounds: [[0.; 3], [100.; 3]], center: [50.; 3], diameter: 173.205, ..sample_scene() };
        for orthographic in [false, true] {
            for (size, left) in [([1100, 760], 298), ([1100, 1000], 540), ([700, 760], 298)] {
                let mut camera = Camera { orthographic, ..Camera::default() };
                camera.frame_beside(&scene, size, left);
                let xs: Vec<f32> = (0..8).map(|c| {
                    let p = [0, 1, 2].map(|a| scene.bounds[(c >> a) & 1][a]);
                    camera.project(p, &scene, size).unwrap()[0]
                }).collect();
                let (lo, hi) = xs.iter().fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
                assert!(lo > left as f32 && hi < size[0] as f32, "{size:?} {left} {lo} {hi}");
            }
        }
    }

    #[test]
    fn display_settings_round_trip_and_reject_invalid_limits() {
        assert_eq!(Camera::default().style, DisplayStyle::Original);
        assert_eq!(Camera::default().section_volume, SectionVolume::Plane);
        let settings = (DisplayStyle::XRay, SectionVolume::Box { min: [-1.; 3], max: [1.; 3] });
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(serde_json::from_str::<(DisplayStyle, SectionVolume)>(&json).unwrap(), settings);
        assert!(settings.1.valid());
        assert!(!SectionVolume::Box { min: [0.; 3], max: [-1.; 3] }.valid());
        for thickness in [0., -1., f32::INFINITY, f32::NAN] {
            assert!(!SectionVolume::Slab { thickness }.valid());
        }
    }

    #[test]
    fn oblique_slab_is_measured_along_the_unit_normal() {
        let n = std::f32::consts::FRAC_1_SQRT_2;
        let camera = Camera {
            clip: [n, n, 0., 1.],
            section_volume: SectionVolume::Slab { thickness: 2. },
            ..Default::default()
        };
        assert_eq!(camera.beyond_cut([0.; 3]), Some(-1.));
        assert!(!camera.clipped([10., -10., 20.]));
        assert!(camera.clipped([1., 1., 0.]));
        assert!(camera.clipped([-1., -1., 0.]));
    }

    #[test]
    fn fit_bounds_centers_and_frames_rotated_selections() {
        let scene = sample_scene();
        let bounds = [[10., 20., 30.], [20., 28., 36.]];
        for orthographic in [false, true] {
            for size in [[640, 480], [320, 640]] {
                let mut c = Camera { orthographic, ..Camera::default() };
                let rotation = c.rotation;
                c.fit_bounds(&scene, bounds, aspect(size));
                assert_eq!(c.rotation, rotation);
                assert!(c.zoom > 8. && c.zoom <= 30.);
                let center = c.project([15., 24., 33.], &scene, size).unwrap();
                assert_eq!(center, size.map(|v| v as f32 * 0.5));
                let mut extent = 0_f32;
                for i in 0..8 {
                    let corner = [0, 1, 2].map(|a| bounds[(i >> a) & 1][a]);
                    let p = c.project(corner, &scene, size).unwrap();
                    for a in 0..2 {
                        extent = extent.max((p[a] / center[a] - 1.).abs());
                    }
                }
                assert!((extent - 0.84).abs() < 0.0001);
            }
        }
    }
    #[test]
    fn pan_follows_screen_axes_after_free_rotation() {
        let mut c = Camera::default();
        c.orbit([270., 500.], 1.);
        c.roll(70., 1.);
        let r = c.rotation;
        c.pan_by([100., 40.], 10., [640, 480]);
        let p = glm::quat_rotate_vec3(&c.rotation, &glm::vec3(c.pan[0], c.pan[1], c.pan[2]));
        assert!(p.x < 0. && p.y > 0.);
        assert!((p.y / p.x + 0.4).abs() < 0.00001);
        assert!(p.z.abs() < 0.00001);
        assert_eq!(c.rotation, r);
    }
    #[test]
    fn free_orbit_passes_both_poles_and_stays_normalized() {
        let mut c = Camera {
            rotation: glm::quat_identity(),
            ..Camera::default()
        };
        c.orbit([0., std::f32::consts::PI / 0.008], 1.);
        let up = glm::quat_rotate_vec3(&c.rotation, &glm::vec3(0., 1., 0.));
        assert!(up.y < -0.999);
        for _ in 0..10000 {
            c.orbit([1., 2.], 1.);
        }
        assert!((c.rotation.norm() - 1.).abs() < 0.00001);
    }
    #[test]
    fn rotating_a_panned_model_keeps_its_screen_center() {
        let mut c = Camera::default();
        c.pan_by([100., 60.], 10., [640, 480]);
        let before = glm::quat_rotate_vec3(&c.rotation, &glm::vec3(c.pan[0], c.pan[1], c.pan[2]));
        c.orbit([200., 300.], 1.);
        let after = glm::quat_rotate_vec3(&c.rotation, &glm::vec3(c.pan[0], c.pan[1], c.pan[2]));
        assert!((before - after).norm() < 0.00001);
    }
    #[test]
    fn zoom_anchor_stays_on_the_same_view_plane_point() {
        let size = [640, 480];
        let anchor = [120., 330.];
        let mut c = Camera::default();
        c.orbit([270., 500.], 1.);
        let anchor_world = |c: &Camera| {
            glm::vec3(c.pan[0], c.pan[1], c.pan[2])
                + c.to_world(glm::vec3(
                    (anchor[0] - 320.) * c.per_pixel(10., size),
                    (240. - anchor[1]) * c.per_pixel(10., size),
                    0.,
                ))
        };
        let before = anchor_world(&c);
        c.zoom_at(0.7, Some(anchor), 10., size);
        assert!((before - anchor_world(&c)).norm() < 0.00001);
        c.zoom_at(-0.7, Some(anchor), 10., size);
        assert!((c.zoom - 1.).abs() < 0.00001);
        assert!(glm::vec3(c.pan[0], c.pan[1], c.pan[2]).norm() < 0.00001);
    }
    #[test]
    fn zoomed_pan_moves_less_world_distance() {
        let mut a = Camera::default();
        let mut b = Camera {
            zoom: 2.,
            ..Camera::default()
        };
        a.pan_by([30., 50.], 10., [300, 500]);
        b.pan_by([30., 50.], 10., [300, 500]);
        for i in 0..3 {
            assert!((a.pan[i] - 2. * b.pan[i]).abs() < 0.00001);
        }
    }
}
