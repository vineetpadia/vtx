use super::{
    camera::Camera,
    toolbar_icons as icons,
    edges,
    features::{Feature, Index},
    model::Scene,
    theme::palette,
    symbols::Icon,
    ui_gpu::Painter,
};
use egui::{Color32, RichText, Vec2};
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
enum Page {
    Parts,
    Explode,
    Measure,
    Properties,
    Analyze,
    Section,
    Notes,
    Views,
    Settings,
    Info,
    Controls,
}
impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Parts => "Parts",
            Self::Explode => "Explode",
            Self::Measure => "Measure",
            Self::Section => "Section",
            Self::Notes => "Annotations",
            Self::Info => "Model info",
            Self::Views => "Saved views",
            Self::Controls => "Controls",
            Self::Settings => "Settings",
            Self::Properties => "Properties",
            Self::Analyze => "Analyze",
        }
    }

    fn tabs(self, mesh: bool) -> &'static [Page] {
        match self {
            Self::Parts | Self::Explode => &[Self::Parts, Self::Explode],
            Self::Analyze | Self::Properties if mesh => &[Self::Analyze, Self::Properties],
            _ => &[],
        }
    }
}

const TOOL: Vec2 = Vec2::new(36., 32.);

fn divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(13., TOOL.y), egui::Sense::hover());
    let stroke = egui::Stroke::new(1., palette(ui.ctx()).border);
    ui.painter().vline(rect.center().x, rect.center().y - 10.0..=rect.center().y + 10., stroke);
}

fn tool_id(name: &str) -> egui::Id {
    egui::Id::new(("toolbar", name))
}

