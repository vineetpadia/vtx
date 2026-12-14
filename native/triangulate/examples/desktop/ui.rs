use super::{
    camera::Camera,
    edges,
    features::{Feature, Index},
    model::Scene,
    theme::palette,
    symbols::Icon,
    ui_gpu::Painter,
};
use egui::{Color32, RichText, Vec2};
use nalgebra_glm as glm;
use winit::{event::WindowEvent, window::Window};

/// How near, in logical pixels, a click must be to an edge to select it.
const EDGE_PICK_RADIUS: f64 = 10.;
#[path = "measurement.rs"]
mod measurement;
/// Work shorter than this is never announced; it would only flash.
const BUSY_NOTICE: std::time::Duration = std::time::Duration::from_millis(250);
pub fn schedule_repaint(event: &WindowEvent, repaint: bool) -> bool {
    repaint && !matches!(event, WindowEvent::RedrawRequested)
}
/// Inspector focus is separate from the model state: a section can stay cut
/// while another tool occupies the same space.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page { Parts, Explode, Measure, Properties, Analyze, Section, Notes, Views, Settings, Info, Controls }
impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Parts => "Parts", Self::Explode => "Explode", Self::Measure => "Measure",
            Self::Section => "Section", Self::Notes => "Annotations", Self::Info => "Model info", Self::Views => "Saved views",
            Self::Controls => "Controls", Self::Settings => "Settings", Self::Properties => "Properties", Self::Analyze => "Analyze",
        }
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
        egui::Button::new(RichText::new("×").size(17.).color(palette(ui.ctx()).muted))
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

