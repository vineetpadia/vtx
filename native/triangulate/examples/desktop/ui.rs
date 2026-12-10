use super::{
    camera::Camera,
    edges,
    features::{Feature, Index},
    model::Scene,
    ui_gpu::Painter,
};
use egui::{Color32, RichText, Vec2};
use nalgebra_glm as glm;
use winit::{event::WindowEvent, window::Window};

const INK: Color32 = Color32::from_rgb(28, 39, 53);
const ACCENT: Color32 = Color32::from_rgb(0, 124, 168);
/// How near, in logical pixels, a click must be to an edge to select it.
const EDGE_PICK_RADIUS: f64 = 10.;
/// Work shorter than this is never announced; it would only flash.
const BUSY_NOTICE: std::time::Duration = std::time::Duration::from_millis(250);
pub fn schedule_repaint(event: &WindowEvent, repaint: bool) -> bool {
    repaint && !matches!(event, WindowEvent::RedrawRequested)
}
/// Tool panels dock below the toolbar, this far from the window edge.
pub(super) const DOCK_TOP: f32 = 66.;
pub(super) const DOCK_MARGIN: f32 = 18.;
const DOCK_GAP: f32 = 12.;
/// Every docked panel has this content width, so each column has one edge.
pub(super) const DOCK_WIDTH: f32 = 252.;
/// Advance a side's dock cursor past a panel drawn at it this frame.
pub(super) fn dock_below(cursor: &mut f32, panel: Option<egui::Rect>) {
    if let Some(rect) = panel {
        *cursor = rect.bottom() + DOCK_GAP;
    }
}
/// The header every tool panel shares: title at left, close at right.
/// Returns true when the close control was clicked.
pub(super) fn panel_header(ui: &mut egui::Ui, title: &str, close_hint: &str) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).strong().size(15.));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = close_button(ui).on_hover_text(close_hint).clicked();
        });
    });
    ui.add_space(5.);
    close
}
/// A panel's close control: a plain glyph with a hover tint, not a box.
pub(super) fn close_button(ui: &mut egui::Ui) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new("×").size(17.).color(Color32::from_gray(110)))
            .frame(false)
            .min_size(Vec2::splat(22.)),
    )
}
fn section_shift(ui: &egui::Ui) -> bool {
    ui.input(|i| i.modifiers.shift || i.events.iter().any(|event| {
        matches!(event, egui::Event::PointerButton { modifiers, .. } if modifiers.shift)
    }))
}

fn section_slider(ui: &mut egui::Ui, position: &mut f32) -> egui::Response {
    let before = *position;
    let shift = section_shift(ui);
    // A regular slider maps absolute pointer position to its range. Fine motion
    // must instead be relative, otherwise pressing Shift still jumps to the cursor.
    let (pressed, pointer_active, delta) = ui.input(|i| (
        i.pointer.primary_pressed(),
        i.pointer.primary_down() || i.pointer.primary_released(),
        i.pointer.delta().x,
    ));
    let travel = (ui.spacing().slider_width - ui.spacing().interact_size.y).max(1.);
    let mut response = ui.add(egui::Slider::from_get_set(0.0..=1.0, |new| {
        if let Some(new) = new {
            *position = if pointer_active && (shift || !pressed) {
                if pressed { before } else {
                    (before + delta / travel * if shift { 0.1 } else { 1. }).clamp(0., 1.)
                }
            } else { new as f32 };
        }
        f64::from(*position)
    }).clamping(egui::SliderClamping::Edits)
        .step_by(0.000001).smart_aim(false).show_value(false));
    if *position != before { response.mark_changed(); }
    response
}

fn section_offset(ui: &mut egui::Ui, offset: &mut f64, suffix: &str) -> egui::Response {
    // DragValue already divides speed by ten for Shift-only. Also support Shift
    // with other modifiers, without applying that built-in reduction twice.
    let extra_shift = section_shift(ui) && !ui.input(|i| i.modifiers.shift_only());
    ui.add(egui::DragValue::new(offset).speed(if extra_shift { 0.001 } else { 0.01 })
        .min_decimals(3).max_decimals(6).suffix(format!(" {suffix}")))
}

fn section_nudge(ui: &mut egui::Ui, label: &str) -> (egui::Response, f64) {
    let shift = section_shift(ui);
    let response = ui.button(label).on_hover_text("Move 0.01 unit. Hold Shift for 0.001.");
    let id = response.id.with("fine-nudge");
    let fine = ui.ctx().data_mut(|data| {
        if response.is_pointer_button_down_on() {
            let latched = data.get_temp::<bool>(id).unwrap_or(false) || shift;
            data.insert_temp(id, latched);
        }
        let fine = shift || data.get_temp::<bool>(id).unwrap_or(false);
        if !response.is_pointer_button_down_on() { data.remove::<bool>(id); }
        fine
    });
    let delta = if response.clicked() { if fine { 0.001 } else { 0.01 } } else { 0. };
    (response, delta)
}