/// A symbol button: its name is the tooltip and accessible label.
fn tool_button(ui: &mut egui::Ui, glyph: &icons::Glyph, name: &str, hint: &str, selected: bool) -> egui::Response {
    let (_, rect) = ui.allocate_space(TOOL);
    let response = ui.interact(rect, tool_id(name), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, name));
    let colors = palette(ui.ctx());
    let hot = response.hovered() || response.has_focus();
    if selected || hot {
        let fill = if selected { ui.visuals().selection.bg_fill } else { ui.visuals().widgets.hovered.bg_fill };
        ui.painter().rect_filled(rect, 7., fill);
    }
    let color = if selected { colors.accent } else { colors.ink };
    let color = if ui.is_enabled() { color } else { color.gamma_multiply(0.4) };
    // 20 points across the 24-unit grid.
    let scale = 20. / 24.;
    let at = |p: &[f32; 2]| rect.center() + Vec2::new(p[0] - 12., p[1] - 12.) * scale;
    for fill in glyph.fills {
        // Repeating the first point would upset the fill's edge smoothing.
        let points = fill[..fill.len() - 1].iter().map(at).collect();
        ui.painter().add(egui::Shape::convex_polygon(points, color.gamma_multiply(0.28), egui::Stroke::NONE));
    }
    let pen = egui::Stroke::new(1.5, color);
    for line in glyph.lines {
        ui.painter().add(egui::Shape::line(line.iter().map(at).collect(), pen));
    }
    response.on_hover_text(hint).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(super) fn close_button(ui: &mut egui::Ui) -> egui::Response {
    Icon::Remove.response(ui, "Close tab · Ctrl+W", false, 22.)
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
    pub export_target: Option<super::export::Request>,
    pub file_action: Option<super::file_review::Action>,
    pub preferences: super::preferences::Panel,
    pub feature_cache: super::features::Cache,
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
    focus_mode: bool,
    last_tools: [bool; 4],
    pub updates_open: bool,
    /// How this file stands before anyone chooses otherwise.
    pub default_base: nalgebra_glm::Quat,
    /// The model has parts to select.
    pub assembly: bool,
    summary: Option<(usize, Summary)>,
    /// What the last plain clicks found, shown on a card.
    pub inspect: super::inspect::Inspect,
    /// Four views replace the canvas; single-view overlays are off.
    pub quad: bool,
    pub quad_action: Option<QuadAction>,
    /// The uncovered canvas in points, once the panels are laid out.
    pub canvas: egui::Rect,
}
/// What the card says about the selected part, in model units.
struct Summary {
    name: String,
    parent: String,
    size: [f64; 3],
    copies: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuadAction {
    Toggle,
    /// Continue in one pane, at full size.
    Open(usize),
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
            export_target: None,
            file_action: None,
            preferences: Default::default(),
            feature_cache: Default::default(),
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
            focus_mode: false,
            last_tools: [false; 4],
            updates_open: false,
            default_base: super::axes::y_up(),
            assembly: false,
            summary: None,
            inspect: Default::default(),
            quad: false,
            quad_action: None,
            canvas: egui::Rect::NOTHING,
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
            if !active[i] && (self.page == Some(page)
                || (page == Page::Parts && self.page == Some(Page::Explode)))
            {
                self.page = None;
            }
        }
        self.last_tools = active;
    }

    pub(super) fn inspect_surface(&self) -> bool {
        // With no tool open, a click in an assembly asks "what is this part?".
        // A single body has no parts to tell apart, so its edges stay clickable.
        self.page.map_or(self.assembly && !self.measure, |p| p != Page::Measure)
            && !self.markup.placing && !self.section_pick
    }

    fn toggle_page(&mut self, page: Page) {
        let open = self.page != Some(page);
        self.page = open.then_some(page);
        self.markup.placing = false;
        self.section_pick = false;
        self.cancel_pending();
        self.parts_open = matches!(page, Page::Parts | Page::Explode) && open;
        self.measure = page == Page::Measure && open;
        self.edge_discovery = false;
        self.hovered = None;
        match page {
            Page::Measure => {
                if open { self.inspect.clear(); }
                if open && self.mode == Mode::Edge && self.selected.is_none() { self.mode = Mode::Smart; }
                self.message.clear();
            }
            Page::Section => self.section = open,
            Page::Notes => self.markup.open = open,
            _ => (),
        }
        self.last_tools = self.active_tools();
    }

    /// Only hide the UI. Keep the inspector, review draft, picks and camera intact.
    pub fn toggle_focus(&mut self) {
        self.focus_mode = !self.focus_mode;
    }

    pub fn focused(&self) -> bool {
        self.focus_mode
    }

    pub fn open_views(&mut self) { self.toggle_page(Page::Views); }
    pub fn open_settings(&mut self) { self.page = Some(Page::Settings); }
    pub fn open_properties(&mut self) { self.toggle_page(Page::Properties); }
    pub fn open_analysis(&mut self) { self.toggle_page(Page::Analyze); }
    /// Open the page that explains the import warnings; never toggle it shut.
    fn show_warnings(&mut self, mesh: bool) {
        let page = if mesh { Page::Analyze } else { Page::Info };
        if mesh { self.analysis.show_health(); }
        if self.page != Some(page) { self.toggle_page(page); }
    }
    pub fn analysis_open(&self) -> bool {
        self.page == Some(Page::Analyze) && self.bar.compare.is_none()
    }
    pub fn analyzing(&self) -> bool { !self.focused() && self.analysis_open() }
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
    pub fn release_inactive(&mut self, renderer: &super::render::Renderer) {
        self.analysis.suspend(renderer);
        self.properties.release_inactive();
        self.screen_edges = None;
        self.hovered = None;
        self.indexing = false;
        self.selection.dismiss();
        self.cancel_pending();
        // Release derived paths on large idle documents unless they back a
        // live selection (including source-geometry attribution).
        if self.selected.is_none() && self.index.as_ref().is_some_and(|i| i.features.len() > 4096) {
            self.index = None;
            self.edge_discovery = false;
            self.feature_cache = Default::default();
        }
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
                let title = ui.label("Source units");
                egui::ComboBox::from_id_salt("source-units")
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        for (value, label) in OPTIONS {
                            ui.selectable_value(&mut self.source_units, value, label);
                        }
                    })
                    .response
                    .labelled_by(title.id);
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
    #[cfg(any(test, not(feature = "packaged-desktop")))]
    pub fn source_label(&self) -> Option<&'static str> {
        self.reading().map(|r| r.source)
    }

    fn readout(&self, scene: &Scene) -> Option<(measurement::Reading, String)> {
        if scene.raster_size.is_some() {
            return None;
        }
        let (scale, suffix) = self.scale(scene);
        let reading = self.reading()?;
        let text = reading.value.display(scale, suffix);
        let text = if self.mode == Mode::Diameter { format!("Ø {text}") } else { text };
        Some((reading, text))
    }

    #[cfg(any(test, not(feature = "packaged-desktop")))]
    pub fn result(&self, scene: &Scene) -> Option<String> {
        self.readout(scene).map(|(_, text)| text)
    }

    fn focus_button(&mut self, ui: &mut egui::Ui) {
        if ui.add(egui::Button::new("Focus mode").shortcut_text("F11"))
            .on_hover_text("Hide controls and overlays. Press F11 or Esc to return.")
            .clicked()
        {
            self.toggle_focus();
            ui.ctx().request_discard("Hide the inspector and toolbar");
            ui.ctx().request_repaint();
        }
    }

    /// Tools as symbols in the toolbar, or by name in the menu of a narrow window.
    fn model_tools(&mut self, ui: &mut egui::Ui, scene: &Scene, menu: bool) -> bool {
        let mut changed = false;
        let mesh = scene.triangles > 0;
        let assembly = scene.explosion.is_some();
        for (page, glyph, hint) in [
            (Page::Parts, &icons::PARTS, "Parts"),
            (Page::Measure, &icons::MEASURE, "Measure · M"),
            (Page::Section, &icons::SECTION, "Section · S"),
            (Page::Analyze, &icons::ANALYZE, "Analyze"),
            (Page::Properties, &icons::ANALYZE, "Properties"),
        ] {
            // Analyze leads to Properties through its tabs; models without a
            // mesh offer Properties alone.
            if (page == Page::Parts && !assembly) || (page == Page::Analyze && !mesh)
                || (page == Page::Properties && mesh && !menu)
            {
                continue;
            }
            let active = self.page == Some(page)
                || (page == Page::Parts && self.page == Some(Page::Explode))
                || (!menu && page == Page::Analyze && self.page == Some(Page::Properties));
            let clicked = if menu {
                ui.selectable_label(active, page.title()).clicked()
            } else {
                tool_button(ui, glyph, page.title(), hint, active).clicked()
            };
            if clicked {
                self.toggle_page(page);
                changed |= page == Page::Section;
                if menu {
                    ui.close();
                }
            }
        }
        changed
    }

    fn inspector_header(&mut self, ui: &mut egui::Ui, page: Page, mesh: bool) {
        ui.horizontal(|ui| {
            let tabs = page.tabs(mesh);
            if tabs.is_empty() {
                ui.label(RichText::new(page.title()).strong().size(15.));
            }
            for &tab in tabs {
                if ui.selectable_label(page == tab, tab.title()).clicked() && page != tab {
                    self.toggle_page(tab);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if Icon::Remove.button(ui, "Close panel") {
                    self.toggle_page(page);
                }
                if page == Page::Settings && ui.button("Controls").clicked() {
                    self.toggle_page(Page::Controls);
                }
            });
        });
        ui.separator();
        ui.add_space(4.);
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
        if self.focused() {
            // Hidden text edits and menus must not consume the exit shortcut.
            ctx.memory_mut(|memory| memory.stop_text_input());
            egui::Popup::close_all(ctx);
            self.selection.dismiss();
        }
        if self.bar.compare.is_some() {
            if !self.focused() {
                self.bar.comparison(ctx);
            }
            return false;
        }
        self.assembly = scene.is_some_and(|s| s.explosion.is_some());
        if !self.assembly {
            self.parts_open = false;
        }
        self.sync_page();
        self.refresh_reading(camera);
        self.pixels_per_point = ctx.pixels_per_point();
        let old_explode = camera.explode;
        let old_explode_layout = camera.legacy_explode;
        self.dragging_explode = false;
        if !self.focused() {
            changed |= self.workspace(ctx, scene, camera, size, name, activity);
        }
        // Selection shortcuts (fit, hide, etc.) still work without the popup.
        if let Some(scene) = scene.filter(|s| s.raster_size.is_none()) {
            let (redraw, plane) = self.selection.run(ctx, scene, camera, super::camera::aspect(size));
            changed |= redraw;
            if let Some(change) = self.selection.orient.take() {
                camera.base = super::axes::apply(change, &camera.base, &camera.rotation, self.default_base);
                camera.rotation = camera.view("Isometric").unwrap();
                self.frame(scene, camera, size);
                changed = true;
                ctx.request_repaint();
            }
            if let Some(plane) = plane {
                self.cancel_pending();
                self.apply_plane(plane, scene, camera);
                ctx.request_repaint();
            }
        }
        let changed = self.finish_view(ctx, scene, camera, size, old_explode, old_explode_layout, changed);
        self.canvas = ctx.available_rect();
        if let Some(scene) = scene.filter(|_| !self.focused()) {
            self.inspect.follow(scene.parts_review.state().selected());
            if self.card_allowed() {
                if !self.quad { self.paint_inspected(ctx, scene, camera, size); }
                self.card(ctx, scene);
            }
        }
        if self.quad && !self.focused() {
            self.pane_labels(ctx);
        }
        changed
    }

    /// Fit the model into the canvas an open panel leaves uncovered.
    pub fn frame(&self, scene: &Scene, camera: &mut Camera, size: [u32; 2]) {
        let covered = self.page.is_some() && !self.focused() && !self.quad && self.canvas.is_positive();
        let left = if covered { (self.canvas.left() * self.pixels_per_point).max(0.) as u32 } else { 0 };
        camera.frame_beside(scene, size, left);
    }

    /// Refreshed only when the selection changes: counting copies visits every part.
    fn summarize(&mut self, scene: &Scene) -> Option<&Summary> {
        use super::parts::{base_name, copies, leaf};
        let id = scene.parts_review.state().selected()?;
        if self.summary.as_ref().is_none_or(|(old, _)| *old != id) {
            let labels = &scene.parts_review.labels;
            let path = labels.get(&id).cloned().unwrap_or_else(|| format!("Part {}", id + 1));
            let name = leaf(&path);
            let parent = path.trim_end_matches('/').strip_suffix(name).unwrap_or_default();
            let parent = parent.trim_end_matches('/').replace('/', " › ");
            let (size, copies) = copies(scene, id)?;
            self.summary = Some((id, Summary { name: base_name(name), parent, size, copies }));
        }
        self.summary.as_ref().map(|(_, summary)| summary)
    }

    /// A click asks about the model unless a tool is waiting for one.
    pub fn idle(&self) -> bool {
        !self.measure && !self.markup.placing && !(self.section && self.section_pick)
            && !(self.analyzing() && self.analysis.picking)
    }

    fn card_allowed(&self) -> bool {
        self.idle() && !matches!(self.page, Some(Page::Measure | Page::Properties | Page::Analyze))
    }

    /// Outline what was clicked and draw the dimension between two picks.
    fn paint_inspected(&self, ctx: &egui::Context, scene: &Scene, camera: &Camera, size: [u32; 2]) {
        let colors = palette(ctx);
        let painter = ctx.layer_painter(egui::LayerId::background()).with_clip_rect(self.canvas);
        let ppp = ctx.pixels_per_point();
        let place = |p: [f64; 3]| camera.project_f64(p, scene, size).map(|[x, y]| egui::pos2(x as f32 / ppp, y as f32 / ppp));
        for item in self.inspect.items() {
            for (_, ends) in edges::visible_segments(item.outline(), camera, scene, size) {
                let ends = ends.map(|p| egui::pos2(p[0] as f32 / ppp, p[1] as f32 / ppp));
                // The halo keeps the line readable over the tint of a selected part.
                painter.line_segment(ends, egui::Stroke::new(5., colors.panel));
                painter.line_segment(ends, egui::Stroke::new(2.5, colors.accent));
            }
        }
        let Some(relation) = self.inspect.relation() else { return };
        let [Some(a), Some(b)] = relation.ends.map(place) else { return };
        painter.line_segment([a, b], egui::Stroke::new(4., colors.panel));
        painter.line_segment([a, b], egui::Stroke::new(1.5, colors.ink));
        for p in [a, b] {
            painter.circle(p, 4., colors.panel, egui::Stroke::new(2., colors.ink));
        }
        let (scale, suffix) = self.scale(scene);
        let text = painter.layout_no_wrap(relation.value.display(scale, suffix), egui::FontId::proportional(14.), colors.panel);
        let normal = if a.distance(b) > 1. { (b - a).normalized().rot90() } else { egui::vec2(0., 1.) };
        let up = if normal.y > 0. { -normal } else { normal };
        let rect = egui::Rect::from_center_size(a.lerp(b, 0.5) + up * 22., text.size() + egui::vec2(16., 8.));
        painter.rect_filled(rect, 5., colors.ink);
        painter.galley(rect.min + egui::vec2(8., 4.), text, colors.panel);
    }

    fn card(&mut self, ctx: &egui::Context, scene: &Scene) {
        let Some(item) = self.inspect.items().first().cloned() else { return };
        let (scale, suffix) = self.scale(scene);
        let colors = palette(ctx);
        let relation = self.inspect.relation().cloned();
        let caveat = "From the mesh, approximate";
        let mut open_properties = false;
        let shown = egui::Area::new(egui::Id::new("inspect-card"))
            .fixed_pos(self.canvas.left_bottom() + egui::vec2(16., -16.))
            .pivot(egui::Align2::LEFT_BOTTOM)
            .movable(false)
            .fade_in(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(colors.panel)
                    .stroke(egui::Stroke::new(1., colors.border))
                    .corner_radius(10)
                    .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 18, spread: 0, color: Color32::from_black_alpha(28) })
                    .inner_margin(egui::Margin::symmetric(16, 13))
                    .show(ui, |ui| {
                        ui.set_width(244.);
                        ui.spacing_mut().item_spacing = Vec2::new(8., 5.);
                        let headline = |ui: &mut egui::Ui, label: &str, value: String| {
                            ui.label(RichText::new(label).color(colors.muted));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&value).size(25.).strong());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if Icon::Copy.button(ui, "Copy") { ui.ctx().copy_text(value.clone()); }
                                });
                            });
                        };
                        let row = |ui: &mut egui::Ui, label: &str, value: String| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(label).color(colors.muted));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(value));
                            });
                        };
                        if let Some(relation) = &relation {
                            headline(ui, relation.label, relation.value.display(scale, suffix));
                            for (label, value) in &relation.rows {
                                row(ui, label, value.display(scale, suffix));
                            }
                            if !relation.exact {
                                ui.label(RichText::new(caveat).size(12.).color(colors.muted));
                            }
                            return;
                        }
                        if let Some((name, lead, rows)) = item.facts() {
                            headline(ui, name, lead.text(scale, suffix));
                            for (label, fact) in rows {
                                row(ui, label, fact.text(scale, suffix));
                            }
                            if !item.exact() {
                                ui.label(RichText::new(caveat).size(12.).color(colors.muted));
                            }
                            ui.separator();
                        }
                        self.properties.want(scene, item.part);
                        let meters = scene.meters_per_unit.or(self.source_units);
                        let volume = self.properties.volume(item.part);
                        let (name, parent, size, copies) = match self.summarize(scene) {
                            Some(s) if item.part.is_some() => (s.name.clone(), s.parent.clone(), s.size, s.copies),
                            _ => {
                                let size = [0, 1, 2].map(|i| f64::from(scene.bounds[1][i]) - f64::from(scene.bounds[0][i]));
                                ("Whole part".to_owned(), String::new(), size, 1)
                            }
                        };
                        ui.horizontal(|ui| {
                            let title = egui::Button::new(RichText::new(name).strong().size(14.)).frame(false).truncate();
                            open_properties = ui.add(title).on_hover_text("More properties").clicked();
                        });
                        let [x, y, z] = size.map(|v| v * scale);
                        ui.label(format!("{x:.2} × {y:.2} × {z:.2} {suffix}"));
                        if let (Some(volume), Some(meters)) = (volume, meters) {
                            ui.horizontal(|ui| self.properties.mass_row(ui, volume, meters));
                        }
                        let mut place = if copies > 1 { format!("{copies} of these") } else { String::new() };
                        if !parent.is_empty() {
                            place.push_str(if place.is_empty() { "In " } else { ", this one in " });
                            place.push_str(&parent);
                        }
                        if !place.is_empty() {
                            ui.add(egui::Label::new(RichText::new(place).size(12.).color(colors.muted)).wrap());
                        }
                        if item.located() && !self.quad {
                            ui.label(RichText::new("Ctrl-click something else to measure to it").size(12.).color(colors.muted));
                        }
                    });
            });
        // It is placed by its bottom edge using the size of the last pass, so
        // lay it out again at once when its contents changed.
        let id = egui::Id::new("inspect-card-height");
        let height = shown.response.rect.height();
        if ctx.data(|d| d.get_temp::<f32>(id)).is_none_or(|old| (old - height).abs() > 0.5) {
            ctx.data_mut(|d| d.insert_temp(id, height));
            ctx.request_discard("The card changed height");
            ctx.request_repaint();
        }
        if open_properties {
            self.toggle_page(Page::Properties);
            ctx.request_repaint();
        }
    }

    fn pane_labels(&mut self, ctx: &egui::Context) {
        let ppp = ctx.pixels_per_point();
        let c = self.canvas;
        let canvas = [c.left(), c.top(), c.width(), c.height()].map(|v| (v * ppp).round().max(0.) as u32);
        for (i, [x, y, ..]) in IntoIterator::into_iter(super::quad::panes(canvas)).enumerate() {
            let name = super::quad::PANES[i];
            egui::Area::new(egui::Id::new(("view_pane", i)))
                .fixed_pos(egui::pos2(x as f32 / ppp + 8., y as f32 / ppp + 8.))
                .movable(false)
                .fade_in(false)
                .show(ctx, |ui| {
                    let label = egui::Button::new(RichText::new(name).size(13.)).fill(palette(ctx).panel);
                    if ui.add(label).on_hover_text("Open this view full size").clicked() {
                        self.quad_action = Some(QuadAction::Open(i));
                    }
                });
        }
    }

    fn workspace(
        &mut self,
        ctx: &egui::Context,
        scene: Option<&Scene>,
        camera: &mut Camera,
        size: [u32; 2],
        name: &str,
        activity: &Activity,
    ) -> bool {
        let mut changed = false;
        let available = scene.is_some();
        let colors = palette(ctx);
        let opening = activity.opening_shown(ctx);
        if !available {
            let (title, detail) = match activity {
                Activity::Idle => (
                    "Open a model".to_owned(),
                    "Drop a model or drawing here, or press Ctrl+O.".to_owned(),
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
                    ui.set_max_width(520_f32.min((ctx.screen_rect().width() - 32.).max(1.)));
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
                    let width = ui.available_width();
                    ui.set_min_height(32.);
                    ui.spacing_mut().item_spacing.x = 2.;
                    if width >= 520. {
                        ui.label(RichText::new("VTX").strong().color(colors.ink).size(14.));
                        ui.add_space(8.);
                    } else {
                        ui.spacing_mut().button_padding.x = if width < 215. { 1. } else { 5. };
                        ui.spacing_mut().item_spacing.x = if width < 215. { 1. } else { 2. };
                    }
                    let model = scene.filter(|s| s.raster_size.is_none());
                    let tiny = width < 260. && model.is_some();
                    if !tiny && tool_button(ui, &icons::OPEN, "Open", "Open · Ctrl+O", false).clicked() {
                        self.open = true;
                    }
                    if let Some(model) = model {
                        if width < 400. {
                            ui.menu_button("Tools", |ui| {
                                if tiny && ui.button("Open…").clicked() {
                                    self.open = true;
                                    ui.close();
                                }
                                ui.menu_button("Export…", |ui| super::export::menu(ui, model, &mut self.export_target));
                                changed |= self.model_tools(ui, model, true);
                            });
                        } else {
                            let export = tool_button(ui, &icons::EXPORT, "Export", "Export model", false);
                            egui::Popup::menu(&export).show(|ui| super::export::menu(ui, model, &mut self.export_target));
                            divider(ui);
                            changed |= self.model_tools(ui, model, false);
                            divider(ui);
                        }
                    }
                    if available {
                        let views = tool_button(ui, &icons::VIEWS, "Views", "Views", false);
                        egui::Popup::menu(&views).show(|ui| {
                            self.focus_button(ui);
                            let Some(scene) = model else { return };
                            for (label, key, redo, enabled) in [
                                ("Undo", "Ctrl+Z", false, self.bar.undo),
                                ("Redo", "Ctrl+Y", true, self.bar.redo),
                            ] {
                                let button = egui::Button::new(label).shortcut_text(key);
                                if ui.add_enabled(enabled, button).clicked() {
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
                            let mut reframe = false;
                            for (label, _, _) in super::camera::VIEWS {
                                if ui.button(label).clicked() {
                                    camera.rotation = camera.view(label).unwrap();
                                    reframe = true;
                                    ui.close();
                                }
                            }
                            if !scene.plan_view {
                                ui.menu_button("Orientation", |ui| {
                                    if let Some(change) = super::orientation::menu(ui, camera) {
                                        self.selection.orient = Some(change);
                                    }
                                });
                            }
                            ui.separator();
                            if !scene.plan_view {
                                let button = egui::Button::new("Four views").shortcut_text("4").selected(self.quad);
                                if ui.add(button).on_hover_text("Top, 3D, front and right together").clicked() {
                                    self.quad_action = Some(QuadAction::Toggle);
                                    ui.close();
                                }
                            }
                            reframe |= ui.checkbox(&mut camera.orthographic, "Orthographic").changed();
                            changed |= ui.checkbox(&mut camera.edges, "Edges").changed();
                            changed |= camera.style_controls(ui);
                            if ui.add(egui::Button::new("Fit view").shortcut_text("F")).clicked() {
                                reframe = true;
                                ui.close();
                            }
                            if reframe {
                                self.frame(scene, camera, size);
                                changed = true;
                            }
                        });
                    }
                    let notes = self.page == Some(Page::Notes);
                    ui.add_enabled_ui(available, |ui| {
                        if tool_button(ui, &icons::ANNOTATE, "Annotate", "Annotate", notes).clicked() {
                            self.toggle_page(Page::Notes);
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let settings = matches!(self.page, Some(Page::Settings | Page::Controls | Page::Info));
                        if tool_button(ui, &icons::SETTINGS, "Settings", "Settings", settings).clicked() {
                            self.toggle_page(Page::Settings);
                        }
                        if ui.available_width() < 60. && matches!(activity, Activity::Idle) {
                            return;
                        }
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
            let width = ctx.available_rect().width();
            let min_width = width.min(278.);
            let max_width = (width - 100.).clamp(min_width, 540.);
            egui::SidePanel::left("inspector")
                .default_width(298.)
                .width_range(min_width..=max_width)
                .resizable(true)
                .frame(tool_frame(ctx))
                .show(ctx, |ui| {
                    if ui.available_width() < 250. {
                        ui.spacing_mut().button_padding.x = 5.;
                        ui.spacing_mut().item_spacing.x = 4.;
                    }
                    self.inspector_header(ui, page, scene.is_some_and(|s| s.triangles > 0));
                    let Some(page) = self.page else { return };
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
        if let Some(scene) = scene.filter(|_| !self.quad) {
            self.markup.overlay(ctx, scene, camera, size);
        }
        if let Some(scene) = scene.filter(|s| s.raster_size.is_none() && !self.quad) {
            if self.page == Some(Page::Section) && self.section && !self.section_pick && !scene.plan_view {
                let normal = self.section_direction();
                changed |= super::gizmo::show(ctx, scene, camera, size, normal, &mut self.position, self.flip);
            }
            let before = (camera.rotation, camera.zoom, camera.pan);
            if self.preferences.store.prefs().cube {
                let change = super::orientation::show(ctx, camera, scene);
                self.selection.orient = change.or(self.selection.orient);
            }
            changed |= before != (camera.rotation, camera.zoom, camera.pan);
        }
        changed
    }

    fn inspector(
        &mut self,
        ui: &mut egui::Ui,
        page: Page,
        scene: Option<&Scene>,
        camera: &mut Camera,
        size: [u32; 2],
        name: &str,
    ) -> bool {
        let mut changed = false;
        if matches!(page, Page::Controls | Page::Info) && ui.button("Back to Settings").clicked() {
            self.open_settings();
            return false;
        }
        if page == Page::Settings {
            if self.preferences.show(ui) { return false; }
            ui.separator();
            if let Some(path) = self.recent.menu(ui) { self.recent_open = Some(path); }
            if let Some(scene) = scene {
                use super::{capture::Request, file_review::Action};
                ui.horizontal_wrapped(|ui| {
                    for (label, action) in [
                        ("Previous", Action::Previous),
                        ("Reload", Action::Reload),
                        ("Next", Action::Next),
                    ] {
                        if ui.button(label).clicked() {
                            self.file_action = Some(action);
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Copy image").on_hover_text("Ctrl+Shift+C").clicked() {
                        self.capture = Some(Request::Copy);
                    }
                    if ui.button("Save PNG…").on_hover_text("Ctrl+Shift+S").clicked() {
                        self.capture = Some(Request::Save);
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("Model info").clicked() { self.toggle_page(Page::Info); }
                    if ui.button("Reset view").clicked() {
                        camera.fit(scene, super::camera::aspect(size));
                        changed = true;
                    }
                });
            }
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("VTX {}", super::updates::VERSION));
                if ui.button("Check for updates").clicked() { self.updates_open = true; }
            });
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
        if let Some(scene) = scene.filter(|_| page == Page::Measure) {
            self.measurement_panel(ui, scene);
        }
        if let Some(scene) = scene.filter(|_| page == Page::Section) {
            changed |= self.section_panel(ui, scene, camera);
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
                self.cancel_pending();
            }
        }
        if let Some(scene) = scene.filter(|_| page == Page::Explode) {
            if let Some(explosion) = &scene.explosion {
                let label = ui.label(format!("Explode · {} components", explosion.count));
                let mut percent = camera.explode * 100.;
                ui.spacing_mut().slider_width = (ui.available_width() - 70.).max(1.);
                let slider = ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).max_decimals(0).suffix("%"))
                    .labelled_by(label.id);
                self.dragging_explode = slider.dragged();
                // A passive percent round-trip must not refit or clear a selection.
                let mut amount = if slider.changed() { percent / 100. } else { camera.explode };
                let steps = explosion.steps();
                if steps.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        for (i, name) in steps.iter().enumerate() {
                            let step = (i + 1) as f32 / steps.len() as f32;
                            let active = (camera.explode - step).abs() < 1e-4;
                            if ui.selectable_label(active, *name)
                                .on_hover_text(format!("Separate the {} and fit the view", name.to_lowercase()))
                                .clicked()
                            {
                                camera.explode = step;
                                camera.legacy_explode = false;
                                amount = step;
                                self.frame(scene, camera, size);
                                changed = true;
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if ui.button("Assemble").clicked() { amount = 0.; }
                    if ui.button("Fit").clicked() {
                        self.frame(scene, camera, size);
                        changed = true;
                    }
                });
                if camera.explode != amount {
                    // Hold the scale: zooming out here makes the parts seem to shrink.
                    camera.explode = amount;
                    camera.legacy_explode = false;
                }
            }
        }
        if page == Page::Controls {
            ui.add_enabled_ui(scene.is_some(), |ui| self.focus_button(ui));
            ui.label("F11 or Esc returns to the inspector.");
            ui.separator();
            ui.strong("Navigation");
            ui.label("Middle drag — rotate\n\
                      Ctrl + middle drag — pan\n\
                      Shift + middle drag — zoom\n\
                      Alt + middle drag — roll\n\
                      Scroll — zoom");
            ui.label("F — fit selection or model\nR — reset view  ·  4 — four views\nE — edges  ·  B — background");
            ui.strong("Inspect");
            ui.label("Click — size and part details\n\
                      Ctrl + click another — distance or angle\n\
                      Right click — part and face actions\n\
                      H — hide  ·  Shift+H — show all\n\
                      I — isolate or show model info\n\
                      T — transparency\n\
                      N — normal to picked face");
            ui.label("M — measure  ·  S — section\nEsc — clear selection and cut");
            ui.strong("Files and views");
            ui.label("Ctrl+O — open  ·  Ctrl+R — reload\n\
                      Ctrl+Shift+R — toggle auto-reload\n\
                      Alt+Left / Right — previous / next file\n\
                      Ctrl+Shift+C — copy view\n\
                      Ctrl+Shift+S — save PNG");
            ui.label("Ctrl+Z / Ctrl+Y — undo / redo\n\
                      Ctrl+Tab — next tab\n\
                      Ctrl+Shift+Tab — previous tab\n\
                      Ctrl+W — close tab");
        }
        if let Some(scene) = scene.filter(|_| page == Page::Info) {
            ui.label(RichText::new(name).strong());
            if let Some([w,h]) = scene.raster_size {
                ui.label(format!("Saved image · {w} × {h} px"));
            } else {
                ui.label(format!("{} triangles\n{} segments\n{} points", scene.triangles, scene.lines, scene.points));
                ui.label(if scene.meters_per_unit.is_some() { "Source units recognized" } else { "Source units unspecified" });
            }
            for detail in &scene.diagnostics {
                ui.separator();
                ui.label(detail);
            }
        }
        changed
    }

    fn section_panel(&mut self, ui: &mut egui::Ui, scene: &Scene, camera: &mut Camera) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            for (i, label) in ["X", "Y", "Z"].iter().enumerate() {
                let active = self.section_normal.is_none() && self.axis == i;
                if ui.selectable_label(active, *label).clicked() {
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
        let slider = section_slider(ui, &mut self.position);
        changed |= slider.changed();
        let [min, max] = super::section::projection_bounds(scene, camera, self.section_direction());
        let span = max - min;
        let (unit, suffix) = self.scale(scene);
        let mut offset = f64::from(min + self.position * span) * unit;
        ui.horizontal(|ui| {
            let label = ui.label("Position");
            slider.labelled_by(label.id);
            let input = section_offset(ui, &mut offset, suffix).labelled_by(label.id);
            if input.changed() && span > 0. {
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
        if !self.section_pick && !scene.plan_view {
            ui.small("Drag the handle. Shift for fine motion, double-click to center.");
        }
        if ui.selectable_label(self.section_pick, "Pick face to place cut").clicked() {
            self.cancel_pending();
            self.section_pick = !self.section_pick;
            self.message.clear();
            self.measure = false;
            self.edge_discovery = false;
            self.hovered = None;
            self.markup.placing = false;
            changed = true;
        }
        if self.section_pick {
            if self.pending {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading selected face…");
                });
            } else if self.message.is_empty() {
                ui.label("Click a face to align the cut.");
            } else {
                ui.label(&self.message);
            }
        } else if self.section_normal.is_some() {
            ui.label("Cut parallel to selected face");
        }
        if ui.button("Look at cut").clicked() {
            camera.look_at_plane(self.section_direction(), self.flip);
            changed = true;
        }
        changed |= camera.section_controls(ui, scene);
        changed
    }

    fn measurement_panel(&mut self, ui: &mut egui::Ui, scene: &Scene) {
        let colors = palette(ui.ctx());
        let has_faces = !scene.plan_view && scene.triangles > 0;
        if !has_faces && matches!(self.mode, Mode::Smart | Mode::Faces | Mode::PointFace) {
            self.mode = Mode::Edge;
        }
        let old = self.mode;
        super::symbols::modes(ui, &mut self.mode, has_faces);
        if old != self.mode {
            self.clear();
        }
        let hint = match self.mode {
            Mode::Smart | Mode::Edge if self.selected.is_some() => "Ctrl-click another edge to compare.",
            Mode::Smart | Mode::Faces if self.first_face.is_some() => "Pick a second face for separation or angle.",
            Mode::Smart => "Pick an edge or two faces.",
            Mode::Faces => "Pick two faces for separation or angle.",
            Mode::PointFace if self.first_face.is_some() => "Pick the target face.",
            Mode::PointFace => "Pick a point, then a face for perpendicular distance.",
            Mode::Distance => "Pick two points on the model.",
            Mode::Angle => "Pick three points. The middle point is the vertex.",
            Mode::Diameter => "Pick a circular rim or cylindrical wall.",
            Mode::Edge => "Pick an edge. Ctrl-click another to compare.",
        };
        ui.label(RichText::new(hint).color(colors.muted).size(12.));
        if matches!(self.mode, Mode::Distance | Mode::Angle) {
            ui.checkbox(&mut self.snap, "Snap to endpoints and centers");
        }
        self.unit_controls(ui, scene);
        let (scale, suffix) = self.scale(scene);
        if scene.meters_per_unit.is_none() && self.source_units.is_none() {
            ui.label(RichText::new("Choose source units to read mm or inches.").size(11.).color(colors.warning));
        }
        if let Some((area, perimeter)) = self.face_metrics {
            ui.label("First face · analytic STEP trims");
            ui.label(format!("Area   {:.3} {suffix}²", area * scale * scale));
            ui.label(format!("Perimeter   {:.3} {suffix}", perimeter * scale));
        }
        if let Some((reading, result)) = self.readout(scene) {
            ui.separator();
            ui.label(reading.label);
            ui.label(RichText::new(&result).size(28.).strong().color(colors.ink));
            if self.mode == Mode::Diameter || self.edge_result() {
                self.feature_details(ui, scale, suffix);
            } else if self.mode == Mode::Distance {
                let [a, b] = reading.ends;
                let [x, y, z] = [0, 1, 2].map(|i| (f64::from(b[i]) - f64::from(a[i])) * scale);
                ui.small(format!("ΔX  {x:.3}     ΔY  {y:.3}     ΔZ  {z:.3} {suffix}"));
            }
            ui.horizontal(|ui| {
                if Icon::Copy.button(ui, "Copy measurement") {
                    let mut text = format!("{}: {result}", reading.label);
                    if let Some(pair) = &self.pair {
                        for (i, edge) in self.selected_edges.iter().enumerate() {
                            text.push_str(&format!("; edge {}: {:.3} {suffix}", i + 1, edge.length() * scale));
                        }
                        if let Some(angle) = pair.angle {
                            text.push_str(&format!("; acute angle: {angle:.2}°"));
                        }
                        if let Some(gap) = self.center_distance() {
                            text.push_str(&format!("; center distance: {:.3} {suffix}", gap * scale));
                        }
                    }
                    if let Some(c) = self.selected.as_ref().and_then(Feature::circle) {
                        text.push_str(&format!("; R {:.3} {suffix}", c.radius * scale));
                    }
                    text.push_str("; ");
                    text.push_str(reading.source);
                    ui.ctx().copy_text(text);
                }
                if Icon::Clear.button(ui, "Clear current measurement") {
                    self.clear();
                }
            });
            ui.label(RichText::new(reading.source).size(11.).color(colors.muted));
        } else if !self.points.is_empty() || self.first_face.is_some() {
            ui.horizontal(|ui| {
                if !self.points.is_empty() {
                    let total = if self.mode == Mode::Distance { 2 } else { 3 };
                    ui.label(format!("{} / {total} points", self.points.len()));
                }
                if Icon::Clear.button(ui, "Clear selection") {
                    self.clear();
                }
            });
        }
        // Reserve the status row, but don't announce work lasting only a frame or two.
        let status = if self.indexing || self.pending {
            let elapsed = self.busy_since.get_or_insert_with(std::time::Instant::now).elapsed();
            if elapsed < BUSY_NOTICE {
                ui.ctx().request_repaint_after(BUSY_NOTICE - elapsed);
                ""
            } else if self.indexing {
                "Finding edges…"
            } else {
                "Reading surface…"
            }
        } else {
            self.busy_since = None;
            self.message.as_str()
        };
        ui.label(if status.is_empty() { " " } else { status });
        if self.history.show(ui, scale, suffix) {
            self.save_pins();
        }
    }

    fn center_distance(&self) -> Option<f64> {
        let [a, b] = self.selected_edges.as_slice() else { return None };
        Some(super::vec3::length(super::vec3::sub(a.circle()?.center, b.circle()?.center)))
    }

    fn feature_details(&mut self, ui: &mut egui::Ui, scale: f64, suffix: &str) {
        if let Some(pair) = &self.pair {
            let colors = palette(ui.ctx());
            let mut remove = None;
            for (i, edge) in self.selected_edges.iter().enumerate() {
                ui.horizontal(|ui| {
                    let color = if i == 0 { colors.accent } else { colors.second };
                    ui.colored_label(color, format!("Edge {} · {:.3} {suffix}", i + 1, edge.length() * scale));
                    if Icon::Remove.button(ui, &format!("Remove edge {}", i + 1)) {
                        remove = Some(edge.clone());
                    }
                });
            }
            if let Some(angle) = pair.angle {
                ui.label(format!("Acute angle  {angle:.2}°"));
            }
            if let Some(gap) = self.center_distance() {
                ui.label(format!("Center distance  {:.3} {suffix}", gap * scale));
            }
            let total = self.selected_edges.iter().map(Feature::length).sum::<f64>();
            ui.label(format!("Total edge length  {:.3} {suffix}", total * scale));
            if let Some(edge) = remove {
                self.select_edge(Some(edge), true);
            }
        } else if let Some(feature) = &self.selected {
            if let Some(c) = feature.circle() {
                if self.edge_result() {
                    ui.label(format!("Diameter  {:.3} {suffix}", c.radius * 2. * scale));
                }
                ui.label(format!("Radius  {:.3} {suffix}", c.radius * scale));
                if let Feature::Cylinder { height, .. } = feature {
                    let [x, y, z] = c.normal();
                    ui.label(format!("Axial span   {:.3} {suffix}", height.abs() * scale));
                    ui.label(format!("Axis   {x:.3}, {y:.3}, {z:.3}"));
                    ui.label("Cylindrical wall");
                } else if c.sweep.abs() > std::f64::consts::TAU - 0.02 {
                    ui.label("Circular edge");
                } else {
                    ui.label("Circular arc");
                }
            } else if matches!(feature, Feature::Line { .. }) {
                ui.label("Straight edge");
            } else {
                ui.label("Curved edge");
            }
        }
    }

    fn finish_view(
        &mut self,
        ctx: &egui::Context,
        scene: Option<&Scene>,
        camera: &mut Camera,
        size: [u32; 2],
        old_explode: f32,
        old_explode_layout: bool,
        mut changed: bool,
    ) -> bool {
        if old_explode != camera.explode || old_explode_layout != camera.legacy_explode {
            self.selection.invalidate();
            self.inspect.forget_places();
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
        if self.focused() {
            return changed;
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
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if scene.issues > 0 {
                            let text = format!("⚠ {} import warning{}", scene.issues, if scene.issues == 1 { "" } else { "s" });
                            let button = egui::Button::new(RichText::new(text).size(12.).color(colors.warning))
                                .frame(false);
                            if ui.add(button).on_hover_text("Some geometry may be missing. Click for details.").clicked() {
                                self.show_warnings(scene.triangles > 0);
                                ctx.request_repaint();
                            }
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(dimensions).size(12.).color(colors.muted)).truncate());
                        });
                    });
                });
            if self.quad { return changed; }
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
                self.analysis.overlay(ctx, scene, camera, size, scale, suffix);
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
        mut pcb: Option<&mut super::pcb::Document>,
        camera: &mut Camera,
        size: [u32; 2],
        name: &str,
    ) -> Frame {
        if scene.is_some_and(|s| s.raster_size.is_some()) {
            self.tools.measure = false;
            self.tools.section = false;
            self.tools.edge_discovery = false;
            self.tools.clear();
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
            if let Some(board) = pcb.as_deref_mut() {
                self.tools.bar.strip(ctx);
                if let Some(file) = self.activity.opening_shown(ctx) {
                    egui::TopBottomPanel::top("pcb.loading").show(ctx, |ui| {
                        ui.label(format!("Opening {file}…"));
                    });
                } else if let Activity::Failed { name, message } = &self.activity {
                    egui::TopBottomPanel::top("pcb.failed").show(ctx, |ui| {
                        ui.colored_label(palette(ctx).warning, format!("Couldn’t open {name}: {message}"));
                    });
                }
                self.tools.canvas = board.show(ctx, size);
                self.tools.open |= std::mem::take(&mut board.view.open);
                return;
            }
            changed |= self.tools.show(ctx, scene, camera, size, name, &self.activity);
            if self.tools.updates_open && !self.tools.focused() {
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
                assert!((value - before_release).abs() < 0.000002, "release jumped: widget {}", kind);
                delta
            };
            let normal = drag(egui::Modifiers::NONE);
            let fine = drag(egui::Modifiers::SHIFT);
            assert!(fine > 0., "fine drag must actually move widget {}", kind);
            assert!((normal / fine - 10.).abs() < 0.02, "widget {}: normal={}, fine={}", kind, normal, fine);
            let combined = drag(egui::Modifiers { shift: true, ctrl: true, ..Default::default() });
            assert!((normal / combined - 10.).abs() < 0.02,
                "Shift must remain fine with Ctrl held: widget {}", kind);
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
    use nalgebra_glm as glm;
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
    fn ui_frame(
        ctx: &egui::Context,
        tools: &mut Tools,
        scene: &Scene,
        camera: &mut Camera,
        width: u32,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, egui::Rect) {
        let mut canvas = egui::Rect::NOTHING;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, 700.))),
            events,
            ..Default::default()
        };
        let output = ctx.run(raw, |ctx| {
            tools.show(ctx, Some(scene), camera, [width, 700], "test.step", &Activity::Idle);
            canvas = ctx.available_rect();
        });
        (output, canvas)
    }

    #[test]
    fn toolbar_stays_on_screen_and_settings_opens_at_every_width() {
        for (width, dark) in [(260, true), (320, false), (440, true), (600, false), (1200, true)] {
            let ctx = egui::Context::default();
            super::super::theme::apply(&ctx, dark);
            let scene = sample_scene(Some(0.001));
            let mut camera = Camera::default();
            let mut tools = Tools::default();
            let mut run = |events| ui_frame(&ctx, &mut tools, &scene, &mut camera, width, events).0;
            run(vec![]);
            run(vec![]);
            let button = |name: &str| ctx.read_response(tool_id(name)).map(|r| r.rect);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, 48.));
            for name in ["Open", "Measure", "Section", "Analyze", "Views", "Annotate", "Settings"] {
                let tool = matches!(name, "Measure" | "Section" | "Analyze");
                let present = !(tool && width < 420) && !(name == "Open" && width < 280);
                assert_eq!(button(name).is_some(), present, "{name} at {width}");
                assert!(button(name).is_none_or(|r| screen.contains_rect(r)), "{name} at {width}: {:?}", button(name));
            }
            let pos = button("Settings").unwrap().center();
            run(vec![egui::Event::PointerMoved(pos), section_pointer(pos, true, egui::Modifiers::NONE)]);
            run(vec![section_pointer(pos, false, egui::Modifiers::NONE)]);
            assert_eq!(tools.page, Some(Page::Settings), "{width}");
        }
    }

    #[test]
    fn resizing_the_shared_inspector_does_not_reframe_the_model() {
        let ctx = egui::Context::default();
        let scene = sample_scene(Some(0.001));
        let mut camera = Camera::default();
        let mut tools = Tools::default();
        tools.toggle_page(Page::Section);
        let project = |c: &Camera| c.project(scene.bounds[1], &scene, [1200, 700]);
        let initial = project(&camera);
        let mut show = |events| ui_frame(&ctx, &mut tools, &scene, &mut camera, 1200, events).1;
        let start = show(vec![]).left_center();
        let end = start + egui::vec2(110., 0.);
        show(vec![egui::Event::PointerMoved(start), section_pointer(start, true, egui::Modifiers::NONE)]);
        show(vec![egui::Event::PointerMoved(end)]);
        show(vec![section_pointer(end, false, egui::Modifiers::NONE)]);
        let resized = show(vec![]).left();
        assert!(resized > start.x + 90.);
        tools.toggle_page(Page::Notes);
        let (_, canvas) = ui_frame(&ctx, &mut tools, &scene, &mut camera, 1200, vec![]);
        assert_eq!(canvas.left(), resized);
        assert_eq!(project(&camera), initial);
    }

    #[test]
    fn focus_hides_ui_and_preserves_cut_selection_and_draft() {
        let ctx = egui::Context::default();
        let scene = sample_scene(Some(0.001));
        let mut camera = Camera::default();
        let mut tools = Tools::default();
        tools.toggle_page(Page::Section);
        tools.select_edge(Some(Feature::Line { a: [0.; 3], b: [20.; 3] }), false);
        tools.toggle_page(Page::Notes);
        tools.markup.placing = true;
        tools.markup.picked(Some([25.; 3]), &camera, &scene);
        let mut draft = serde_json::to_value(tools.markup.hot_notes()).unwrap();
        draft["draft"]["text"] = serde_json::json!("In progress");
        tools.markup.restore_hot_notes(serde_json::from_value(draft.clone()).unwrap(), &scene);
        let (_, before) = ui_frame(&ctx, &mut tools, &scene, &mut camera, 900, vec![]);
        let clip = camera.clip;
        let selection = tools.selected.clone();
        tools.toggle_focus();
        assert!(tools.focused());
        let (output, canvas) = ui_frame(&ctx, &mut tools, &scene, &mut camera, 900, vec![]);
        assert!(ctx.tessellate(output.shapes, output.pixels_per_point).is_empty());
        assert_eq!(canvas.size(), egui::vec2(900., 700.));
        tools.toggle_focus();
        let (_, restored) = ui_frame(&ctx, &mut tools, &scene, &mut camera, 900, vec![]);
        assert_eq!(restored, before);
        assert_eq!(tools.page, Some(Page::Notes));
        assert_eq!(camera.clip, clip);
        assert_eq!(tools.selected, selection);
        assert!(tools.markup.unsaved());
        assert_eq!(serde_json::to_value(tools.markup.hot_notes()).unwrap(), draft);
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
        let pos = ctx.read_response(tool_id("Measure")).expect("a Measure button").rect.center();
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
        let show = |tools: &mut Tools, camera: &mut Camera| {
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