fn tool_frame(ctx: &egui::Context) -> egui::Frame {
    let colors = palette(ctx);
    egui::Frame::new()
        .fill(colors.panel)
        .stroke(egui::Stroke::new(1., colors.border))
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
    Smart,
    Faces,
    PointFace,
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
    pub bar: super::tabs::Bar,
    pub properties: super::properties::Properties,
    pub analysis: super::analysis::Panel,
    first_plane: Option<super::section::Plane>,
    face_metrics: Option<(f64, f64)>,
    pub history: super::dimensions::History,
    reading_changed: bool,
    first_face: Option<super::picking::Hit>,
    face_result: Option<measurement::Reading>,
    pub selection: super::selection::Selection,
    pub recent: super::recent::Recent,
    pub recent_open: Option<std::path::PathBuf>,
    pub capture: Option<super::capture::Request>,
    pub report: Option<bool>,
    pub notice: Option<(String, std::time::Instant)>,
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
    pub preferences: super::preferences::Panel,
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
    pub(super) source_units: Option<f64>,
    pub(super) inches: bool,
    page: Option<Page>,
    last_tools: [bool; 4],
    pub updates_open: bool,
}
impl Default for Tools {
    fn default() -> Self {
        Self {
            bar: Default::default(),
            properties: Default::default(),
            analysis: Default::default(),
            first_plane: None,
            face_metrics: None,
            history: Default::default(),
            reading_changed: false,
            first_face: None,
            face_result: None,
            selection: Default::default(),
            recent: Default::default(),
            recent_open: None,
            capture: None,
            report: None,
            notice: None,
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
            preferences: Default::default(),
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
            page: None,
            last_tools: [false; 4],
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
    fn active_tools(&self) -> [bool; 4] {
        [self.parts_open, self.section, self.measure, self.markup.open]
    }

    fn sync_page(&mut self) {
        let active = self.active_tools();
        for (i, &page) in [Page::Parts, Page::Section, Page::Measure, Page::Notes].iter().enumerate() {
            if active[i] && !self.last_tools[i] { self.page = Some(page); }
            if !active[i] && self.page == Some(page) { self.page = None; }
        }
        self.last_tools = active;
    }

    pub(super) fn inspect_surface(&self) -> bool {
        self.page.is_some_and(|p| p != Page::Measure) && !self.markup.placing && !self.section_pick
    }

    fn toggle_page(&mut self, page: Page) {
        let open = self.page != Some(page);
        self.page = open.then_some(page);
        self.markup.placing = false;
        self.section_pick = false;
        self.cancel_pending();
        self.parts_open = page == Page::Parts && open;
        self.measure = page == Page::Measure && open;
        self.edge_discovery = false;
        self.hovered = None;
        match page {
            Page::Measure => {
                if open && self.mode == Mode::Edge && self.selected.is_none() { self.mode = Mode::Smart; }
                self.message.clear();
            }
            Page::Section => self.section = open,
            Page::Notes => self.markup.open = open,
            _ => (),
        }
        self.last_tools = self.active_tools();
    }

    pub fn open_views(&mut self) { self.toggle_page(Page::Views); }
    pub fn open_settings(&mut self) { self.page = Some(Page::Settings); }
    pub fn open_properties(&mut self) { self.toggle_page(Page::Properties); }
    pub fn open_analysis(&mut self) { self.toggle_page(Page::Analyze); }
    pub fn analyzing(&self) -> bool { self.page == Some(Page::Analyze) && self.bar.compare.is_none() }
    pub fn toggle_measure(&mut self) { self.toggle_page(Page::Measure); }
    pub fn edge_result(&self) -> bool { self.mode == Mode::Edge || (self.mode == Mode::Smart && self.selected.is_some()) }

    pub fn apply_units(&mut self, prefs: &super::settings::Preferences) {
        self.snap = prefs.snap;
        self.inches = prefs.inches;
    }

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
        self.apply_plane(hit.plane, scene, &context.camera);
    }

    fn apply_plane(&mut self, plane: super::section::Plane, scene: &Scene, camera: &Camera) {
        let plane = plane.clip();
        let normal = [plane[0], plane[1], plane[2]];
        let [min, max] = super::section::projection_bounds(scene, camera, normal);
        self.section = true;
        self.page = Some(Page::Section);
        self.section_normal = Some(normal);
        self.position = if max > min { ((plane[3] - min) / (max - min)).clamp(0., 1.) } else { 0.5 };
        self.flip = false;
        self.section_pick = false;
        self.message.clear();
    }

    pub fn needs_features(&self) -> bool {
        self.edge_discovery
            || (self.measure && (matches!(self.mode, Mode::Diameter | Mode::Edge | Mode::Smart)
                || (self.snap && matches!(self.mode, Mode::Distance | Mode::Angle))))
    }
    pub fn clear(&mut self) {
        self.history.clear_current();
        self.reading_changed = false;
        self.first_face = None;
        self.first_plane = None;
        self.face_metrics = None;
        self.face_result = None;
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
            if self.mode == Mode::Edge && self.selected.is_some() && !context.additive {
                self.selection.pick(scene, None, None);
            }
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
                self.reading_changed = true;
            }
            self.message = if self.selected.is_none() && (self.mode != Mode::Edge || scene.parts_review.state().selected().is_none()) {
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
        self.reading_changed = true;
        self.first_face = None;
        self.first_plane = None;
        self.face_metrics = None;
        self.face_result = None;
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
                self.page = Some(Page::Measure);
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
            self.reading_changed = true;
            self.message.clear();
        } else {
            self.message = "No surface here. Click on the model.".into();
        }
    }
    fn save_pins(&mut self) {
        if let Err(error) = super::pin_cache::save(&self.markup, &self.history, self.source_units, self.inches) {
            self.markup.mark_dirty();
            self.message = format!("Could not save pins locally: {error}. Use Annotate > Save as.");
        }
    }

    fn unit_controls(&mut self, ui: &mut egui::Ui, scene: &Scene) {
        if scene.meters_per_unit.is_none() {
            let before = self.source_units;
            const OPTIONS: [(Option<f64>, &str); 4] = [
                (None, "Unspecified"), (Some(0.001), "Millimeters"),
                (Some(0.0254), "Inches"), (Some(1.), "Meters"),
            ];
            let label = OPTIONS.iter().find(|(v, _)| *v == self.source_units).map_or("Unspecified", |(_, name)| *name);
            ui.horizontal(|ui| {
                ui.label("Source units");
                egui::ComboBox::from_id_salt("source-units").selected_text(label).show_ui(ui, |ui| {
                    for (value, label) in OPTIONS { ui.selectable_value(&mut self.source_units, value, label); }
                });
            });
            if before != self.source_units && self.history.has_pins() { self.save_pins(); }
        }
        if scene.meters_per_unit.or(self.source_units).is_some() {
            ui.horizontal(|ui| {
                ui.label("Display");
                ui.selectable_value(&mut self.inches, false, "mm");
                ui.selectable_value(&mut self.inches, true, "in");
            });
        }
    }