fn tool_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::WHITE)
        .stroke(egui::Stroke::new(1., Color32::from_gray(224)))
        .inner_margin(14)
}
/// What the viewer is doing with files. Lives on `Ui`, which survives model
/// loads, unlike `Tools`.
#[derive(Clone, Default, PartialEq)]
pub enum Activity {
    #[default]
    Idle,
    Opening { name: String, since: std::time::Instant },
    Failed { name: String, message: String },
}
impl Activity {
    pub fn opening(name: String) -> Self {
        Self::Opening { name, since: std::time::Instant::now() }
    }
    /// The opening state is shown only once loading is perceptible; a fast
    /// open goes straight from the previous view to the new model.
    fn opening_shown(&self, ctx: &egui::Context) -> Option<&str> {
        let Self::Opening { name, since } = self else {
            return None;
        };
        let elapsed = since.elapsed();
        if elapsed >= BUSY_NOTICE {
            Some(name)
        } else {
            ctx.request_repaint_after(BUSY_NOTICE - elapsed);
            None
        }
    }
}
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Distance,
    Angle,
    Diameter,
    Edge,
}
#[derive(Clone)]
pub struct PickContext {
    pub camera: Camera,
    pub size: [u32; 2],
    pub at: [u32; 2],
    pub serial: u64,
    pub additive: bool,
}
pub struct Tools {
    pub markup: super::markup::Markup,
    pub parts_open: bool,
    parts_panel: super::parts::Panel,
    pub dragging_explode: bool,
    pub measure: bool,
    pub section: bool,
    pub points: Vec<[f32; 3]>,
    pub mode: Mode,
    pub pending: bool,
    pub message: String,
    pub open: bool,
    pub file_action: Option<super::file_review::Action>,
    pub watch_file: bool,
    pub index: Option<Index>,
    pub indexing: bool,
    pub index_failed: bool,
    pub selected: Option<Feature>,
    pub selected_edges: Vec<Feature>,
    pub pair: Option<edges::Gap>,
    pub hovered: Option<Feature>,
    pub edge_discovery: bool,
    pub snap: bool,
    pub serial: u64,
    busy_since: Option<std::time::Instant>,
    deferred: Option<(Option<[f32; 3]>, PickContext)>,
    /// Screen-space edges for clicks resolved here, as the window keeps its own for hover.
    screen_edges: Option<edges::ScreenEdges>,
    pixels_per_point: f32,
    pub(super) axis: usize,
    pub section_pick: bool,
    section_normal: Option<[f32; 3]>,
    position: f32,
    flip: bool,
    source_units: Option<f64>,
    inches: bool,
    help: bool,
    info: bool,
    pub updates_open: bool,
}
impl Default for Tools {
    fn default() -> Self {
        Self {
            markup: super::markup::Markup::default(),
            parts_open: false,
            parts_panel: super::parts::Panel::default(),
            dragging_explode: false,
            measure: false,
            section: false,
            points: Vec::new(),
            mode: Mode::Edge,
            pending: false,
            message: String::new(),
            open: false,
            file_action: None,
            watch_file: false,
            index: None,
            indexing: false,
            index_failed: false,
            selected: None,
            selected_edges: Vec::new(),
            pair: None,
            hovered: None,
            edge_discovery: false,
            snap: true,
            serial: 0,
            busy_since: None,
            deferred: None,
            screen_edges: None,
            pixels_per_point: 1.,
            axis: 0,
            section_pick: false,
            section_normal: None,
            position: 0.5,
            flip: false,
            source_units: None,
            inches: false,
            help: false,
            info: false,
            updates_open: false,
        }
    }
}
pub fn distance(a: [f32; 3], b: [f32; 3]) -> f64 {
    (0..3)
        .map(|i| (f64::from(a[i]) - f64::from(b[i])).powi(2))
        .sum::<f64>()
        .sqrt()
}
pub fn angle(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<f64> {
    let ab = [0, 1, 2].map(|i| f64::from(a[i]) - f64::from(b[i]));
    let cb = [0, 1, 2].map(|i| f64::from(c[i]) - f64::from(b[i]));
    let length = distance(a, b) * distance(c, b);
    (length > 1e-15).then(|| {
        ((0..3).map(|i| ab[i] * cb[i]).sum::<f64>() / length)
            .clamp(-1., 1.)
            .acos()
            .to_degrees()
    })
}
impl Tools {
    pub fn section_settings(&self) -> (bool, usize, f32, bool, Option<[f32; 3]>) {
        (self.section, self.axis, self.position, self.flip, self.section_normal)
    }

    pub fn restore_section(&mut self, section: (bool, usize, f32, bool, Option<[f32; 3]>)) {
        (self.section, self.axis, self.position, self.flip, self.section_normal) = section;
        self.section_pick = false;
    }

    fn section_direction(&self) -> [f32; 3] {
        self.section_normal.unwrap_or_else(|| {
            let mut normal = [0.; 3];
            normal[self.axis] = 1.;
            normal
        })
    }

    pub fn section_picked(&mut self, point: Option<[f32; 3]>, context: &PickContext, scene: &Scene, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.pending = false;
        if !self.section_pick || self.serial != context.serial {
            return;
        }
        let hit = match point {
            Some(p) => match super::section::nearest_face_plane(scene, device, queue, p) {
                Ok(hit) => hit,
                Err(error) => { self.message = format!("Could not read face: {error}"); return; }
            },
            None => None,
        };
        let Some(hit) = hit else {
            self.message = "No face here. Click a visible model face.".into();
            return;
        };
        let plane = hit.plane.clip();
        let normal = [plane[0], plane[1], plane[2]];
        let [min, max] = super::section::projection_bounds(scene, &context.camera, normal);
        self.section_normal = Some(normal);
        self.position = if max > min { ((plane[3] - min) / (max - min)).clamp(0., 1.) } else { 0.5 };
        self.flip = false;
        self.section_pick = false;
        self.message.clear();
    }

    pub fn needs_features(&self) -> bool {
        self.edge_discovery
            || (self.measure && (self.snap || matches!(self.mode, Mode::Diameter | Mode::Edge)))
    }
    pub fn clear(&mut self) {
        self.points.clear();
        self.selected = None;
        self.selected_edges.clear();
        self.pair = None;
        self.hovered = None;
        self.deferred = None;
        self.pending = false;
        self.serial = self.serial.wrapping_add(1);
        self.message.clear();
    }
    pub fn cancel_pending(&mut self) {
        self.pending = false;
        self.deferred = None;
        self.serial = self.serial.wrapping_add(1);
    }
    pub fn set_index(&mut self, index: Index, scene: &Scene) {
        self.indexing = false;
        self.index = Some(index);
        self.screen_edges = None;
        if let Some((point, context)) = self.deferred.take() {
            self.picked_at(point, &context, scene);
        }
    }
    pub fn picked_at(&mut self, point: Option<[f32; 3]>, context: &PickContext, scene: &Scene) {
        if scene.raster_size.is_some()
            || (!self.measure && !(self.edge_discovery && self.mode == Mode::Edge))
            || self.serial != context.serial
        {
            self.pending = false;
            return;
        }
        if self.needs_features() && self.indexing {
            self.deferred = Some((point, context.clone()));
            return;
        }
        self.pending = false;
        if matches!(self.mode, Mode::Diameter | Mode::Edge) {
            let selected = self.feature_at(point, context, scene);
            if self.mode == Mode::Edge {
                self.select_edge(selected, context.additive);
            } else {
                self.selected = selected;
            }
            self.message = if self.selected.is_none() {
                if self.mode == Mode::Diameter {
                    "No circular feature here. Click a circular rim or cylindrical wall."
                } else {
                    "No edge here. Click near a straight edge or arc."
                }
                .into()
            } else {
                String::new()
            };
        } else {
            let snap = self
                .snap
                .then(|| {
                    self.index.as_ref().and_then(|index| {
                        index.snap(&context.camera, scene, context.size, context.at, point)
                    })
                })
                .flatten();
            self.picked(snap.map(|s| s.0).or(point));
            if let Some((_, name)) = snap {
                self.message = format!("{name} snap");
            }
        }
    }
    /// The edge (or, in Diameter mode, circle or cylinder wall) under a
    /// click. Edges are found the same way as for hover and direct clicks.
    fn feature_at(&mut self, hit: Option<[f32; 3]>, context: &PickContext, scene: &Scene) -> Option<Feature> {
        let index = self.index.as_ref()?;
        let (camera, size) = (&context.camera, context.size);
        if self.screen_edges.as_ref().is_none_or(|cache| !cache.matches(camera, size)) {
            self.screen_edges = Some(edges::ScreenEdges::new(index, camera, scene, size));
        }
        let circular = self.mode == Mode::Diameter;
        let radius = EDGE_PICK_RADIUS * f64::from(self.pixels_per_point);
        self.screen_edges
            .as_ref()?
            .nearest(index, context.at, radius, circular, scene, camera)
            .filter(|c| edges::visible(c, hit, camera, scene))
            .map(|c| index.features[c.id].clone())
            .or_else(|| circular.then(|| index.wall_at(camera, hit)).flatten())
    }
    pub fn select_edge(&mut self, feature: Option<Feature>, additive: bool) {
        if let Some(feature) = feature {
            if additive {
                if let Some(i) = self.selected_edges.iter().position(|f| *f == feature) {
                    self.selected_edges.remove(i);
                } else {
                    if self.selected_edges.len() == 2 {
                        self.selected_edges.remove(0);
                    }
                    self.selected_edges.push(feature);
                }
            } else {
                self.selected_edges = vec![feature];
            }
            if !self.selected_edges.is_empty() {
                self.measure = true;
            }
        } else if !additive {
            self.selected_edges.clear();
        }
        self.selected = self.selected_edges.last().cloned();
        self.pair = if self.selected_edges.len() == 2 {
            Some(edges::gap(&self.selected_edges[0], &self.selected_edges[1]))
        } else {
            None
        };
    }
    pub fn picked(&mut self, point: Option<[f32; 3]>) {
        self.pending = false;
        if !self.measure {
            return;
        }
        if let Some(p) = point {
            let required = if self.mode == Mode::Distance { 2 } else { 3 };
            if self.points.len() >= required {
                self.points.clear();
            }
            self.points.push(p);
            self.message.clear();
        } else {
            self.message = "No surface here. Click on the model.".into();
        }
    }
    fn scale(&self, scene: &Scene) -> (f64, &'static str) {
        match scene.meters_per_unit.or(self.source_units) {
            Some(m) => (
                m * if self.inches { 1. / 0.0254 } else { 1000. },
                if self.inches { "in" } else { "mm" },
            ),
            None => (1., "units"),
        }
    }
    pub fn result(&self, scene: &Scene) -> Option<String> {
        if scene.raster_size.is_some() { return None; }
        let (scale, suffix) = self.scale(scene);
        if self.mode == Mode::Diameter {
            return self
                .selected
                .as_ref()?
                .circle()
                .map(|c| format!("Ø {:.3} {suffix}", c.radius * 2. * scale));
        }
        if self.mode == Mode::Edge {
            if let Some(pair) = &self.pair {
                return Some(format!("{:.3} {suffix}", pair.distance * scale));
            }
            return self
                .selected
                .as_ref()
                .map(|f| format!("{:.3} {suffix}", f.length() * scale));
        }
        if self.mode == Mode::Angle && self.points.len() == 3 {
            return angle(self.points[0], self.points[1], self.points[2])
                .map(|v| format!("{v:.2}°"));
        }
        if self.mode == Mode::Distance && self.points.len() == 2 {
            let (scale, suffix) = self.scale(scene);
            return Some(format!(
                "{:.3} {suffix}",
                distance(self.points[0], self.points[1]) * scale
            ));
        }
        None
    }
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        scene: Option<&Scene>,
        camera: &mut Camera,
        size: [u32; 2],
        name: &str,
        activity: &Activity,
    ) -> bool {
        let mut changed = false;
        self.pixels_per_point = ctx.pixels_per_point();
        let old_explode = camera.explode;
        let old_explode_layout = camera.legacy_explode;
        self.dragging_explode = false;
        let available = scene.is_some();
        let opening = activity.opening_shown(ctx);
        if !available {
            let (title, detail) = match activity {
                Activity::Idle => (
                    "Open a model".to_owned(),
                    "Drop a model or drawing here, or use Open above.".to_owned(),
                ),
                Activity::Opening { .. } => match opening {
                    Some(file) => (format!("Opening {file}…"), String::new()),
                    // Too early to announce: keep the canvas quiet.
                    None => (" ".to_owned(), String::new()),
                },
                Activity::Failed { name, message } => {
                    (format!("Couldn’t open {name}"), message.clone())
                }
            };
            egui::Area::new(egui::Id::new("empty-state"))
                .anchor(egui::Align2::CENTER_CENTER, [0., 0.])
                .interactable(false)
                .show(ctx, |ui| {
                    ui.set_max_width(520.);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(title).size(23.).color(INK));
                        // Reserve the detail line in every state so the title
                        // does not shift when loading begins or ends.
                        ui.add_space(7.);
                        ui.label(
                            RichText::new(if detail.is_empty() { " " } else { &detail })
                                .size(13.)
                                .color(Color32::from_gray(120)),
                        );
                    });
                });
        }
        // The panel's own separator draws the single hairline under the bar.
        egui::TopBottomPanel::top("toolbar")
            .exact_height(48.)
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(egui::Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // One visual language for every toolbar command: quiet
                    // text at rest, a tint on hover, accent when active.
                    let widgets = &mut ui.style_mut().visuals.widgets;
                    widgets.inactive.bg_stroke = egui::Stroke::NONE;
                    widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                    widgets.inactive.bg_fill = Color32::TRANSPARENT;
                    // Fix the row height first, so the wordmark is centered
                    // on the buttons that follow rather than on itself.
                    ui.set_min_height(ui.spacing().interact_size.y.max(26.));
                    ui.label(RichText::new("VTX").strong().color(INK).size(14.));
                    ui.add_space(10.);
                    if ui
                        .button("Open")
                        .on_hover_text("Open model · Ctrl+O")
                        .clicked()
                    {
                        self.open = true;
                    }
                    if let Some(scene) = scene {
                        if scene.explosion.is_some()
                            && ui.selectable_label(self.parts_open, "Parts")
                                .on_hover_text("Show or isolate assembly components")
                                .clicked()
                        {
                            self.parts_open = !self.parts_open;
                            if !self.parts_open {
                                changed |= scene.parts_review.select(scene, None);
                            }
                        }
                        if let Some(explosion) = &scene.explosion {
                            let button = ui.button("Explode");
                            egui::Popup::menu(&button)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                ui.label(format!("{} components", explosion.count));
                                let mut percent = camera.explode * 100.;
                                let slider = ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).suffix("%"));
                                self.dragging_explode = slider.dragged();
                                let mut amount = percent / 100.;
                                ui.horizontal(|ui| {
                                    if ui.button("Assemble").clicked() { amount = 0.; }
                                    if ui.button("Fit").clicked() {
                                        camera.frame(scene, size[0] as f32 / size[1].max(1) as f32);
                                        changed = true;
                                    }
                                });
                                if camera.explode != amount {
                                    let previous = explosion.framing_scale(scene.diameter, camera.explode);
                                    let next = explosion.framing_scale(scene.diameter, amount);
                                    camera.zoom = (camera.zoom * previous / next).clamp(0.05, 30.);
                                    camera.explode = amount;
                                    camera.legacy_explode = false;
                                }
                            });
                        }
                    }
                    ui.add_enabled_ui(available && scene.is_some_and(|s| s.raster_size.is_none()), |ui| {
                        if ui
                            .selectable_label(self.measure, "Measure")
                            .on_hover_text("Select edges or measure points · M")
                            .clicked()
                        {
                            self.measure = !self.measure;
                            self.message.clear();
                        }
                        if ui
                            .selectable_label(self.section, "Section")
                            .on_hover_text("Inspect inside with a visual cut · S")
                            .clicked()
                        {
                            self.section = !self.section;
                            changed = true;
                        }
                        ui.menu_button("Views", |ui| {
                            let views = [
                                ("Isometric", -0.6f32, 0.4f32),
                                ("Front", 0., 0.),
                                ("Back", std::f32::consts::PI, 0.),
                                ("Left", -std::f32::consts::FRAC_PI_2, 0.),
                                ("Right", std::f32::consts::FRAC_PI_2, 0.),
                                ("Top", 0., std::f32::consts::FRAC_PI_2),
                                ("Bottom", 0., -std::f32::consts::FRAC_PI_2),
                            ];
                            for (label, yaw, pitch) in views {
                                if ui.button(label).clicked() {
                                    camera.rotation =
                                        glm::quat_angle_axis(pitch, &glm::vec3(1., 0., 0.))
                                            * glm::quat_angle_axis(yaw, &glm::vec3(0., 1., 0.));
                                    if let Some(scene) = scene {
                                        camera.frame(scene, size[0] as f32 / size[1].max(1) as f32);
                                    }
                                    changed = true;
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui
                                .checkbox(&mut camera.orthographic, "Orthographic")
                                .changed()
                            {
                                if let Some(scene) = scene {
                                    camera.frame(scene, size[0] as f32 / size[1].max(1) as f32);
                                }
                                changed = true;
                            }
                            changed |= ui.checkbox(&mut camera.edges, "Edges").changed();
                            if ui.button("Fit view     F").clicked() {
                                if let Some(scene) = scene {
                                    camera.frame(scene, size[0] as f32 / size[1].max(1) as f32);
                                }
                                changed = true;
                                ui.close();
                            }
                        });
                    });
                    if ui.add_enabled(available, egui::Button::new("Annotate").selected(self.markup.open)).clicked() {
                        self.markup.open = !self.markup.open;
                        self.markup.placing = false;
                        self.cancel_pending();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("···", |ui| {
                            ui.label(format!("VTX {}", super::updates::VERSION));
                            if scene.is_some() {
                                use super::file_review::Action;
                                ui.separator();
                                if ui.button("Reload file").on_hover_text("Ctrl+R").clicked() {
                                    self.file_action = Some(Action::Reload);
                                    ui.close();
                                }
                                let mut watch = self.watch_file;
                                if ui.checkbox(&mut watch, "Auto-reload on file changes")
                                    .on_hover_text("Ctrl+Shift+R")
                                    .changed()
                                {
                                    self.file_action = Some(Action::ToggleWatch);
                                }
                                if ui.button("Previous file").on_hover_text("Alt+Left").clicked() {
                                    self.file_action = Some(Action::Previous);
                                    ui.close();
                                }
                                if ui.button("Next file").on_hover_text("Alt+Right").clicked() {
                                    self.file_action = Some(Action::Next);
                                    ui.close();
                                }
                                ui.separator();
                            }
                            if ui.button("Check for updates").clicked() {
                                self.updates_open = true;
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("Model info").clicked() {
                                self.info = true;
                                ui.close();
                            }
                            if ui.button("Controls").clicked() {
                                self.help = true;
                                ui.close();
                            }
                            if ui.button("Reset view").clicked() {
                                if let Some(scene) = scene {
                                    camera.fit(scene, size[0] as f32 / size[1].max(1) as f32);
                                }
                                changed = true;
                                ui.close();
                            }
                        });
                        // The canvas already says what is happening when no
                        // model is open; the toolbar only names the file.
                        let quiet = Color32::from_gray(120);
                        let (label, color, detail) = match activity {
                            Activity::Opening { .. } if available && opening.is_some() => {
                                (format!("Opening {}…", opening.unwrap_or_default()), quiet, None)
                            }
                            Activity::Failed { name: file, message } if available => (
                                format!("Couldn’t open {file}"),
                                Color32::from_rgb(160, 95, 10),
                                Some(message.as_str()),
                            ),
                            _ if available => (name.to_owned(), quiet, None),
                            _ => (String::new(), quiet, None),
                        };
                        let response = ui.add(
                            egui::Label::new(RichText::new(label).color(color).size(12.))
                                .truncate(),
                        );
                        if let Some(detail) = detail {
                            response.on_hover_text(detail);
                        }
                    });
                });
            });
        // Panels stack down each side. Each starts where the one above it
        // ended this frame, so open panels never overlap or jump.
        let mut left = DOCK_TOP;
        let mut right = DOCK_TOP;
        if self.measure {
            let panel = egui::Window::new("Measure")
                .id(egui::Id::new("measure-panel"))
                .title_bar(false)
                .frame(tool_frame())
                .anchor(egui::Align2::RIGHT_TOP, [-DOCK_MARGIN, right])
                .min_width(DOCK_WIDTH)
                .max_width(DOCK_WIDTH)
                .fade_in(false)
                .fade_out(false)
                .resizable(false)
                .collapsible(false)
                .show(ctx, |ui| {
                    if panel_header(ui, "Measure", "Close measure · Esc") {
                        self.measure = false;
                    }
                    let old = self.mode;
                    egui::ComboBox::from_id_salt("measurement-mode")
                        .width(235.)
                        .selected_text(match self.mode {
                            Mode::Distance => "Point distance",
                            Mode::Angle => "Angle",
                            Mode::Diameter => "Diameter / radius",
                            Mode::Edge => "Edges",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.mode, Mode::Edge, "Edges");
                            ui.selectable_value(&mut self.mode, Mode::Distance, "Point distance");
                            ui.selectable_value(&mut self.mode, Mode::Angle, "Angle");
                            ui.selectable_value(
                                &mut self.mode,
                                Mode::Diameter,
                                "Diameter / radius",
                            );
                        });
                    if old != self.mode {
                        self.clear();
                    }
                    ui.add_space(8.);
                    let hint = match self.mode {
                        Mode::Distance => "Click two points on the model.",
                        Mode::Angle => "Click three points. The middle point is the vertex.",
                        Mode::Diameter => "Click a circular rim or cylindrical wall.",
                        Mode::Edge => "Click an edge. Ctrl-click another to compare.",
                    };
                    ui.label(RichText::new(hint).color(Color32::from_gray(105)).size(12.));
                    if matches!(self.mode, Mode::Distance | Mode::Angle) {
                        ui.checkbox(&mut self.snap, "Snap to endpoints and centers");
                    }
                    if let Some(scene) = scene {
                        if scene.meters_per_unit.is_none() {
                            ui.add_space(8.);
                            ui.horizontal(|ui| {
                                ui.label("Source units");
                                egui::ComboBox::from_id_salt("source-units")
                                    .selected_text(match self.source_units {
                                        Some(v) if v == 0.001 => "mm",
                                        Some(v) if v == 0.0254 => "inches",
                                        Some(_) => "meters",
                                        None => "Unspecified",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.source_units,
                                            None,
                                            "Unspecified",
                                        );
                                        ui.selectable_value(
                                            &mut self.source_units,
                                            Some(0.001),
                                            "Millimeters",
                                        );
                                        ui.selectable_value(
                                            &mut self.source_units,
                                            Some(0.0254),
                                            "Inches",
                                        );
                                        ui.selectable_value(
                                            &mut self.source_units,
                                            Some(1.),
                                            "Meters",
                                        );
                                    });
                            });
                        }
                        if scene.meters_per_unit.or(self.source_units).is_some() {
                            ui.horizontal(|ui| {
                                ui.label("Display");
                                ui.selectable_value(&mut self.inches, false, "mm");
                                ui.selectable_value(&mut self.inches, true, "in");
                            });
                        }
                        ui.add_space(10.);
                        if let Some(result) = self.result(scene) {
                            if self.mode == Mode::Edge {ui.label(if self.pair.as_ref().is_some_and(|p|p.curved){"Approx. minimum gap"}else if self.pair.is_some(){"Minimum gap"}else{"Edge length"});}
                            ui.label(RichText::new(&result).size(28.).strong().color(INK));
                            if self.mode == Mode::Edge && self.pair.is_some() {
                                let (scale,suffix)=self.scale(scene);
                                let mut remove=None;
                                for (i,f) in self.selected_edges.iter().enumerate(){ui.horizontal(|ui|{ui.label(RichText::new(format!("Edge {} · {:.3} {suffix}",i+1,f.length()*scale)).color(if i==0{ACCENT}else{Color32::from_rgb(0,139,98)}));if close_button(ui).on_hover_text("Remove edge").clicked(){remove=Some(i);}});}
                                if let Some(i)=remove{let f=self.selected_edges[i].clone();self.select_edge(Some(f),true);}
                                if let Some(pair)=&self.pair {
                                    if let Some(angle)=pair.angle {ui.label(format!("Acute angle  {angle:.2}°"));}
                                    if let (Some(a),Some(b))=(self.selected_edges[0].circle(),self.selected_edges[1].circle()){ui.label(format!("Center distance  {:.3} {suffix}",(0..3).map(|i|(a.center[i]-b.center[i]).powi(2)).sum::<f64>().sqrt()*scale));}
                                    ui.label(format!("Total edge length  {:.3} {suffix}",self.selected_edges.iter().map(Feature::length).sum::<f64>()*scale));
                                }
                            } else if matches!(self.mode, Mode::Diameter | Mode::Edge) {
                                if let Some(feature) = &self.selected {
                                    let (scale, suffix) = self.scale(scene);
                                    if let Some(c) = feature.circle() {
                                        if self.mode==Mode::Edge{ui.label(format!("Diameter  {:.3} {suffix}",c.radius*2.*scale));}
                                        ui.label(format!(
                                            "Radius  {:.3} {suffix}",
                                            c.radius * scale
                                        ));
                                        ui.label(if matches!(feature, Feature::Cylinder { .. }) {
                                            "Cylindrical wall"
                                        } else if c.sweep.abs() > std::f64::consts::TAU - 0.02 {
                                            "Circular edge"
                                        } else {
                                            "Circular arc"
                                        });
                                    } else {
                                        ui.label(if matches!(feature,Feature::Line{..}){"Straight edge"}else{"Curved edge"});
                                    }
                                }
                            }
                            if self.mode == Mode::Distance {
                                let (scale, suffix) = self.scale(scene);
                                let a = self.points[0];
                                let b = self.points[1];
                                ui.label(
                                    RichText::new(format!(
                                        "ΔX  {:.3}     ΔY  {:.3}     ΔZ  {:.3} {suffix}",
                                        (f64::from(b[0]) - f64::from(a[0])) * scale,
                                        (f64::from(b[1]) - f64::from(a[1])) * scale,
                                        (f64::from(b[2]) - f64::from(a[2])) * scale
                                    ))
                                    .size(11.)
                                    .color(Color32::from_gray(100)),
                                );
                            }
                            ui.add_space(6.);
                            ui.horizontal(|ui| {
                                if ui.button("Copy").clicked() {
                                    let mut text = result.clone();
                                    if let Some(pair)=&self.pair {
                                        let (scale,suffix)=self.scale(scene);
                                        text=format!("Minimum gap: {result}; edge 1: {:.3} {suffix}; edge 2: {:.3} {suffix}",self.selected_edges[0].length()*scale,self.selected_edges[1].length()*scale);
                                        if let Some(angle)=pair.angle{text.push_str(&format!("; acute angle: {angle:.2}°"));}
                                        text.push_str("; approximate edge measurement");
                                    }
                                    if let Some(c) =
                                        self.selected.as_ref().and_then(Feature::circle)
                                    {
                                        let (scale, suffix) = self.scale(scene);
                                        text.push_str(&format!(
                                            "; R {:.3} {suffix}; {}",
                                            c.radius * scale,
                                            if c.exact {
                                                "source DXF circle"
                                            } else {
                                                "approximate mesh fit"
                                            }
                                        ));
                                    }
                                    ctx.copy_text(text);
                                }
                                if ui.button("Clear").clicked() {
                                    self.clear();
                                }
                            });
                        } else if matches!(self.mode, Mode::Distance | Mode::Angle) {
                            ui.label(
                                RichText::new(format!(
                                    "{} / {} points",
                                    self.points.len(),
                                    if self.mode == Mode::Distance { 2 } else { 3 }
                                ))
                                .size(23.)
                                .color(Color32::from_gray(160)),
                            );
                            if !self.points.is_empty() && ui.button("Clear").clicked() {
                                self.clear();
                            }
                        } else {
                            ui.label(
                                RichText::new("Select an edge")
                                    .size(23.)
                                    .color(Color32::from_gray(160)),
                            );
                        }
                        ui.add_space(9.);
                        ui.separator();
                        let exact = self
                            .selected
                            .as_ref()
                            .and_then(Feature::circle)
                            .is_some_and(|c| c.exact) && self.pair.is_none();
                        ui.label(
                            RichText::new(if exact {
                                "Source geometry · DXF circle / arc"
                            } else if matches!(self.mode, Mode::Diameter | Mode::Edge) {
                                "Recognized feature · mesh approximation"
                            } else {
                                "Surface measurement · mesh approximation"
                            })
                            .size(11.)
                            .color(Color32::from_gray(125)),
                        );
                        if self
                            .selected
                            .as_ref()
                            .and_then(Feature::circle)
                            .is_some_and(|c| !c.exact)
                        {
                            ui.label(
                                RichText::new("Mesh fit; not an exact CAD dimension.")
                                    .size(11.)
                                    .color(Color32::from_gray(125)),
                            );
                        }
                        if scene.meters_per_unit.is_none() && self.source_units.is_none() {
                            ui.label(
                                RichText::new("Choose source units to read mm or inches.")
                                    .size(11.)
                                    .color(Color32::from_rgb(145, 100, 25)),
                            );
                        }
                        // A surface read usually completes within a frame or
                        // two. Announce work only once it is perceptible, and
                        // keep the row reserved so the panel never jumps.
                        let busy = self.indexing || self.pending;
                        let now = std::time::Instant::now();
                        let since = *self.busy_since.get_or_insert(now);
                        if !busy {
                            self.busy_since = None;
                        }
                        let shown = busy && now.duration_since(since) >= BUSY_NOTICE;
                        if busy && !shown {
                            ctx.request_repaint_after(BUSY_NOTICE - now.duration_since(since));
                        }
                        let status = if shown && self.indexing {
                            "Finding edges…"
                        } else if shown {
                            "Reading surface…"
                        } else if busy {
                            ""
                        } else {
                            self.message.as_str()
                        };
                        ui.label(if status.is_empty() { " " } else { status });
                    }
                });
            dock_below(&mut right, panel.map(|panel| panel.response.rect));
        }
        if self.section {
            let panel = egui::Window::new("Section")
                .id(egui::Id::new("section-panel"))
                .title_bar(false)
                .frame(tool_frame())
                .anchor(egui::Align2::LEFT_TOP, [DOCK_MARGIN, left])
                .min_width(380.)
                .max_width(380.)
                .fade_in(false)
                .fade_out(false)
                .resizable(false)
                .collapsible(false)
                .show(ctx, |ui| {
                    if panel_header(ui, "Section", "Close section · S") {
                        self.section = false;
                        self.section_pick = false;
                        changed = true;
                    }
                    ui.horizontal(|ui| {
                        for (i, label) in ["X", "Y", "Z"].iter().enumerate() {
                            if ui.selectable_label(self.section_normal.is_none() && self.axis == i, *label).clicked() {
                                self.axis = i;
                                self.section_normal = None;
                                self.section_pick = false;
                                self.cancel_pending();
                                changed = true;
                            }
                        }
                        changed |= ui.checkbox(&mut self.flip, "Flip").changed();
                    });
                    ui.spacing_mut().slider_width = ui.available_width();
                    ui.spacing_mut().interact_size.y = 30.;
                    changed |= section_slider(ui, &mut self.position).changed();
                    if let Some(scene) = scene {
                        let [min, max] = super::section::projection_bounds(scene, camera, self.section_direction());
                        let span = max - min;
                        let (unit, suffix) = self.scale(scene);
                        let mut offset = f64::from(min + self.position * span) * unit;
                        ui.horizontal(|ui| {
                            ui.label("Position");
                            if section_offset(ui, &mut offset, suffix).changed() && span > 0. {
                                self.position = ((offset / unit - f64::from(min)) / f64::from(span)).clamp(0., 1.) as f32;
                                changed = true;
                            }
                            // Always lay out both buttons, including the frame in which minus clicks.
                            let (_, back) = section_nudge(ui, "−");
                            let (_, forward) = section_nudge(ui, "+");
                            let delta = forward - back;
                            if delta != 0. && span > 0. {
                                self.position = (self.position + (delta / unit) as f32 / span).clamp(0., 1.);
                                changed = true;
                            }
                        });
                    }
                    ui.small("Shift + drag: 10× finer · − / +: 0.01 unit, Shift: 0.001");
                    if ui.selectable_label(self.section_pick, "Pick face to place cut").clicked() {
                        self.cancel_pending();
                        self.section_pick = !self.section_pick;
                        self.measure = false;
                        self.edge_discovery = false;
                        self.hovered = None;
                        self.markup.placing = false;
                        changed = true;
                    }
                    if self.section_pick {
                        if self.pending {
                            ui.horizontal(|ui| { ui.spinner(); ui.label("Reading selected face…"); });
                        } else {
                            ui.label("Click a model face. The cut follows its surface plane.");
                        }
                        if !self.message.is_empty() { ui.label(&self.message); }
                    } else if self.section_normal.is_some() {
                        ui.label("Face selected · slider moves parallel to the face");
                    }
                    if ui.button("Look at cut").clicked() {
                        camera.look_at_plane(self.section_direction(), self.flip);
                        changed = true;
                    }
                });
            dock_below(&mut left, panel.map(|panel| panel.response.rect));
        }
        if let Some(scene) = scene.filter(|scene| scene.explosion.is_some() && self.parts_open) {
            changed |= self.parts_panel.show(ctx, scene, &mut self.parts_open, tool_frame(), &mut left);
        }
        if let Some(scene) = scene {
            let was_placing = self.markup.placing;
            if let Some(view) = self.markup.show(ctx, scene, camera, size, tool_frame(), &mut right) {
                view.restore(camera);
                self.restore_section(view.section());
                self.cancel_pending();
                changed = true;
            }
            if self.markup.placing && !was_placing {
                self.measure = false;
                self.edge_discovery = false;
                self.clear();
            }
        }
        if old_explode != camera.explode || old_explode_layout != camera.legacy_explode {
            self.index = None;
            self.index_failed = false;
            self.clear();
            changed = true;
        }
        let old_clip = camera.clip;
        camera.clip = [0.; 4];
        if self.section && !self.section_pick {
            if let Some(scene) = scene {
                let sign = if self.flip { -1. } else { 1. };
                let normal = self.section_direction();
                let [min, max] = super::section::projection_bounds(scene, camera, normal);
                for i in 0..3 {
                    camera.clip[i] = sign * normal[i];
                }
                camera.clip[3] = sign * (min + self.position * (max - min));
            }
        }
        changed |= old_clip != camera.clip;
        if changed {
            self.hovered = None;
        }
        if let Some(scene) = scene {
            egui::TopBottomPanel::bottom("status")
                .exact_height(26.)
                .frame(
                    egui::Frame::new()
                        .fill(Color32::WHITE)
                        .inner_margin(egui::Margin::symmetric(14, 4)),
                )
                .show(ctx, |ui| {
                    let (scale, suffix) = self.scale(scene);
                    let spans = [0, 1, 2]
                        .map(|i| f64::from(scene.bounds[1][i] - scene.bounds[0][i]) * scale);
                    let dimensions = if let Some([w, h]) = scene.raster_size {
                        format!("Saved image · {w} × {h} px")
                    } else {
                        format!("{:.2} × {:.2} × {:.2} {suffix}", spans[0], spans[1], spans[2])
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(dimensions)
                            .size(11.)
                            .color(Color32::from_gray(115)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(if scene.raster_size.is_some() {
                                    "Middle drag pan  ·  Scroll zoom  ·  F fit"
                                } else {
                                    "Middle drag rotate  ·  Ctrl+middle pan  ·  Scroll zoom"
                                })
                                .size(11.)
                                .color(Color32::from_gray(125)),
                            );
                        });
                    });
                });
            if self.measure || self.hovered.is_some() {
                let painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Background,
                    egui::Id::new("measurement"),
                ));
                let ppp = ctx.pixels_per_point();
                let mut highlights = Vec::new();
                if self.measure {
                    if self.mode == Mode::Edge {
                        for (i, f) in self.selected_edges.iter().enumerate() {
                            highlights.push((
                                f,
                                if i == 0 {
                                    ACCENT
                                } else {
                                    Color32::from_rgb(0, 139, 98)
                                },
                            ));
                        }
                    } else if let Some(feature) = &self.selected {
                        highlights.push((feature, ACCENT));
                    }
                }
                if let Some(hovered) = &self.hovered {
                    if !highlights.iter().any(|(f, _)| **f == *hovered) {
                        highlights.push((hovered, Color32::from_rgb(226, 135, 23)));
                    }
                }
                for (feature, color) in highlights {
                    let paths = feature.paths();
                    for (_, ends) in edges::visible_segments(&paths, camera, scene, size) {
                        let [a, b] = ends.map(|p| egui::pos2(p[0] as f32 / ppp, p[1] as f32 / ppp));
                        painter.line_segment([a, b], egui::Stroke::new(2.5, color));
                    }
                    if let Some(c) = feature.circle() {
                        if let Some(p) = camera.project(c.center.map(|v| v as f32), scene, size) {
                            let p = egui::pos2(p[0] / ppp, p[1] / ppp);
                            painter.line_segment(
                                [p - Vec2::new(7., 0.), p + Vec2::new(7., 0.)],
                                egui::Stroke::new(1.5, color),
                            );
                            painter.line_segment(
                                [p - Vec2::new(0., 7.), p + Vec2::new(0., 7.)],
                                egui::Stroke::new(1.5, color),
                            );
                        }
                    }
                }
                if let Some(pair) = self
                    .pair
                    .as_ref()
                    .filter(|_| self.measure && self.mode == Mode::Edge)
                {
                    if let (Some(a), Some(b)) = (
                        camera.project(pair.a.map(|v| v as f32), scene, size),
                        camera.project(pair.b.map(|v| v as f32), scene, size),
                    ) {
                        let a = egui::pos2(a[0] / ppp, a[1] / ppp);
                        let b = egui::pos2(b[0] / ppp, b[1] / ppp);
                        painter.line_segment(
                            [a, b],
                            egui::Stroke::new(1.5, Color32::from_rgb(110, 85, 155)),
                        );
                        for p in [a, b] {
                            painter.circle_filled(p, 3., Color32::WHITE);
                            painter.circle_stroke(
                                p,
                                3.,
                                egui::Stroke::new(1.5, Color32::from_rgb(110, 85, 155)),
                            );
                        }
                    }
                }
                let points: Vec<_> = self
                    .points
                    .iter()
                    .filter(|_| self.measure && matches!(self.mode, Mode::Distance | Mode::Angle))
                    .map(|&p| {
                        camera
                            .project(p, scene, size)
                            .map(|p| egui::pos2(p[0] / ppp, p[1] / ppp))
                    })
                    .collect();
                for pair in points.windows(2) {
                    if let [Some(a), Some(b)] = pair {
                        painter.line_segment([*a, *b], egui::Stroke::new(2., ACCENT));
                    }
                }
                for (i, p) in points.iter().enumerate() {
                    if let Some(p) = p {
                        painter.circle_filled(*p, 5., Color32::WHITE);
                        painter.circle_stroke(*p, 5., egui::Stroke::new(2., ACCENT));
                        painter.text(
                            *p + Vec2::new(10., -10.),
                            egui::Align2::LEFT_CENTER,
                            ["A", "B", "C"][i],
                            egui::FontId::proportional(13.),
                            ACCENT,
                        );
                    }
                }
            }
        }
        if self.help {
            egui::Window::new("Controls").fade_in(false).fade_out(false).resizable(false).collapsible(false).open(&mut self.help).show(ctx,|ui|{ui.label("Middle drag — rotate\nCtrl + middle drag — pan\nShift + middle drag — zoom\nAlt + middle drag — roll\nScroll — zoom\nF — fit  ·  R — reset\nM — measure  ·  S — section\nEsc — leave tools");});
        }
        if self.info {
            egui::Window::new("Model info")
                .fade_in(false)
                .fade_out(false)
                .resizable(false)
                .default_width(350.)
                .open(&mut self.info)
                .show(ctx, |ui| {
                    ui.label(RichText::new(name).strong());
                    if let Some(scene) = scene {
                        if let Some([w, h]) = scene.raster_size {
                            ui.label(format!("Saved image · {w} × {h} px"));
                        } else {
                            ui.label(format!(
                                "{} triangles  ·  {} segments  ·  {} points",
                                scene.triangles, scene.lines, scene.points
                            ));
                            ui.label(if scene.meters_per_unit.is_some() {
                                "Source units recognized"
                            } else {
                                "Source units unspecified"
                            });
                        }
                        if !scene.diagnostics.is_empty() {
                            ui.separator();
                            egui::ScrollArea::vertical()
                                .max_height(240.)
                                .show(ui, |ui| {
                                    for detail in &scene.diagnostics {
                                        ui.label(detail);
                                        ui.add_space(5.);
                                    }
                                });
                        }
                    }
                });
        }
        changed
    }
}
pub struct Frame {
    pub output: egui::FullOutput,
    pub meshes: Vec<egui::ClippedPrimitive>,
    pub changed: bool,
}
pub struct Ui {
    pub ctx: egui::Context,
    pub state: Option<egui_winit::State>,
    pub tools: Tools,
    pub update_state: super::updates::State,
    pub update_check: bool,
    pub update_restart: bool,
    pub activity: Activity,
    painter: Painter,
}
impl Ui {
    pub fn headless(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let ctx = egui::Context::default();
        let mut style = egui::Style::default();
        style.visuals = egui::Visuals::light();
        style.visuals.panel_fill = Color32::WHITE;
        style.visuals.window_fill = Color32::WHITE;
        style.visuals.override_text_color = Some(INK);
        style.visuals.selection.bg_fill = Color32::from_rgb(224, 243, 249);
        style.visuals.selection.stroke = egui::Stroke::new(1., ACCENT);
        style.visuals.window_shadow = egui::epaint::Shadow::NONE;
        style.visuals.window_corner_radius = egui::CornerRadius::ZERO;
        style.visuals.menu_corner_radius = egui::CornerRadius::ZERO;
        let widgets = &mut style.visuals.widgets;
        for state in [&mut widgets.noninteractive, &mut widgets.inactive, &mut widgets.hovered,
            &mut widgets.active, &mut widgets.open] {
            state.corner_radius = egui::CornerRadius::ZERO;
        }
        style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(246, 248, 250);
        style.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        style.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1., Color32::from_gray(227));
        style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(235, 245, 249);
        style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(235, 245, 249);
        style.visuals.widgets.hovered.bg_stroke =
            egui::Stroke::new(1., Color32::from_rgb(186, 216, 228));
        style.animation_time = 0.;
        style.spacing.button_padding = Vec2::new(10., 6.);
        style.spacing.item_spacing = Vec2::new(8., 8.);
        // egui keeps a style per theme and follows the system theme, which
        // is unknown here (so `set_style` would fill the dark slot) and
        // reported later by the window. Pin VTX's one light design.
        ctx.set_theme(egui::Theme::Light);
        ctx.set_style_of(egui::Theme::Light, style);
        Self {
            ctx,
            state: None,
            tools: Tools::default(),
            update_state: super::updates::State::default(),
            update_check: false,
            update_restart: false,
            activity: Activity::Idle,
            painter: Painter::new(device, format),
        }
    }
    pub fn new(window: &Window, device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let mut ui = Self::headless(device, format);
        ui.state = Some(egui_winit::State::new(
            ui.ctx.clone(),
            egui::ViewportId::ROOT,
            window,
            Some(window.scale_factor() as f32),
            Some(winit::window::Theme::Light),
            Some(device.limits().max_texture_dimension_2d as usize),
        ));
        ui.state.as_mut().unwrap().egui_input_mut().focused = window.has_focus();
        ui
    }
    pub fn event(&mut self, window: &Window, event: &WindowEvent) -> egui_winit::EventResponse {
        self.state.as_mut().unwrap().on_window_event(window, event)
    }
    pub fn begin(
        &mut self,
        window: Option<&Window>,
        scene: Option<&Scene>,
        camera: &mut Camera,
        size: [u32; 2],
        name: &str,
    ) -> Frame {
        if scene.is_some_and(|s| s.raster_size.is_some()) {
            self.tools.measure = false; self.tools.section = false;
            self.tools.edge_discovery = false; self.tools.clear();
        }
        let raw = if let (Some(state), Some(window)) = (&mut self.state, window) {
            state.take_egui_input(window)
        } else {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(size[0] as f32, size[1] as f32),
                )),
                // Report a theme as a real window does, so offscreen checks
                // render the style users actually see.
                system_theme: Some(egui::Theme::Light),
                ..Default::default()
            }
        };
        let ctx = self.ctx.clone();
        let mut changed = false;
        let output = ctx.run(raw, |ctx| {
            changed |= self.tools.show(ctx, scene, camera, size, name, &self.activity);
            if self.tools.updates_open {
                let mut updates_open = true;
                egui::Window::new("Updates")
                    .open(&mut updates_open)
                    .frame(tool_frame())
                    .resizable(false)
                    .collapsible(false)
                    .default_width(300.)
                    .show(ctx, |ui| {
                        ui.label(
                            RichText::new(format!("VTX {}", self.update_state.version))
                                .strong()
                                .size(18.),
                        );
                        ui.add_space(6.);
                        ui.label(&self.update_state.message);
                        ui.add_space(8.);
                        if ui
                            .add_enabled(!self.update_state.busy, egui::Button::new("Check now"))
                            .clicked()
                        {
                            self.update_check = true;
                        }
                        if self.update_state.ready.is_some()
                            && ui.button("Restart to update").clicked()
                        {
                            self.update_restart = true;
                        }
                        ui.add_space(6.);
                        ui.label(
                            RichText::new("Updates install when the last VTX window closes.")
                                .size(11.)
                                .color(Color32::from_gray(120)),
                        );
                    });
                self.tools.updates_open = updates_open;
            }
        });
        let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
        Frame {
            output,
            meshes,
            changed,
        }
    }
    pub fn paint(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        frame: &Frame,
    ) {
        self.painter.paint(
            device,
            queue,
            encoder,
            target,
            size,
            frame.output.pixels_per_point,
            &frame.output,
            &frame.meshes,
        );
    }
    pub fn finish(&mut self, window: &Window, frame: Frame) {
        if let Some(state) = &mut self.state {
            state.handle_platform_output(window, frame.output.platform_output);
        }
    }
}