    pub(super) fn scale(&self, scene: &Scene) -> (f64, &'static str) {
        match scene.meters_per_unit.or(self.source_units) {
            Some(m) => (
                m * if self.inches { 1. / 0.0254 } else { 1000. },
                if self.inches { "in" } else { "mm" },
            ),
            None => (1., "units"),
        }
    }
    pub fn source_label(&self) -> Option<&'static str> { self.reading().map(|r|r.source) }

    pub fn result(&self, scene: &Scene) -> Option<String> {
        if scene.raster_size.is_some() { return None; }
        let (scale, suffix) = self.scale(scene);
        let reading = self.reading()?;
        let text = reading.value.display(scale, suffix);
        Some(if self.mode == Mode::Diameter { format!("Ø {text}") } else { text })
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
        if self.bar.compare.is_some() {
            self.bar.comparison(ctx);
            return false;
        }
        if !scene.is_some_and(|s| s.explosion.is_some()) {
            self.parts_open = false;
        }
        self.sync_page();
        self.refresh_reading(camera);
        self.pixels_per_point = ctx.pixels_per_point();
        let old_explode = camera.explode;
        let old_explode_layout = camera.legacy_explode;
        self.dragging_explode = false;
        let available = scene.is_some();
        let colors = palette(ctx);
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
                        ui.label(RichText::new(title).size(23.).color(colors.ink));
                        // Reserve the detail line in every state so the title
                        // does not shift when loading begins or ends.
                        ui.add_space(7.);
                        ui.label(
                            RichText::new(if detail.is_empty() { " " } else { &detail })
                                .size(13.)
                                .color(colors.muted),
                        );
                    });
                });
        }
        // The panel's own separator draws the single hairline under the bar.
        egui::TopBottomPanel::top("toolbar")
            .exact_height(48.)
            .frame(
                egui::Frame::new()
                    .fill(colors.panel)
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
                    ui.label(RichText::new("VTX").strong().color(colors.ink).size(14.));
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
                            && ui.selectable_label(self.page == Some(Page::Parts), "Parts")
                                .on_hover_text("Show or isolate assembly components")
                                .clicked()
                        {
                            self.toggle_page(Page::Parts);
                        }
                        if scene.explosion.is_some() && ui.selectable_label(self.page == Some(Page::Explode), "Explode").clicked() {
                            self.toggle_page(Page::Explode);
                        }
                    }
                    ui.add_enabled_ui(available && scene.is_some_and(|s| s.raster_size.is_none()), |ui| {
                        if ui
                            .selectable_label(self.page == Some(Page::Measure), "Measure")
                            .on_hover_text("Select edges or measure points · M")
                            .clicked()
                        {
                            self.toggle_page(Page::Measure);
                        }
                        if ui
                            .selectable_label(self.page == Some(Page::Section), "Section")
                            .on_hover_text("Inspect inside with a visual cut · S")
                            .clicked()
                        {
                            self.toggle_page(Page::Section);
                            changed = true;
                        }
                        if ui.selectable_label(self.page == Some(Page::Properties), "Properties").clicked() {
                            self.open_properties();
                        }
                        if scene.is_some_and(|s| s.triangles > 0) && ui.selectable_label(self.page == Some(Page::Analyze), "Analyze").clicked() {
                            self.open_analysis();
                        }
                        ui.menu_button("Views", |ui| {
                            for (label, key, redo, enabled) in [("Undo", "Ctrl+Z", false, self.bar.undo), ("Redo", "Ctrl+Y", true, self.bar.redo)] {
                                if ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(key)).clicked() {
                                    self.bar.action = Some(super::tabs::Action::Undo(redo));
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui.button("Saved views…").clicked() {
                                self.open_views();
                                ui.close();
                            }
                            ui.separator();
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
                            changed |= camera.style_controls(ui);
                            if ui.button("Fit view     F").clicked() {
                                if let Some(scene) = scene {
                                    camera.frame(scene, size[0] as f32 / size[1].max(1) as f32);
                                }
                                changed = true;
                                ui.close();
                            }
                        });
                    });
                    if ui.add_enabled(available, egui::Button::new("Annotate").selected(self.page == Some(Page::Notes))).clicked() {
                        self.toggle_page(Page::Notes);
                    }
                    if ui.selectable_label(self.page == Some(Page::Settings), "Settings").clicked() {
                        self.toggle_page(Page::Settings);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // The canvas already says what is happening when no
                        // model is open; the toolbar only names the file.
                        let quiet = colors.muted;
                        let (label, color, detail) = match activity {
                            Activity::Opening { .. } if available && opening.is_some() => {
                                (format!("Opening {}…", opening.unwrap_or_default()), quiet, None)
                            }
                            Activity::Failed { name: file, message } if available => (
                                format!("Couldn’t open {file}"),
                                colors.warning,
                                Some(message.as_str()),
                            ),
                            _ if available && self.bar.names.len() < 2 => (name.to_owned(), quiet, None),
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
        self.bar.strip(ctx);
        // The inspector overlays the canvas; never resize the camera's coordinate space.
        if let Some(page) = self.page {
            egui::SidePanel::left("inspector").exact_width(298.).resizable(false)
                .frame(tool_frame(ctx)).show(ctx, |ui| {
                    if panel_header(ui, page.title(), "Close panel") {
                        self.toggle_page(page);
                        return;
                    }
                    ui.separator();
                    ui.add_space(6.);
                    if page == Page::Parts {
                        if let Some(scene) = scene.filter(|s| s.explosion.is_some()) {
                            super::bom::show(ui, scene);
                            changed |= self.parts_panel.show(ui, scene);
                        }
                        return;
                    }
                    egui::ScrollArea::vertical().id_salt(page.title()).auto_shrink([false, false]).show(ui, |ui| {
                        changed |= self.inspector(ui, page, scene, camera, size, name);
                    });
                });
        }
        if let Some(scene) = scene {
            self.markup.overlay(ctx, scene, camera, size);
        }
        if let Some(scene) = scene.filter(|s| s.raster_size.is_none()) {
            if self.page == Some(Page::Section) && self.section && !self.section_pick && !scene.plan_view {
                let normal = self.section_direction();
                changed |= super::gizmo::show(ctx, scene, camera, size, normal, &mut self.position, self.flip);
            }
            let before = (camera.rotation, camera.zoom, camera.pan);
            if self.preferences.store.prefs().cube {
                super::orientation::show(ctx, camera, scene);
            }
            changed |= before != (camera.rotation, camera.zoom, camera.pan);
            let (redraw, plane) = self.selection.run(ctx, scene, camera, super::camera::aspect(size));
            changed |= redraw;
            if let Some(plane) = plane {
                self.cancel_pending();
                self.apply_plane(plane, scene, camera);
                ctx.request_repaint();
            }
        }
        changed |= self.finish_view(ctx, scene, camera, size, old_explode, old_explode_layout, changed);
        changed
    }

    fn inspector(&mut self, ui: &mut egui::Ui, page: Page, scene: Option<&Scene>, camera: &mut Camera, size: [u32; 2], name: &str) -> bool {
        let colors = palette(ui.ctx());
        let mut changed = false;
        let ctx = ui.ctx().clone();
        if page == Page::Settings {
            if self.preferences.show(ui) { return false; }
            ui.separator();
            if let Some(path) = self.recent.menu(ui) { self.recent_open = Some(path); }
            if let Some(scene) = scene {
                use super::{capture::Request, file_review::Action};
                ui.horizontal(|ui| {
                    for (label, action) in [("Previous", Action::Previous), ("Reload", Action::Reload), ("Next", Action::Next)] {
                        if ui.button(label).clicked() { self.file_action = Some(action); }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("Copy image").on_hover_text("Ctrl+Shift+C").clicked() { self.capture = Some(Request::Copy); }
                    if ui.button("Save PNG…").on_hover_text("Ctrl+Shift+S").clicked() { self.capture = Some(Request::Save); }
                });
                ui.horizontal(|ui| {
                    if ui.button("Model info").clicked() { self.toggle_page(Page::Info); }
                    if ui.button("Reset view").clicked() {
                        camera.fit(scene, super::camera::aspect(size));
                        changed = true;
                    }
                });
            }
            ui.horizontal(|ui| {
                if ui.button("Controls").clicked() { self.toggle_page(Page::Controls); }
                if ui.button("Check for updates").clicked() { self.updates_open = true; }
            });
            ui.weak(format!("VTX {}", super::updates::VERSION));
        }
        if let Some(scene) = scene.filter(|_| page == Page::Analyze) {
            let (scale, unit) = self.scale(scene);
            changed |= self.analysis.show(ui, scene, camera, &self.bar, scale, unit);
        }
        if let Some(scene) = scene.filter(|_| page == Page::Properties) {
            self.unit_controls(ui, scene);
            ui.separator();
            self.properties.show(ui, scene, camera, self.source_units, self.inches);
        }
        if page == Page::Measure {
                    let has_faces = scene.is_some_and(|s| !s.plan_view && s.triangles > 0);
                    if !has_faces && matches!(self.mode, Mode::Smart | Mode::Faces | Mode::PointFace) { self.mode = Mode::Edge; }
                    let old = self.mode;
                    super::symbols::modes(ui, &mut self.mode, has_faces);
                    if old != self.mode {
                        self.clear();
                    }
                    ui.add_space(8.);
                    let hint = match self.mode {
                        Mode::Smart if self.first_face.is_some() => "Pick a second face for separation or angle.",
                        Mode::Smart => "Click an edge or two faces. Ctrl-click a second edge to compare.",
                        Mode::Faces => "Pick two faces for plane separation or acute angle.",
                        Mode::PointFace => "Pick a point, then a face for perpendicular distance to its plane.",
                        Mode::Distance => "Click two points on the model.",
                        Mode::Angle => "Click three points. The middle point is the vertex.",
                        Mode::Diameter => "Click a circular rim or cylindrical wall.",
                        Mode::Edge => "Click an edge. Ctrl-click another to compare.",
                    };
                    ui.label(RichText::new(hint).color(colors.muted).size(12.));
                    if matches!(self.mode, Mode::Distance | Mode::Angle) {
                        ui.checkbox(&mut self.snap, "Snap to endpoints and centers");
                    }
                    if let Some(scene) = scene {
                        self.unit_controls(ui, scene);
                        ui.add_space(10.);
                        if let Some((area, perimeter)) = self.face_metrics {
                            let (scale, unit) = self.scale(scene);
                            ui.label("First face · analytic STEP trims");
                            ui.label(format!("Area   {:.3} {unit}²", area * scale * scale));
                            ui.label(format!("Perimeter   {:.3} {unit}", perimeter * scale));
                            ui.separator();
                        }
                        if let Some(result) = self.result(scene) {
                            if let Some(reading) = self.reading() { ui.label(reading.label); }
                            ui.label(RichText::new(&result).size(28.).strong().color(colors.ink));
                            if self.edge_result() && self.pair.is_some() {
                                let (scale,suffix)=self.scale(scene);
                                let mut remove=None;
                                for (i,f) in self.selected_edges.iter().enumerate(){ui.horizontal(|ui|{ui.label(RichText::new(format!("Edge {} · {:.3} {suffix}",i+1,f.length()*scale)).color(if i==0{colors.accent}else{colors.second}));if close_button(ui).on_hover_text("Remove edge").clicked(){remove=Some(i);}});}
                                if let Some(i)=remove{let f=self.selected_edges[i].clone();self.select_edge(Some(f),true);}
                                if let Some(pair)=&self.pair {
                                    if let Some(angle)=pair.angle {ui.label(format!("Acute angle  {angle:.2}°"));}
                                    if let (Some(a),Some(b))=(self.selected_edges[0].circle(),self.selected_edges[1].circle()){ui.label(format!("Center distance  {:.3} {suffix}",(0..3).map(|i|(a.center[i]-b.center[i]).powi(2)).sum::<f64>().sqrt()*scale));}
                                    ui.label(format!("Total edge length  {:.3} {suffix}",self.selected_edges.iter().map(Feature::length).sum::<f64>()*scale));
                                }
                            } else if self.mode == Mode::Diameter || self.edge_result() {
                                if let Some(feature) = &self.selected {
                                    let (scale, suffix) = self.scale(scene);
                                    if let Some(c) = feature.circle() {
                                        if self.edge_result() { ui.label(format!("Diameter  {:.3} {suffix}",c.radius*2.*scale)); }
                                        ui.label(format!(
                                            "Radius  {:.3} {suffix}",
                                            c.radius * scale
                                        ));
                                        if let Feature::Cylinder { height, .. } = feature {
                                            let [x,y,z] = c.normal();
                                            ui.label(format!("Axial span   {:.3} {suffix}", height.abs() * scale));
                                            ui.label(format!("Axis   {x:.3}, {y:.3}, {z:.3}"));
                                        }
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
                                    .color(colors.muted),
                                );
                            }
                            ui.add_space(6.);
                            ui.horizontal(|ui| {
                                if Icon::Copy.button(ui, "Copy measurement") {
                                    let reading = self.reading().unwrap();
                                    let mut text = format!("{}: {result}", reading.label);
                                    if let Some(pair)=&self.pair {
                                        let (scale,suffix)=self.scale(scene);
                                        text.push_str(&format!("; edge 1: {:.3} {suffix}; edge 2: {:.3} {suffix}",self.selected_edges[0].length()*scale,self.selected_edges[1].length()*scale));
                                        if let Some(angle)=pair.angle{text.push_str(&format!("; acute angle: {angle:.2}°"));}
                                        if let (Some(a),Some(b))=(self.selected_edges[0].circle(),self.selected_edges[1].circle()) {
                                            text.push_str(&format!("; center distance: {:.3} {suffix}",super::vec3::length(super::vec3::sub(a.center,b.center))*scale));
                                        }
                                    }
                                    if let Some(c) =
                                        self.selected.as_ref().and_then(Feature::circle)
                                    {
                                        let (scale, suffix) = self.scale(scene);
                                        text.push_str(&format!("; R {:.3} {suffix}", c.radius * scale));
                                    }
                                    text.push_str("; ");
                                    text.push_str(reading.source);
                                    ctx.copy_text(text);
                                }
                                if Icon::Clear.button(ui, "Clear current measurement") {
                                    self.clear();
                                }
                            });
                        } else if matches!(self.mode, Mode::Smart | Mode::Faces | Mode::PointFace) {
                            ui.strong(if self.first_face.is_some() { "Select target face" } else if self.mode == Mode::PointFace { "Select a point" } else if self.mode == Mode::Smart { "Select an edge or face" } else { "Select first face" });
                            if self.first_face.is_some() && Icon::Clear.button(ui, "Clear selection") { self.clear(); }
                        } else if matches!(self.mode, Mode::Distance | Mode::Angle) {
                            ui.label(
                                RichText::new(format!(
                                    "{} / {} points",
                                    self.points.len(),
                                    if self.mode == Mode::Distance { 2 } else { 3 }
                                ))
                                .size(23.)
                                .color(colors.muted),
                            );
                            if !self.points.is_empty() && Icon::Clear.button(ui, "Clear selected points") {
                                self.clear();
                            }
                        } else {
                            ui.label(
                                RichText::new("Select an edge")
                                    .size(23.)
                                    .color(colors.muted),
                            );
                        }
                        ui.add_space(9.);
                        ui.separator();
                        if let Some(reading) = self.reading() {
                            ui.label(RichText::new(reading.source).size(11.).color(colors.muted));
                        }
                        if scene.meters_per_unit.is_none() && self.source_units.is_none() {
                            ui.label(
                                RichText::new("Choose source units to read mm or inches.")
                                    .size(11.)
                                    .color(colors.warning),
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
                        let (scale, suffix) = self.scale(scene);
                        if self.history.show(ui, scale, suffix) { self.save_pins(); }
                    }
        }
        if page == Page::Section {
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
                    ui.small("Drag the handle on the model. Shift for fine motion, double-click to center.");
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
                    if let Some(scene) = scene { changed |= camera.section_controls(ui, scene); }
        }
        if let Some(scene) = scene.filter(|_| matches!(page, Page::Notes | Page::Views)) {
            let was_placing = self.markup.placing;
            let restore = if page == Page::Views {
                self.markup.views(ui, scene, camera)
            } else {
                self.markup.show(ui, scene, camera)
            };
            if let Some(view) = restore {
                view.restore(camera);
                self.restore_section(view.section());
                self.cancel_pending();
                changed = true;
            }
            if page == Page::Notes {
                ui.separator();
                ui.label("Export review");
                ui.horizontal(|ui| {
                    if ui.button("PDF report…").clicked() { self.report = Some(true); }
                    if ui.button("Image…").clicked() { self.report = Some(false); }
                });
            }
            if self.markup.placing && !was_placing {
                self.measure = false;
                self.edge_discovery = false;
                self.clear();
            }
        }
        if let Some(scene) = scene.filter(|_| page == Page::Explode) {
            if let Some(explosion) = &scene.explosion {
                ui.label(format!("{} components", explosion.count));
                let mut percent = camera.explode * 100.;
                ui.spacing_mut().slider_width = ui.available_width() - 70.;
                let slider = ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).suffix("%"));
                self.dragging_explode = slider.dragged();
                let mut amount = percent / 100.;
                ui.horizontal(|ui| {
                    if ui.button("Assemble").clicked() { amount = 0.; }
                    if ui.button("Fit").clicked() {
                        camera.frame(scene, super::camera::aspect(size));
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
            }
        }
        if page == Page::Controls {
            ui.label("Middle drag — rotate\nCtrl + middle drag — pan\nShift + middle drag — zoom\nAlt + middle drag — roll\nScroll — zoom\nF — fit selection or model\nR — reset\nRight click — part and face actions\nH — hide  ·  Shift+H — show all\nI — isolate  ·  T — transparency\nN — normal to picked face\nM — measure  ·  S — section\nCtrl+Shift+C — copy view\nCtrl+Shift+S — save PNG\nCtrl+Z / Ctrl+Y — undo / redo\nCtrl+Tab — next tab\nCtrl+W — close tab\nEsc — leave tools");
        }
        if let Some(scene) = scene.filter(|_| page == Page::Info) {
            ui.label(RichText::new(name).strong());
            if let Some([w,h]) = scene.raster_size {
                ui.label(format!("Saved image · {w} × {h} px"));
            } else {
                ui.label(format!("{} triangles\n{} segments\n{} points", scene.triangles, scene.lines, scene.points));
                ui.label(if scene.meters_per_unit.is_some() { "Source units recognized" } else { "Source units unspecified" });
            }
            for detail in &scene.diagnostics { ui.separator(); ui.label(detail); }
        }
        changed
    }

    fn finish_view(&mut self, ctx: &egui::Context, scene: Option<&Scene>, camera: &mut Camera, size: [u32; 2], old_explode: f32, old_explode_layout: bool, mut changed: bool) -> bool {
        if old_explode != camera.explode || old_explode_layout != camera.legacy_explode {
            self.selection.invalidate();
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
            let colors = palette(ctx);
            egui::TopBottomPanel::bottom("status")
                .exact_height(26.)
                .frame(
                    egui::Frame::new()
                        .fill(colors.panel)
                        .inner_margin(egui::Margin::symmetric(14, 4)),
                )
                .show(ctx, |ui| {
                    let (scale, suffix) = self.scale(scene);
                    let spans = [0, 1, 2]
                        .map(|i| f64::from(scene.bounds[1][i] - scene.bounds[0][i]) * scale);
                    self.notice = self.notice.take().filter(|(_, until)| *until > std::time::Instant::now());
                    let dimensions = if let Some((notice, until)) = &self.notice {
                        ctx.request_repaint_after((*until - std::time::Instant::now()).min(std::time::Duration::from_secs(1)));
                        notice.clone()
                    } else if let Some([w, h]) = scene.raster_size {
                        format!("Saved image · {w} × {h} px")
                    } else {
                        format!("{:.2} × {:.2} × {:.2} {suffix}", spans[0], spans[1], spans[2])
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(dimensions)
                            .size(11.)
                            .color(colors.muted),
                        );
                    });
                });
            if self.page == Some(Page::Properties) { self.properties.overlay(ctx, scene, camera, size); }
            if self.measure || self.hovered.is_some() {
                let painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Background,
                    egui::Id::new("measurement"),
                )).with_clip_rect(ctx.available_rect());
                let ppp = ctx.pixels_per_point();
                let mut highlights = Vec::new();
                if self.measure {
                    if self.edge_result() {
                        for (i, f) in self.selected_edges.iter().enumerate() {
                            highlights.push((
                                f,
                                if i == 0 {
                                    colors.accent
                                } else {
                                    colors.second
                                },
                            ));
                        }
                    } else if let Some(feature) = &self.selected {
                        highlights.push((feature, colors.accent));
                    }
                }
                if let Some(hovered) = &self.hovered {
                    if !highlights.iter().any(|(f, _)| **f == *hovered) {
                        highlights.push((hovered, colors.warning));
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
                    .filter(|_| self.measure && self.edge_result())
                {
                    if let (Some(a), Some(b)) = (
                        camera.project(pair.a.map(|v| v as f32), scene, size),
                        camera.project(pair.b.map(|v| v as f32), scene, size),
                    ) {
                        let a = egui::pos2(a[0] / ppp, a[1] / ppp);
                        let b = egui::pos2(b[0] / ppp, b[1] / ppp);
                        painter.line_segment(
                            [a, b],
                            egui::Stroke::new(1.5, colors.gap),
                        );
                        for p in [a, b] {
                            painter.circle_filled(p, 3., colors.panel);
                            painter.circle_stroke(
                                p,
                                3.,
                                egui::Stroke::new(1.5, colors.gap),
                            );
                        }
                    }
                }
                let anchors = self.first_face.map(|h| [h.point]);
                let endpoints: &[[f32; 3]] = if let Some(r) = &self.face_result { &r.ends }
                    else if let Some(a) = &anchors { a } else { &self.points };
                let points: Vec<_> = endpoints
                    .iter()
                    .filter(|_| self.measure)
                    .map(|&p| {
                        camera
                            .project(p, scene, size)
                            .map(|p| egui::pos2(p[0] / ppp, p[1] / ppp))
                    })
                    .collect();
                for pair in points.windows(2) {
                    if let [Some(a), Some(b)] = pair {
                        painter.line_segment([*a, *b], egui::Stroke::new(2., colors.accent));
                    }
                }
                for (i, p) in points.iter().enumerate() {
                    if let Some(p) = p {
                        painter.circle_filled(*p, 5., colors.panel);
                        painter.circle_stroke(*p, 5., egui::Stroke::new(2., colors.accent));
                        let label = *p + Vec2::new(12., -12.);
                        painter.circle_filled(label, 8., colors.panel);
                        painter.text(label, egui::Align2::CENTER_CENTER, ["A", "B", "C"][i],
                            egui::FontId::proportional(11.), colors.ink);
                    }
                }
            }
            let (scale, suffix) = self.scale(scene);
            if self.analyzing() && camera.explode == 0. {
                self.analysis.overlay(ctx,scene,camera,size,scale,suffix);
            }
            self.history.overlay(ctx, scene, camera, size, scale, suffix, self.measure);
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
        super::theme::apply(&ctx, false);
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
        ui.tools.preferences.store = super::settings::Store::load();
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
        let before = (camera.edges, camera.orthographic, self.tools.snap, self.tools.inches);
        let ctx = self.ctx.clone();
        let mut changed = false;
        let output = ctx.run(raw, |ctx| {
            changed |= self.tools.show(ctx, scene, camera, size, name, &self.activity);
            if self.tools.updates_open {
                let mut updates_open = true;
                egui::Window::new("Updates")
                    .open(&mut updates_open)
                    .frame(tool_frame(ctx))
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
                                .color(palette(ctx).muted),
                        );
                    });
                self.tools.updates_open = updates_open;
            }
        });
        let after = (camera.edges, camera.orthographic, self.tools.snap, self.tools.inches);
        if window.is_some() && before != after {
            self.tools.preferences.store.update(|p| {
                if before.0 != after.0 { p.edges = after.0; }
                if before.1 != after.1 { p.orthographic = after.1; }
                if before.2 != after.2 { p.snap = after.2; }
                if before.3 != after.3 { p.inches = after.3; }
            });
        }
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
    fn switching_inspector_pages_keeps_the_cut_and_camera_stable() {
        let scene = sample_scene(Some(0.001));
        let ctx = egui::Context::default();
        let mut tools = Tools::default();
        let mut camera = Camera::default();
        camera.zoom = 1.7;
        camera.pan = [3., -4., 2.];
        let project = |c: &Camera| [scene.center, scene.bounds[0], scene.bounds[1]].map(|p| c.project(p, &scene, [1200,800]));
        let original = project(&camera);
        let mut show = |page| {
            tools.toggle_page(page);
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.,800.))),
                ..Default::default()
            }, |ctx| { tools.show(ctx, Some(&scene), &mut camera, [1200,800], "test", &Activity::Idle); });
            assert_eq!(project(&camera), original);
            camera.clip
        };
        let cut = show(Page::Section);
        assert_ne!(cut, [0.; 4]);
        for page in [Page::Measure, Page::Notes, Page::Settings, Page::Info, Page::Controls, Page::Controls] {
            assert_eq!(show(page), cut);
        }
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