#[cfg(test)]
mod tests {
    // Exercise the same widgets used by the section panel, not arithmetic stand-ins.
    fn section_input_frame(
        ctx: &egui::Context, kind: usize, value: &mut f64,
        modifiers: egui::Modifiers, events: Vec<egui::Event>,
    ) -> egui::Rect {
        let mut rect = egui::Rect::NOTHING;
        let _ = ctx.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600., 300.))),
            modifiers, events, ..Default::default()
        }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.spacing_mut().slider_width = 300.;
                match kind {
                    0 => {
                        let mut position = *value as f32;
                        rect = super::section_slider(ui, &mut position).rect;
                        *value = f64::from(position);
                    }
                    1 => rect = super::section_offset(ui, value, "mm").rect,
                    _ => {
                        let (response, delta) = super::section_nudge(ui, "+");
                        *value += delta;
                        rect = response.rect;
                    }
                }
            });
        });
        rect
    }

    fn section_pointer(pos: egui::Pos2, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers }
    }

    #[test]
    fn section_shift_drag_is_ten_times_finer_and_release_does_not_jump() {
        for kind in [0, 1] {
            let drag = |modifiers: egui::Modifiers| {
                let ctx = egui::Context::default();
                let mut value = 0.5;
                let rect = section_input_frame(&ctx, kind, &mut value, modifiers, vec![]);
                section_input_frame(&ctx, kind, &mut value, modifiers, vec![]);
                let start = rect.center();
                section_input_frame(&ctx, kind, &mut value, modifiers,
                    vec![egui::Event::PointerMoved(start), section_pointer(start, true, modifiers)]);
                let mid = start + egui::vec2(20., 0.);
                section_input_frame(&ctx, kind, &mut value, modifiers, vec![egui::Event::PointerMoved(mid)]);
                let before = value;
                let end = mid + egui::vec2(20., 0.);
                section_input_frame(&ctx, kind, &mut value, modifiers, vec![egui::Event::PointerMoved(end)]);
                let delta = value - before;
                let before_release = value;
                section_input_frame(&ctx, kind, &mut value, modifiers, vec![section_pointer(end, false, modifiers)]);
                assert!((value - before_release).abs() < 0.000002, "release jumped: widget {kind}");
                delta
            };
            let normal = drag(egui::Modifiers::NONE);
            let fine = drag(egui::Modifiers::SHIFT);
            assert!(fine > 0., "fine drag must actually move widget {kind}");
            assert!((normal / fine - 10.).abs() < 0.02, "widget {kind}: normal={normal}, fine={fine}");
            let combined = drag(egui::Modifiers { shift: true, ctrl: true, ..Default::default() });
            assert!((normal / combined - 10.).abs() < 0.02,
                "Shift must remain fine with Ctrl held: widget {kind}");
        }
    }

    #[test]
    fn section_shift_press_does_not_jump_and_nudge_remembers_pointer_modifiers() {
        let ctx = egui::Context::default();
        let mut value = 0.5;
        let rect = section_input_frame(&ctx, 0, &mut value, egui::Modifiers::NONE, vec![]);
        let pos = rect.right_center() - egui::vec2(10., 0.);
        section_input_frame(&ctx, 0, &mut value, egui::Modifiers::SHIFT,
            vec![egui::Event::PointerMoved(pos), section_pointer(pos, true, egui::Modifiers::SHIFT)]);
        assert_eq!(value, 0.5, "Shift press must not jump to absolute pointer position");
        let moved = pos - egui::vec2(20., 0.);
        section_input_frame(&ctx, 0, &mut value, egui::Modifiers::SHIFT,
            vec![egui::Event::PointerMoved(moved)]);
        assert!(value < 0.5 && value > 0.48);
        let before = value;
        section_input_frame(&ctx, 0, &mut value, egui::Modifiers::NONE, vec![]);
        assert_eq!(value, before, "releasing Shift during drag must not jump");
        section_input_frame(&ctx, 0, &mut value, egui::Modifiers::NONE,
            vec![egui::Event::PointerMoved(egui::pos2(-1000., moved.y))]);
        assert_eq!(value, 0., "drag must clamp at the section range boundary");

        for fine in [false, true] {
            let ctx = egui::Context::default();
            let mut value = 0.;
            let rect = section_input_frame(&ctx, 2, &mut value, egui::Modifiers::NONE, vec![]);
            let pos = rect.center();
            let modifiers = if fine { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
            // Some native event sequences deliver modifier state on the pointer
            // event before RawInput.modifiers catches up, or release Shift first.
            section_input_frame(&ctx, 2, &mut value, egui::Modifiers::NONE,
                vec![egui::Event::PointerMoved(pos), section_pointer(pos, true, modifiers)]);
            section_input_frame(&ctx, 2, &mut value, egui::Modifiers::NONE,
                vec![section_pointer(pos, false, egui::Modifiers::NONE)]);
            assert!((value - if fine { 0.001 } else { 0.01 }).abs() < 1e-12);
        }
    }
    use super::*;
    #[test]
    fn a_redraw_event_does_not_schedule_another_redraw() {
        assert!(!schedule_repaint(&WindowEvent::RedrawRequested, true));
        assert!(schedule_repaint(
            &WindowEvent::Resized(winit::dpi::PhysicalSize::new(800, 600)),
            true
        ));
        assert!(!schedule_repaint(
            &WindowEvent::Resized(winit::dpi::PhysicalSize::new(800, 600)),
            false
        ));
    }
    fn sample_scene(units: Option<f64>) -> Scene {
        Scene {
            explosion: None,
            parts_review: Default::default(),
            raster_size: None,
            curves: Vec::new(),
            meters_per_unit: units,
            bounds: [[0.; 3], [100.; 3]],
            parts: Vec::new(),
            center: [50.; 3],
            diameter: 173.205,
            triangles: 12,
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
    fn diameter_radius_units_and_stale_queries() {
        let scene = sample_scene(Some(0.001));
        let circle = super::super::features::Circle {
            center: [50., 50., 50.],
            u: [1., 0., 0.],
            v: [0., 1., 0.],
            radius: 12.7,
            start: 0.,
            sweep: std::f64::consts::TAU,
            deviation: 0.,
            samples: 64,
            exact: false,
            step: 0.1,
        };
        let mut tools = Tools {
            measure: true,
            mode: Mode::Diameter,
            selected: Some(Feature::Circle(circle)),
            ..Default::default()
        };
        assert_eq!(tools.result(&scene).as_deref(), Some("Ø 25.400 mm"));
        tools.inches = true;
        assert_eq!(tools.result(&scene).as_deref(), Some("Ø 1.000 in"));
        let context = PickContext {
            camera: Camera::default(),
            size: [1000, 800],
            at: [500, 400],
            serial: tools.serial,
            additive: false,
        };
        tools.indexing = true;
        tools.picked_at(Some([50., 50., 50.]), &context, &scene);
        tools.clear();
        tools.set_index(Index::default(), &scene);
        assert!(tools.selected.is_none());
        assert!(!tools.pending);
        tools.picked_at(Some([50., 50., 50.]), &context, &scene);
        assert!(tools.selected.is_none());
    }
    #[test]
    fn feature_selection_and_center_snapping_respect_visibility_and_section() {
        let scene = sample_scene(Some(0.001));
        let mut camera = Camera::default();
        camera.rotation = glm::quat_identity();
        let circle = super::super::features::Circle {
            center: [50., 50., 50.],
            u: [1., 0., 0.],
            v: [0., 1., 0.],
            radius: 12.7,
            start: 0.,
            sweep: std::f64::consts::TAU,
            deviation: 0.,
            samples: 64,
            exact: false,
            step: 0.1,
        };
        let index = Index::new(
            vec![
                Feature::Circle(circle.clone()),
                Feature::Cylinder {
                    rim: circle,
                    height: 20.,
                },
                Feature::Line {
                    a: [25., 25., 50.],
                    b: [75., 25., 50.],
                },
            ],
            0.,
        );
        let size = [1000, 800];
        let at = |camera: &Camera, p| {
            let p = camera.project(p, &scene, size).unwrap();
            [p[0] as u32, p[1] as u32]
        };
        let mut tools = Tools {
            measure: true,
            mode: Mode::Diameter,
            ..Default::default()
        };
        tools.set_index(index, &scene);
        let mut pick = |camera: &Camera, p: [f32; 3], hit: [f32; 3]| {
            let context = PickContext {
                camera: camera.clone(),
                size,
                at: at(camera, p),
                serial: tools.serial,
                additive: false,
            };
            tools.picked_at(Some(hit), &context, &scene);
            tools.selected.clone()
        };
        let rim = [62.7, 50., 50.];
        assert!(matches!(pick(&camera, rim, rim), Some(Feature::Circle(_))));
        let wall = [62.7, 50., 60.];
        assert!(matches!(pick(&camera, wall, wall), Some(Feature::Cylinder { .. })));
        assert!(pick(&camera, rim, [62.7, 50., 80.]).is_none());
        let mut cut = camera.clone();
        cut.clip = [0., 0., 1., 40.];
        assert!(pick(&cut, rim, rim).is_none());
        let index = tools.index.as_ref().unwrap();
        assert_eq!(
            index.snap(&camera, &scene, size, at(&camera, [50.; 3]), None).unwrap(),
            ([50., 50., 70.], "Center")
        );
        assert!(index
            .snap(&camera, &scene, size, at(&camera, [50.; 3]), Some([50., 50., 80.]))
            .is_none());
    }
    #[test]
    fn an_edge_crossing_the_section_keeps_its_visible_part() {
        let scene = sample_scene(Some(0.001));
        let mut camera = Camera::default();
        camera.rotation = glm::quat_identity();
        camera.clip = [1., 0., 0., 40.];
        let size = [1000, 800];
        let line = Feature::Line {
            a: [25., 50., 50.],
            b: [75., 50., 50.],
        };
        let paths = line.paths();
        let kept: Vec<_> = edges::visible_segments(&paths, &camera, &scene, size).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].0, [[25., 50., 50.], [40., 50., 50.]]);
        let pointer = |camera: &Camera, p| camera.project(p, &scene, size).unwrap().map(f64::from);
        let near = pointer(&camera, [30., 50., 50.]);
        let cut_away = pointer(&camera, [60., 50., 50.]);
        assert!(edges::screen_distance(&line, &camera, &scene, size, near) < 1.);
        assert!(edges::screen_distance(&line, &camera, &scene, size, cut_away) > 20.);
        camera.clip = [-1., 0., 0., -40.];
        let kept: Vec<_> = edges::visible_segments(&paths, &camera, &scene, size).collect();
        assert_eq!(kept[0].0, [[40., 50., 50.], [75., 50., 50.]]);
        let mut tools = Tools {
            measure: true,
            index: Some(Index::new(vec![line.clone()], 0.)),
            ..Default::default()
        };
        tools.picked_at(
            None,
            &PickContext {
                camera: camera.clone(),
                size,
                at: cut_away.map(|v| v as u32),
                serial: tools.serial,
                additive: false,
            },
            &scene,
        );
        assert_eq!(tools.selected, Some(line));
    }
    #[test]
    fn a_click_while_edges_load_selects_what_a_direct_click_would() {
        let scene = sample_scene(Some(0.001));
        let mut camera = Camera::default();
        camera.rotation = glm::quat_identity();
        let size = [1000, 800];
        let line = Feature::Line {
            a: [25., 50., 50.],
            b: [75., 50., 50.],
        };
        let index = Index::new(vec![line.clone()], 0.);
        let cache = edges::ScreenEdges::new(&index, &camera, &scene, size);
        let p = camera.project([50.; 3], &scene, size).unwrap();
        for offset in [3., 12.] {
            let at = [p[0] as u32, (p[1] + offset) as u32];
            let direct = cache
                .nearest(&index, at, EDGE_PICK_RADIUS, false, &scene, &camera)
                .map(|c| index.features[c.id].clone());
            let mut tools = Tools {
                measure: true,
                indexing: true,
                ..Default::default()
            };
            let context = PickContext {
                camera: camera.clone(),
                size,
                at,
                serial: tools.serial,
                additive: false,
            };
            tools.picked_at(Some([50., 50. - offset as f32 * 0.2, 0.]), &context, &scene);
            tools.set_index(Index::new(vec![line.clone()], 0.), &scene);
            assert_eq!(tools.selected, direct, "offset {offset}");
            assert_eq!(direct.is_some(), f64::from(offset) < EDGE_PICK_RADIUS);
        }
    }
    #[test]
    fn measurement_units_are_explicit_and_convert_mm_to_inches() {
        let scene = sample_scene(Some(0.001));
        let mut tools = Tools {
            measure: true,
            mode: Mode::Distance,
            points: vec![[0.; 3], [25.4, 0., 0.]],
            ..Default::default()
        };
        assert_eq!(tools.result(&scene).as_deref(), Some("25.400 mm"));
        tools.inches = true;
        assert_eq!(tools.result(&scene).as_deref(), Some("1.000 in"));
        let unknown = sample_scene(None);
        assert_eq!(tools.result(&unknown).as_deref(), Some("25.400 units"));
        tools.source_units = Some(0.001);
        assert_eq!(tools.result(&unknown).as_deref(), Some("1.000 in"));
    }
    #[test]
    fn saved_images_cannot_produce_model_measurements() {
        let mut scene = sample_scene(Some(0.001));
        scene.raster_size = Some([640, 480]);
        let tools = Tools {
            measure: true,
            mode: Mode::Distance,
            points: vec![[0.; 3], [25.4, 0., 0.]],
            ..Default::default()
        };
        assert!(tools.result(&scene).is_none());
    }
    #[test]
    fn toolbar_click_opens_measurement_and_section_plane_tracks_bounds() {
        let ctx = egui::Context::default();
        let scene = sample_scene(Some(0.001));
        let mut camera = Camera::default();
        let mut tools = Tools::default();
        let mut run = |events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 832.),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                tools.show(ctx, Some(&scene), &mut camera, [1280, 832], "test.sldprt", &Activity::Idle);
            });
        };
        run(vec![]);
        run(vec![]);
        let pos = egui::pos2(150., 24.);
        run(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        run(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        drop(run);
        assert!(
            tools.measure,
            "the actual toolbar should open the measure panel"
        );
        tools.section = true;
        tools.axis = 2;
        tools.position = 0.25;
        let _ = ctx.run(Default::default(), |ctx| {
            tools.show(ctx, Some(&scene), &mut camera, [1280, 832], "test", &Activity::Idle);
        });
        assert_eq!(camera.clip, [0., 0., 1., 25.]);
        tools.flip = true;
        let _ = ctx.run(Default::default(), |ctx| {
            tools.show(ctx, Some(&scene), &mut camera, [1280, 832], "test", &Activity::Idle);
        });
        assert_eq!(camera.clip, [0., 0., -1., -25.]);
    }
    #[test]
    fn distances_and_degenerate_angles() {
        assert!((distance([0.; 3], [3., 4., 0.]) - 5.).abs() < 1e-12);
        assert!((angle([1., 0., 0.], [0.; 3], [0., 1., 0.]).unwrap() - 90.).abs() < 1e-12);
        assert!(angle([0.; 3], [0.; 3], [1.; 3]).is_none());
    }
    #[test]
    fn face_section_survives_restore_and_supports_fine_positions() {
        let ctx = egui::Context::default();
        let scene = sample_scene(Some(0.001));
        let normal = [0.6, 0.8, 0.];
        let mut tools = Tools::default();
        tools.restore_section((true, 0, 0.500001, false, Some(normal)));
        let mut camera = Camera::default();
        let mut show = |tools: &mut Tools, camera: &mut Camera| {
            let _ = ctx.run(Default::default(), |ctx| {
                tools.show(ctx, Some(&scene), camera, [1280, 832], "test", &Activity::Idle);
            });
        };
        show(&mut tools, &mut camera);
        assert_eq!(&camera.clip[..3], &normal);
        assert!((camera.clip[3] - 70.00014).abs() < 0.00002);
        let saved = tools.section_settings();
        tools.section_pick = true;
        show(&mut tools, &mut camera);
        assert_eq!(camera.clip, [0.; 4], "face selection shows the full model");
        tools.restore_section(saved);
        show(&mut tools, &mut camera);
        assert_eq!(tools.section_settings(), saved);
        assert!(!tools.section_pick);
        assert_eq!(tools.scale(&scene), (1., "mm"));
        tools.inches = true;
        assert!((tools.scale(&scene).0 - 1. / 25.4).abs() < 1e-12);
    }
    #[test]
    fn hot_reload_keeps_unsaved_annotation_draft_text() {
        let scene = sample_scene(Some(0.001));
        let mut markup = super::super::markup::Markup::default();
        markup.placing = true;
        markup.picked(Some([25.; 3]), &Camera::default(), &scene);
        let mut snapshot = serde_json::to_value(markup.hot_notes()).unwrap();
        snapshot["draft"]["text"] = serde_json::json!("Unfinished section review");
        let mut restored = super::super::markup::Markup::default();
        restored.restore_hot_notes(serde_json::from_value(snapshot.clone()).unwrap(), &scene);
        assert!(restored.unsaved());
        assert_eq!(serde_json::to_value(restored.hot_notes()).unwrap(), snapshot);
    }
    #[test]
    fn edge_clicks_replace_ctrl_adds_and_ctrl_deselects() {
        let a = Feature::Line {
            a: [0.; 3],
            b: [10., 0., 0.],
        };
        let b = Feature::Line {
            a: [0., 5., 0.],
            b: [10., 5., 0.],
        };
        let c = Feature::Line {
            a: [0., 7., 0.],
            b: [10., 7., 0.],
        };
        let mut t = Tools::default();
        assert_eq!(t.mode as u8, Mode::Edge as u8);
        t.select_edge(Some(a.clone()), false);
        assert!(t.measure);
        assert_eq!(t.selected_edges.len(), 1);
        t.select_edge(Some(b.clone()), true);
        assert_eq!(t.selected_edges.len(), 2);
        assert!((t.pair.as_ref().unwrap().distance - 5.).abs() < 1e-12);
        assert_eq!(t.pair.as_ref().unwrap().angle, Some(0.));
        assert_eq!(
            t.result(&sample_scene(Some(0.001))).as_deref(),
            Some("5.000 mm")
        );
        t.select_edge(Some(b), true);
        assert_eq!(t.selected_edges, vec![a.clone()]);
        assert!(t.pair.is_none());
        t.select_edge(Some(c.clone()), false);
        assert_eq!(t.selected_edges, vec![c]);
        t.select_edge(None, true);
        assert_eq!(t.selected_edges.len(), 1);
        t.select_edge(None, false);
        assert!(t.selected_edges.is_empty());
        assert!(t.selected.is_none());
    }
    #[test]
    fn screen_cache_finds_edges_and_rejects_occlusion_and_stale_views() {
        let scene = sample_scene(Some(0.001));
        let mut camera = Camera::default();
        camera.rotation = glm::quat_identity();
        let line = Feature::Line {
            a: [25., 50., 50.],
            b: [75., 50., 50.],
        };
        let index = Index::new(vec![line], 0.);
        let size = [1000, 800];
        let cache = edges::ScreenEdges::new(&index, &camera, &scene, size);
        let p = camera.project([50.; 3], &scene, size).unwrap();
        let c = cache
            .nearest(
                &index,
                [p[0] as u32, p[1] as u32],
                10.,
                false,
                &scene,
                &camera,
            )
            .unwrap();
        assert_eq!(c.id, 0);
        assert!(edges::visible(&c, Some([50.; 3]), &camera, &scene));
        assert!(!edges::visible(&c, Some([50., 50., 80.]), &camera, &scene));
        assert!(cache.matches(&camera, size));
        camera.zoom *= 2.;
        assert!(!cache.matches(&camera, size));
        assert!(!cache.matches(&Camera::default(), [1200, 800]));
        camera.rotation = glm::quat_identity();
        camera.clip = [1., 0., 0., 40.];
        let clipped = edges::ScreenEdges::new(&index, &camera, &scene, size);
        let p = camera.project([60., 50., 50.], &scene, size).unwrap();
        assert!(clipped
            .nearest(
                &index,
                [p[0] as u32, p[1] as u32],
                10.,
                false,
                &scene,
                &camera
            )
            .is_none());
    }
    #[test]
    fn a_new_measurement_replaces_the_previous_pair() {
        let mut t = Tools {
            measure: true,
            mode: Mode::Distance,
            ..Default::default()
        };
        for i in 0..3 {
            t.picked(Some([i as f32, 0., 0.]));
        }
        assert_eq!(t.points, vec![[2., 0., 0.]]);
        t.picked(None);
        assert_eq!(t.points.len(), 1);
        assert!(!t.message.is_empty());
    }
}
