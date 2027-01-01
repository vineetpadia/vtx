mod analysis;
mod axes;
mod analysis_csv;
mod analysis_view;
mod clearance;
mod geometry;
mod health;
mod inspect;
mod heatmap;
mod sampling;
mod spatial;
mod step_geometry;
mod camera;
mod culling;
mod step_cache;
mod comparison;
mod report;
mod undo;
mod tabs;
#[cfg(all(test, windows))]
mod workspace_test;
mod bom;
mod dimensions;
mod symbols;
mod pin_cache;
mod properties;
mod gizmo;
mod capture;
mod cli;
mod orientation;
mod recent;
mod selection;
mod settings;
mod preferences;
mod theme;
mod toolbar_icons;
mod cad_import;
mod edges;
mod explode;
mod export;
#[cfg(windows)]
mod embedded;
mod features;
mod file_review;
mod hot;
mod model;
mod markup;
mod navigation;
mod parts;
mod pcb;
mod picking;
mod quad;
mod readback;
mod render;
mod saved_image;
mod ui;
mod section;
mod ui_gpu;
mod updates;
mod vec3;

// A surface pick must use the literal pointer pixel, never an edge-snapped
// candidate left over from measurement or automatic edge discovery.
fn edge_pick_enabled(tools: &ui::Tools) -> bool {
    (tools.mode == ui::Mode::Edge || tools.smart_edges()) && !placing_point(tools) && !tools.inspect_surface()
}

fn canvas_pick_enabled(tools: &ui::Tools) -> bool {
    tools.measure || tools.edge_discovery || placing_point(tools) || tools.inspect_surface()
}

/// A click places a markup note or picks the face for a section cut.
fn placing_point(tools: &ui::Tools) -> bool {
    tools.markup.placing || (tools.section && tools.section_pick)
}

/// Point measurement picks surfaces, so it shows no edge hover.
fn hover_allowed(tools: &ui::Tools) -> bool {
    !tools.focused() && !tools.quad && tools.bar.compare.is_none() && !tools.selection.open() && !tools.inspect_surface()
        && (!tools.measure || tools.smart_edges() || matches!(tools.mode, ui::Mode::Edge | ui::Mode::Diameter))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortcut {
    Measure,
    Section,
    Explode,
    Open,
    Edges,
    Background,
    Details,
    FourViews,
    Frame,
    Fit,
}

/// Letter shortcuts act only without Ctrl, Alt or the OS key (Shift is
/// allowed), so Ctrl+S or Alt+E never toggle a tool. Ctrl+O opens a file.
fn shortcut(key: &str, modifiers: ModifiersState) -> Option<Shortcut> {
    let command = modifiers.control_key() || modifiers.super_key();
    if command || modifiers.alt_key() {
        return (command && key.eq_ignore_ascii_case("o")).then_some(Shortcut::Open);
    }
    Some(match key.to_ascii_lowercase().as_str() {
        "m" => Shortcut::Measure,
        "s" => Shortcut::Section,
        "x" => Shortcut::Explode,
        "e" => Shortcut::Edges,
        "b" => Shortcut::Background,
        "i" => Shortcut::Details,
        "4" => Shortcut::FourViews,
        "f" => Shortcut::Frame,
        "r" => Shortcut::Fit,
        _ => return None,
    })
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    #[test]
    fn letter_shortcuts_ignore_command_and_alt_chords() {
        let none = ModifiersState::empty();
        assert_eq!(shortcut("s", none), Some(Shortcut::Section));
        assert_eq!(shortcut("S", ModifiersState::SHIFT), Some(Shortcut::Section));
        for chord in [ModifiersState::CONTROL, ModifiersState::SUPER, ModifiersState::ALT] {
            for key in ["s", "m", "e", "b", "f", "i", "r", "x"] {
                assert_eq!(shortcut(key, chord), None, "{key} with {chord:?}");
            }
        }
        assert_eq!(shortcut("o", none), None);
        assert_eq!(shortcut("o", ModifiersState::CONTROL), Some(Shortcut::Open));
        assert_eq!(shortcut("O", ModifiersState::SUPER | ModifiersState::SHIFT), Some(Shortcut::Open));
        assert_eq!(shortcut("o", ModifiersState::ALT), None);
    }
    #[test]
    fn hover_search_over_empty_canvas_needs_no_frame() {
        let mut interaction = Interaction::default();
        let mut tools = ui::Tools::default();
        assert!(!interaction.hover_found(None, &mut tools));
        assert!(interaction.hover_queue.is_none());
    }
    #[test]
    fn section_face_pick_never_uses_measurement_edge_snapping() {
        let mut tools = ui::Tools::default();
        assert!(edge_pick_enabled(&tools));
        tools.section = true;
        tools.section_pick = true;
        assert!(!edge_pick_enabled(&tools));
        tools.section_pick = false;
        assert!(edge_pick_enabled(&tools));
        tools.markup.placing = true;
        assert!(!edge_pick_enabled(&tools));
    }
    #[test]
    fn face_and_unsnapped_point_picks_survive_without_feature_analysis() {
        let mut tools = ui::Tools::default();
        assert!(!canvas_pick_enabled(&tools));
        tools.section = true;
        tools.section_pick = true;
        assert!(!tools.needs_features());
        assert!(canvas_pick_enabled(&tools));
        tools.section_pick = false;
        assert!(!canvas_pick_enabled(&tools));
        tools.markup.placing = true;
        assert!(canvas_pick_enabled(&tools));
    }
}

use std::{
    error::Error,
    fmt,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    keyboard::ModifiersState,
    window::{Window, WindowId},
};

use self::{
    model::{Scene, UploadTarget},
    render::{Camera, Renderer},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[cfg(windows)]
use embedded::EmbeddedPreview as Preview;
/// The embedded Explorer preview exists only on Windows.
#[cfg(not(windows))]
type Preview = std::convert::Infallible;

/// Opt-in frame trace for diagnosing presentation: `VTX_FRAME_TRACE=1`.
/// One line per presented frame or notable loop event, with milliseconds
/// since process start, on stderr.
fn trace(what: std::fmt::Arguments<'_>) {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<Option<Instant>> = OnceLock::new();
    if let Some(start) = ENABLED.get_or_init(|| {
        std::env::var_os("VTX_FRAME_TRACE").map(|_| Instant::now())
    }) {
        eprintln!("vtx_trace {:9.3} {}", start.elapsed().as_secs_f64() * 1000., what);
    }
}

/// Hover highlights persist while the pointer is within this many logical
/// pixels of the edge (the pick radius is 10).
const HOVER_KEEP_RADIUS: f64 = 12.;
/// Search for a hover edge once the wheel has been still this long. Each
/// search rebuilds the screen-space edge cache for the new view.
const WHEEL_SETTLE: Duration = Duration::from_millis(120);
/// When launched with a file, wait this long after GPU setup for the model,
/// so a quick import appears complete instead of after an "Opening" frame.
/// Equal to the UI's busy-notice delay, so a slower import is revealed
/// with "Opening …" already showing, never an empty canvas.
const STARTUP_MODEL_GRACE: Duration = Duration::from_millis(250);

const EMPTY_TITLE: &str = if cfg!(target_os = "macos") {
    "VTX  ·  Drop a 3D file or press ⌘O"
} else {
    "VTX  ·  Drop a 3D file or press Ctrl+O"
};

struct Loaded<T = Scene> {
    name: String,
    path: PathBuf,
    model_stamp: Option<(u64, std::time::SystemTime)>,
    started: Instant,
    result: std::result::Result<T, ImportError>,
}
enum Event {
    Loaded(Loaded),
    Board(Arc<std::sync::atomic::AtomicBool>, Box<Loaded<pcb::Document>>),
    Update(updates::Notice),
    Exported(String),
    FileChanged(u64, file_review::Stamp),
    FolderFile(PathBuf, std::io::Result<Option<PathBuf>>),
}

// Import errors are formatted on the worker so legacy decoders can keep their
// local error types and both the CLI and the window preserve their diagnostics.
struct ImportError {
    message: String,
    detail: String,
}

impl From<Box<dyn Error>> for ImportError {
    fn from(error: Box<dyn Error>) -> Self {
        Self {
            message: error.to_string(),
            detail: format!("{error:?}"),
        }
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl fmt::Debug for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl Error for ImportError {}

fn model_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn spawn_import<T: Send + 'static>(
    path: PathBuf,
    uploader: UploadTarget,
    complete: impl FnOnce(Loaded) -> T + Send + 'static,
) -> std::io::Result<thread::JoinHandle<T>> {
    let started = Instant::now();
    let name = model_name(&path);
    thread::Builder::new()
        .name("vtx import".into())
        .spawn(move || {
            let model_stamp = markup::stamp(&path);
            let result = catch_unwind(AssertUnwindSafe(|| model::load(&path, &uploader)))
                .unwrap_or_else(|_| Err("Model import failed".into()))
                .map_err(ImportError::from);
            complete(Loaded {
                name,
                path,
                model_stamp,
                started,
                result,
            })
        })
}

/// What a GPU surface pick in flight is for.
enum PickKind {
    /// Whether a hover edge candidate is visible, not hidden behind a surface.
    Hover(edges::Candidate),
    /// A canvas click, with the edge it may select.
    Click(ui::PickContext, Option<edges::Candidate>),
    Menu([u32; 2]),
    /// Select the part under a click in one of the four views.
    Select,
    /// A plain click: what is here?
    Inspect(ui::PickContext),
    /// Whether the edge nearest that click is in sight.
    InspectEdge(Box<InspectEdge>),
}

struct InspectEdge {
    index: features::Index,
    candidate: edges::Candidate,
    camera: Camera,
    hit: Option<picking::Hit>,
}

/// The clicked part's edges, being analyzed.
struct Inspecting {
    job: features::Job,
    context: ui::PickContext,
    hit: Option<picking::Hit>,
}

/// Pointer interaction with the canvas: the hover edge search, surface
/// picks, and the edge analysis and screen cache they rely on.
#[derive(Default)]
struct Interaction {
    /// Where the left button went down, until it is released.
    press: Option<PhysicalPosition<f64>>,
    right_press: Option<PhysicalPosition<f64>>,
    menu_at: Option<[u32; 2]>,
    /// A click to pick at the next frame, and whether it adds to the selection.
    click: Option<([u32; 2], bool)>,
    pick: Option<(picking::Pending, PickKind)>,
    hover_due: Option<Instant>,
    hover_at: Option<[u32; 2]>,
    hover_queue: Option<edges::Candidate>,
    /// Recheck the hover after the next frame, once egui knows the pointer.
    hover_recheck: bool,
    screen_edges: Option<edges::ScreenEdges>,
    feature_job: Option<features::Job>,
    inspecting: Option<Inspecting>,
}

impl Interaction {
    /// Stop the hover search; with `tools`, also drop the shown highlight.
    fn cancel_hover(&mut self, tools: Option<&mut ui::Tools>) {
        self.hover_due = None;
        self.hover_at = None;
        self.hover_queue = None;
        if let Some(tools) = tools {
            tools.hovered = None;
        }
    }

    fn cancel_pick(&mut self) {
        self.pick = None;
        self.click = None;
        self.menu_at = None;
        self.right_press = None;
    }

    fn hover_pick(&self) -> bool {
        matches!(self.pick, Some((_, PickKind::Hover(_))))
    }

    /// The view or the visible geometry changed: drop picks and analysis
    /// made for the old one.
    fn invalidate_view(&mut self) {
        self.cancel_pick();
        self.hover_queue = None;
        self.screen_edges = None;
        self.feature_job = None;
        self.inspecting = None;
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Queue a hover search result for its visibility pick. Returns whether
    /// a frame is needed: to begin that pick, or to drop a highlight. A
    /// pointer moving over empty canvas presents no extra frame.
    fn hover_found(&mut self, found: Option<edges::Candidate>, tools: &mut ui::Tools) -> bool {
        let redraw = found.is_some() || tools.hovered.is_some();
        if found.is_none() {
            tools.hovered = None;
        }
        self.hover_queue = found;
        redraw
    }

    /// The edge nearest `at` within `radius`, rebuilding the screen-space
    /// edge cache when the view changed.
    fn nearest(
        &mut self,
        index: &features::Index,
        camera: &Camera,
        scene: &Scene,
        size: [u32; 2],
        at: [u32; 2],
        radius: f64,
        circular: bool,
    ) -> Option<edges::Candidate> {
        let cache = match self.screen_edges.take() {
            Some(cache) if cache.matches(camera, size) => cache,
            _ => {
                let built = edges::ScreenEdges::new(index, camera, scene, size);
                trace(format_args!(
                    "screen edges {} features {:.2} ms",
                    index.features.len(),
                    built.build_ms
                ));
                built
            }
        };
        self.screen_edges.insert(cache).nearest(index, at, radius, circular, scene, camera)
    }
}

struct Viewer {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    depth: wgpu::TextureView,
    scene: Option<Scene>,
    pcb: Option<pcb::Document>,
    camera: Camera,
    cursor: Option<PhysicalPosition<f64>>,
    dragging: Option<MouseButton>,
    modifiers: ModifiersState,
    navigation: navigation::Settings,
    applied: Option<settings::Preferences>,
    settings_due: Instant,
    middle_clicks: navigation::Clicks,
    first_frame: Option<Instant>,
    /// While the window is still hidden: when to reveal it at the latest.
    reveal: Option<Instant>,
    /// A hot-reloaded window that was maximized, maximized once revealed.
    maximize_on_reveal: bool,
    ui: Option<ui::Ui>,
    ui_repaint: Option<Instant>,
    capture: capture::Capture,
    workspace: tabs::Workspace,
    journal: undo::Journal,
    name: String,
    scene_dirty: bool,
    picker: Option<picking::Picker>,
    quad: Option<quad::Quad>,
    /// The orientation on disk for the current file.
    saved_base: nalgebra_glm::Quat,
    interaction: Interaction,
    #[cfg(windows)]
    embedded: Option<embedded::EmbeddedPreview>,
    #[cfg(windows)]
    preview_child: Option<usize>,
    #[cfg(windows)]
    snapshot: Option<render::Snapshot>,
}

impl Viewer {
    fn new(
        event_loop: &ActiveEventLoop,
        embedded: Option<Preview>,
        opening: Option<String>,
        hot: Option<&hot::Hot>,
    ) -> Result<Self> {
        let icon =
            image::load_from_memory(include_bytes!("../../../../assets/vtx-64.png"))?.into_rgba8();
        let icon = winit::window::Icon::from_rgba(icon.into_raw(), 64, 64)?;
        let title = opening
            .as_ref()
            .map_or_else(|| EMPTY_TITLE.to_owned(), |name| format!("VTX  ·  Opening {name}…"));
        // A standalone window stays hidden until its first complete frame is
        // presented: no blank window during GPU setup, no initial size jump.
        let attributes = Window::default_attributes()
            .with_title(title)
            .with_window_icon(Some(icon))
            .with_inner_size(LogicalSize::new(1100, 760))
            .with_visible(embedded.is_some());
        // A hot-reloaded window takes the place of the one it replaces.
        let rect = hot.and_then(|hot| hot.window);
        let attributes = match rect {
            Some(rect) => attributes
                .with_position(PhysicalPosition::new(rect.x, rect.y))
                .with_inner_size(PhysicalSize::new(rect.width, rect.height)),
            None => attributes,
        };
        // A hot instance stays hidden until its model and session are
        // restored, leaving the previous instance on screen meanwhile.
        let grace = match (&opening, hot) {
            (Some(_), Some(_)) => hot::MODEL_WAIT,
            (Some(_), None) => STARTUP_MODEL_GRACE,
            (None, _) => Duration::ZERO,
        };
        #[cfg(windows)]
        let attributes = if let Some(preview) = &embedded {
            preview.attributes(attributes)?
        } else {
            attributes
        };
        let window = Arc::new(event_loop.create_window(attributes)?);
        trace(format_args!("window created {:?}", window.inner_size()));
        let size = window.inner_size();
        let (surface, config, renderer) = render::initialize(|instance| {
            trace(format_args!("instance"));
            let surface = instance.create_surface(window.clone())?;
            let adapter = render::adapter(instance, Some(&surface))?;
            trace(format_args!("adapter {:?}", adapter.get_info().name));
            let mut config = surface
                .get_default_config(&adapter, size.width.max(1), size.height.max(1))
                .ok_or("The GPU has no compatible window format")?;
            if let Some(format) = surface
                .get_capabilities(&adapter)
                .formats
                .into_iter()
                .find(wgpu::TextureFormat::is_srgb)
            {
                config.format = format;
            }
            // Frames cost about a millisecond; a deeper queue only adds input
            // latency. Vsync (FIFO) is kept, so a drag cannot spin the GPU.
            config.desired_maximum_frame_latency = 1;
            let renderer = Renderer::new(&adapter, config.format)?;
            trace(format_args!("renderer {:?}", config.present_mode));
            Ok((surface, config, renderer))
        })?;
        surface.configure(&renderer.uploader.device, &config);
        trace(format_args!("surface configured"));
        let depth = renderer.depth(config.width, config.height);
        // Build the interface before the first frame. Creating it lazily
        // showed a bare window, then the model, then the toolbar a frame later.
        let ui = embedded.is_none().then(|| {
            let mut ui = ui::Ui::new(&window, &renderer.uploader.device, config.format);
            if let Some(name) = opening {
                ui.activity = ui::Activity::opening(name);
            }
            ui
        });
        // Measured from GPU readiness: the model import runs in parallel.
        let reveal = embedded.is_none().then(|| Instant::now() + grace);
        window.request_redraw();
        Ok(Self {
            window,
            surface,
            config,
            renderer,
            depth,
            scene: None,
            pcb: None,
            camera: Camera::default(),
            cursor: None,
            dragging: None,
            modifiers: ModifiersState::empty(),
            navigation: navigation::Settings::load(),
            applied: None,
            settings_due: Instant::now() + Duration::from_secs(1),
            middle_clicks: navigation::Clicks::default(),
            first_frame: None,
            reveal,
            maximize_on_reveal: rect.is_some_and(|rect| rect.maximized),
            ui,
            ui_repaint: None,
            capture: Default::default(),
            workspace: Default::default(),
            journal: Default::default(),
            name: "Open a model".into(),
            scene_dirty: true,
            picker: None,
            quad: None,
            saved_base: axes::y_up(),
            interaction: Interaction::default(),
            #[cfg(windows)]
            embedded,
            #[cfg(windows)]
            preview_child: None,
            #[cfg(windows)]
            snapshot: None,
        })
    }

    fn sync_settings(&mut self) -> Option<bool> {
        let ui = self.ui.as_mut()?;
        let now = Instant::now();
        let store = &mut ui.tools.preferences.store;
        if now >= self.settings_due {
            self.settings_due = now + Duration::from_secs(1);
            let error = store.error().map(str::to_owned);
            store.poll();
            if error.as_deref() != store.error() {
                step_cache::enable(store.error().is_none() && store.prefs().step_cache);
                self.window.request_redraw();
            }
        }
        let old = self.applied.as_ref();
        if old == Some(store.prefs()) { return None; }
        let prefs = store.prefs().clone();
        step_cache::enable(prefs.step_cache && store.error().is_none());
        if old.is_none_or(|p| p.dark != prefs.dark) {
            let theme = if prefs.dark { winit::window::Theme::Dark } else { winit::window::Theme::Light };
            self.window.set_theme(Some(theme));
            theme::apply(&ui.ctx, prefs.dark);
        }
        if old.is_none_or(|p| (p.background, p.dark) != (prefs.background, prefs.dark)) {
            self.camera.light_background = prefs.light_background();
        }
        if old.is_none_or(|p| p.orthographic != prefs.orthographic) { self.camera.orthographic = prefs.orthographic; }
        if old.is_none_or(|p| p.edges != prefs.edges) { self.camera.edges = prefs.edges; }
        if old.is_none_or(|p| p.display_style != prefs.display_style) { self.camera.style = prefs.display_style; }
        if old.is_none_or(|p| (p.rotate_speed,p.reverse_wheel,p.zoom_center) != (prefs.rotate_speed,prefs.reverse_wheel,prefs.zoom_center)) {
            if old.is_some() { self.navigation = navigation::Settings::load(); }
            if let Some(value) = prefs.rotate_speed { self.navigation.rotate_speed = value; }
            if let Some(value) = prefs.reverse_wheel { self.navigation.reverse_wheel = value; }
            if let Some(value) = prefs.zoom_center { self.navigation.zoom_about_center = value; }
        }
        ui.tools.apply_units(&prefs);
        let watch = old.is_none_or(|p| p.auto_reload != prefs.auto_reload).then_some(prefs.auto_reload);
        self.applied = Some(prefs);
        self.scene_dirty = true;
        self.window.request_redraw();
        watch
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface
                .configure(&self.renderer.uploader.device, &self.config);
            self.depth = self.renderer.depth(size.width, size.height);
            self.scene_dirty = true;
            self.window.request_redraw();
        }
    }
    /// Keep the hover highlight exactly while the pointer is on its edge.
    /// A highlight left behind a moving pointer, or dropped and restored
    /// around a camera step, reads as a flash. Run at the start of each
    /// frame: every pointer move and camera change is followed by one.
    fn revalidate_hover(&mut self) {
        let size = self.size();
        let (Some(ui), Some(scene)) = (self.ui.as_mut(), self.scene.as_ref()) else {
            return;
        };
        let Some(feature) = &ui.tools.hovered else {
            return;
        };
        // Slightly wider than the pick radius, so the highlight does not
        // toggle while the pointer sits on the boundary.
        let reach = HOVER_KEEP_RADIUS * self.window.scale_factor();
        let camera = &self.camera;
        let keep = self.cursor.is_some_and(|p| {
            edges::screen_distance(feature, camera, scene, size, [p.x, p.y]) <= reach
        });
        if !keep {
            ui.tools.hovered = None;
        }
    }

    fn queue_hover(&mut self, delay: std::time::Duration, restart: bool) {
        if self.ui.is_none() || self.scene.is_none() || self.dragging.is_some()
            || self.scene.as_ref().is_some_and(|s| s.raster_size.is_some()) {
            return;
        }
        if let Some(p) = self.cursor {
            let at = self.pixel(p);
            let ui = self.ui.as_mut().unwrap();
            if placing_point(&ui.tools) {
                self.interaction.cancel_hover(None);
                return;
            }
            if ui.ctx.is_pointer_over_area() {
                self.interaction.cancel_hover(Some(&mut ui.tools));
                return;
            }
            if !hover_allowed(&ui.tools) {
                return;
            }
            ui.tools.edge_discovery = true;
            self.interaction.hover_at = Some(at);
            let due = Instant::now() + delay;
            if restart {
                self.interaction.hover_due = Some(due);
            } else {
                self.interaction.hover_due.get_or_insert(due);
            }
        }
    }

    fn aspect(&self) -> f32 {
        camera::aspect(self.navigation_size())
    }

    /// Frame the whole model in view.
    fn frame_scene(&mut self) {
        let size = self.navigation_size();
        if let Some(scene) = &self.scene {
            match &self.ui {
                Some(ui) if !self.comparing() => ui.tools.frame(scene, &mut self.camera, size),
                _ => self.camera.frame(scene, camera::aspect(size)),
            }
            self.scene_dirty = true;
            self.window.request_redraw();
        }
    }

    fn size(&self) -> [u32; 2] {
        [self.config.width, self.config.height]
    }

    /// The surface pixel under a pointer position, clamped to the surface.
    fn pixel(&self, p: PhysicalPosition<f64>) -> [u32; 2] {
        [
            p.x.clamp(0., self.config.width.saturating_sub(1) as f64) as u32,
            p.y.clamp(0., self.config.height.saturating_sub(1) as f64) as u32,
        ]
    }

    fn begin_pick(&mut self, at: [u32; 2]) -> Option<picking::Pending> {
        let size = self.size();
        let scene = self.scene.as_ref()?;
        let renderer = &self.renderer;
        let picker = self.picker.get_or_insert_with(|| picking::Picker::new(renderer));
        Some(picker.begin(renderer, scene, size, at))
    }

    fn redraw(&mut self) -> std::result::Result<(), wgpu::SurfaceError> {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        let frame = self.surface.get_current_texture()?;
        // Measured after acquire, so vsync waits are not counted as work.
        let frame_started = Instant::now();
        let view = frame.texture.create_view(&Default::default());
        self.revalidate_hover();
        let explode = self.camera.explode;
        let legacy_explode = self.camera.legacy_explode;
        let visibility = self.scene.as_ref().map_or(0, |scene| scene.parts_review.visibility_revision());
        let placing = self.ui.as_ref().map(|ui| (ui.tools.markup.placing, ui.tools.section && ui.tools.section_pick));
        let (aspect, surface_size) = (self.aspect(), self.size());
        self.observe();
        self.update_quad();
        self.save_orientation();
        // Framing commands fit the pane that shows the document camera.
        let view_size = self.navigation_size();
        let ui_frame = match &mut self.ui {
            Some(ui) => Some(ui.begin(Some(&self.window), self.scene.as_ref(), self.pcb.as_mut(), &mut self.camera, view_size, &self.name)),
            None => None,
        };
        if let (Some(ui),Some(scene)) = (&mut self.ui,&self.scene) {
            let tools=&mut ui.tools;
            let active = tools.analysis_open() && self.camera.explode == 0.;
            tools.analysis.set_focus(tools.focused());
            let workspace=&self.workspace;
            let other = tools.analysis.reference().and_then(|tab| workspace.reference(tab));
            let busy = tools.analysis.busy();
            self.scene_dirty |= tools.analysis.tick(active,scene,other,scene.meters_per_unit.or(tools.source_units),&self.renderer,&ui.ctx);
            if busy && !tools.analysis.busy() { self.window.request_redraw(); }
        }
        if self.scene.as_ref().is_some_and(|scene| scene.parts_review.visibility_revision() != visibility) {
            self.parts_visibility_changed();
        }
        if explode != self.camera.explode || legacy_explode != self.camera.legacy_explode {
            self.interaction.invalidate_view();
            if let Some(ui) = &mut self.ui {
                ui.tools.indexing = false;
            }
        }
        if placing != self.ui.as_ref().map(|ui| (ui.tools.markup.placing, ui.tools.section && ui.tools.section_pick)) {
            self.interaction.cancel_pick();
            self.interaction.cancel_hover(None);
        }
        if ui_frame.as_ref().is_some_and(|frame| frame.changed) {
            self.scene_dirty = true;
        }
        let mut encoder = self
            .renderer
            .uploader
            .device
            .create_command_encoder(&Default::default());
        self.observe();
        let comparison_tab = self.ui.as_ref().and_then(|ui| ui.tools.bar.compare);
        let workspace = &mut self.workspace;
        if let Some(pcb) = &self.pcb {
            pcb.draw(&self.renderer.uploader.queue, &mut encoder, &view, surface_size);
        } else if let (Some((compare, other)), Some(scene), Some(ui)) = (comparison_tab.and_then(|i| workspace.comparison_pair(i)), &self.scene, &self.ui) {
            let bar = &ui.tools.bar;
            if self.scene_dirty || !compare.present_cached(&self.renderer.uploader.queue, &mut encoder, &view, surface_size, &bar.options) {
                compare.draw(&self.renderer, &view, surface_size, scene, other, &self.camera, &bar.options);
                self.scene_dirty = false;
            }
        } else if let (Some(quad), Some(scene)) = (&mut self.quad, &self.scene) {
            if let Some(ui) = self.ui.as_ref() {
                let (c, ppp) = (ui.tools.canvas, ui.ctx.pixels_per_point());
                let edge = |v: f32, max: u32| ((v * ppp).round().max(0.) as u32).min(max);
                let [x0, x1] = [c.left(), c.right()].map(|v| edge(v, surface_size[0]));
                let [y0, y1] = [c.top(), c.bottom()].map(|v| edge(v, surface_size[1]));
                quad.set_canvas([x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]);
            }
            if std::mem::take(&mut self.scene_dirty) {
                quad.invalidate();
            }
            quad.draw(&self.renderer, &mut encoder, &view, surface_size, scene, &self.camera);
        } else if self.scene_dirty || !self.renderer.present_cached(&mut encoder, &view) {
            self.renderer.draw(
                &mut encoder,
                &view,
                &self.depth,
                self.scene.as_ref(),
                &self.camera,
                aspect,
                surface_size,
            );
            self.scene_dirty = false;
        }
        if let (Some(ui), Some(ui_frame)) = (&mut self.ui, &ui_frame) {
            ui.paint(
                &self.renderer.uploader.device,
                &self.renderer.uploader.queue,
                &mut encoder,
                &view,
                surface_size,
                ui_frame,
            );
        }
        self.renderer.uploader.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        frame.present();
        trace(format_args!(
            "present scene={} ui={} {}x{} cpu={:.2}ms",
            self.scene.is_some() || self.pcb.is_some(),
            self.ui.is_some(),
            self.config.width,
            self.config.height,
            frame_started.elapsed().as_secs_f64() * 1000.
        ));
        if let (Some(ui), Some(frame)) = (&mut self.ui, ui_frame) {
            let delay = frame
                .output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .map(|v| v.repaint_delay)
                .unwrap_or(std::time::Duration::MAX);
            let uploader = &self.renderer.uploader;
            let calculating = self.scene.as_ref().is_some_and(|scene| ui.tools.properties.tick(scene, &uploader.device, &uploader.queue));
            let delay = if calculating || ui.tools.analysis.busy() { delay.min(Duration::from_millis(50)) } else { delay };
            self.ui_repaint =
                (delay < std::time::Duration::from_secs(2)).then(|| Instant::now() + delay);
            ui.finish(&self.window, frame);
        }
        if self.comparing() { return Ok(()); }
        if self.quad.is_some() {
            self.pick_in_quad();
            return Ok(());
        }
        // egui's hit regions reflect the current pointer only after this
        // frame. Recheck a move once, without scheduling an idle hover loop.
        if std::mem::take(&mut self.interaction.hover_recheck) {
            self.queue_hover(std::time::Duration::ZERO, false);
        }
        if let Some(at) = self.interaction.menu_at.take() {
            self.interaction.pick = self.begin_pick(at).map(|p| (p, PickKind::Menu(at)));
        } else if let Some((at, additive)) = self.interaction.click.take().filter(|_| self.scene.is_some()) {
            let context = ui::PickContext {
                camera: self.camera.clone(),
                size: self.size(),
                at,
                serial: self.ui.as_ref().map_or(0, |ui| ui.tools.serial),
                additive,
            };
            if self.asks() {
                self.interaction.inspecting = None;
                self.interaction.pick = self.begin_pick(at).map(|pending| (pending, PickKind::Inspect(context)));
                return Ok(());
            }
            let radius = 10. * self.window.scale_factor();
            let (interaction, camera) = (&mut self.interaction, &self.camera);
            let candidate = match (&self.ui, &self.scene) {
                (Some(ui), Some(scene)) if edge_pick_enabled(&ui.tools) => {
                    ui.tools.index.as_ref().and_then(|index| {
                        interaction.nearest(index, camera, scene, context.size, at, radius, false)
                    })
                }
                _ => None,
            };
            let pending = self.begin_pick(candidate.as_ref().map_or(at, |c| c.at));
            self.interaction.pick = pending.map(|pending| (pending, PickKind::Click(context, candidate)));
        } else if self.interaction.pick.is_none() {
            let size = self.size();
            if let Some(candidate) = self.interaction.hover_queue.take() {
                if candidate.view == edges::key(&self.camera, size) {
                    let pending = self.begin_pick(candidate.at);
                    self.interaction.pick = pending.map(|pending| (pending, PickKind::Hover(candidate)));
                }
            }
        }
        #[cfg(windows)]
        if self.embedded.is_some() {
            embedded::EmbeddedPreview::presented_zoom(&self.window, self.camera.zoom);
        }
        if let Some(started) = self.first_frame.take() {
            trace(format_args!("first present {:.3} ms after open", started.elapsed().as_secs_f64() * 1000.));
            #[cfg(windows)]
            if let Some(preview) = &self.embedded {
                self.preview_child = preview
                    .ready(
                        &self.window,
                        self.scene.as_ref().is_some_and(|s| s.retain_saved_preview),
                    )
                    .ok();
                if let (Some(path), Some(scene)) = (&preview.cache, &self.scene) {
                    if !scene.retain_saved_preview {
                        match self.renderer.snapshot(scene, path.clone()) {
                            Ok(snapshot) => self.snapshot = Some(snapshot),
                            Err(error) => eprintln!("VTX: snapshot unavailable: {error}"),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Present a complete frame to the hidden window, then show it. A hidden
    /// window receives no paint requests, so the frame is drawn directly.
    fn reveal_now(&mut self) {
        if self.reveal.take().is_none() {
            return;
        }
        for _ in 0..2 {
            match self.redraw() {
                Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                    self.resize(self.window.inner_size());
                }
                _ => break,
            }
        }
        // Windows shows a window as it maximizes, so a hot-reloaded window
        // is maximized only once its first frame is ready.
        if std::mem::take(&mut self.maximize_on_reveal) {
            self.window.set_maximized(true);
            let size = self.window.inner_size();
            if size != PhysicalSize::new(self.config.width, self.config.height) {
                self.resize(size);
                let _ = self.redraw();
            }
        }
        self.window.set_visible(true);
        trace(format_args!("revealed"));
        self.window.request_redraw();
    }

    fn set_activity(&mut self, activity: ui::Activity) {
        if let Some(ui) = &mut self.ui {
            if ui.activity != activity {
                ui.activity = activity;
                self.window.request_redraw();
            }
        }
    }

    /// Also catches undo and redo, so the next open matches what was last seen.
    fn save_orientation(&mut self) {
        if self.pcb.is_some() || self.camera.base == self.saved_base || self.comparing() {
            return;
        }
        self.saved_base = self.camera.base;
        let Some(ui) = &mut self.ui else { return };
        let Some(path) = ui.tools.markup.model_path() else { return };
        let [top, front] = axes::describe(&self.camera.base);
        let text = match axes::save(path, &self.camera.base, ui.tools.default_base) {
            Err(error) => format!("Could not remember this orientation: {error}"),
            Ok(()) if top.contains(',') || front.contains(',') => "Custom orientation, remembered for this file".into(),
            Ok(()) => format!("Top is {top}, Front is {front}, remembered for this file"),
        };
        ui.tools.notice = Some((text, Instant::now() + Duration::from_secs(5)));
    }

    /// Enter or leave the four views as the tools ask. Tools that work on
    /// one projected view return to it.
    fn update_quad(&mut self) {
        let comparing = self.comparing();
        let Some(ui) = &mut self.ui else { return };
        let tools = &mut ui.tools;
        let possible = !comparing && self.scene.as_ref().is_some_and(|s| !s.plan_view && s.raster_size.is_none());
        let action = tools.quad_action.take();
        let open = self.quad.is_some();
        let wanted = possible && if open {
            action.is_none() && !tools.measure && !placing_point(tools) && !tools.analysis.picking
        } else {
            action == Some(ui::QuadAction::Toggle)
        };
        if let (Some(ui::QuadAction::Open(pane)), Some(quad)) = (action, &self.quad) {
            self.camera = quad.camera(pane, &self.camera);
        }
        if wanted != open {
            let renderer = &self.renderer;
            self.quad = wanted.then(|| quad::Quad::new(&renderer.uploader.device, renderer.format()));
            if wanted {
                tools.measure = false;
                tools.cancel_pending();
            }
            self.interaction.cancel_pick();
            self.interaction.cancel_hover(Some(tools));
            self.dragging = None;
            self.scene_dirty = true;
        }
        tools.quad = wanted;
    }

    /// Run `change` on the camera of the pane under the pointer.
    fn navigate(&mut self, pane: Option<usize>, change: impl FnOnce(&mut Camera, usize)) {
        match (&mut self.quad, pane) {
            (Some(quad), Some(pane)) => {
                let mut camera = quad.camera(pane, &self.camera);
                change(&mut camera, pane);
                quad.moved(pane, camera, &mut self.camera);
            }
            (Some(_), None) => return,
            (None, _) => {
                change(&mut self.camera, quad::FREE);
                self.scene_dirty = true;
            }
        }
        self.window.request_redraw();
    }

    /// Whether a click means "what is this?" rather than input for a tool.
    fn asks(&self) -> bool {
        self.ui.as_ref().is_some_and(|ui| ui.tools.idle())
            && self.scene.as_ref().is_some_and(|s| !s.plan_view && s.raster_size.is_none() && s.triangles > 0)
    }

    /// Answer with the part and face at once, then look for a nearer edge.
    fn inspect_hit(&mut self, context: ui::PickContext, hit: Option<picking::Hit>) {
        let (Some(ui), Some(scene)) = (&mut self.ui, &self.scene) else { return };
        let tools = &mut ui.tools;
        let assembly = scene.explosion.is_some();
        let part = hit.and_then(|h| h.component);
        if hit.is_none() && (assembly || context.additive) {
            if !context.additive {
                tools.inspect.clear();
                self.scene_dirty |= tools.selection.pick(scene, None, None);
            }
            return;
        }
        // The first part stays selected while a second one is measured to it.
        if !context.additive {
            self.scene_dirty |= tools.selection.pick(scene, hit, None);
        }
        if hit.is_some() {
            tools.inspect.put(inspect::Item::new(scene, part, hit), context.additive);
        } else {
            tools.inspect.clear();
        }
        let uploader = &self.renderer.uploader;
        let job = match part.filter(|_| assembly) {
            Some(id) => features::Job::start_part(scene, &uploader.device, &uploader.queue, &tools.feature_cache, &context.camera, id),
            None => features::Job::start_cached(scene, &uploader.device, &uploader.queue, &tools.feature_cache, &context.camera),
        };
        if let Ok(job) = job {
            self.interaction.inspecting = Some(Inspecting { job, context, hit });
        }
    }

    fn poll_inspect(&mut self) {
        let Some(result) = self.interaction.inspecting.as_ref().and_then(|i| i.job.poll()) else { return };
        let Inspecting { context, hit, .. } = self.interaction.inspecting.take().unwrap();
        let Some(scene) = &self.scene else { return };
        self.window.request_redraw();
        let Ok(index) = result else { return };
        let radius = 10. * self.window.scale_factor();
        let nearest = edges::ScreenEdges::new(&index, &context.camera, scene, context.size)
            .nearest(&index, context.at, radius, false, scene, &context.camera);
        // A moved camera can no longer tell whether the edge was in sight.
        let still = edges::key(&context.camera, context.size) == edges::key(&self.camera, [self.config.width, self.config.height]);
        let free = still && self.interaction.pick.is_none();
        match nearest.filter(|_| free) {
            Some(candidate) => {
                let pending = self.begin_pick(candidate.at);
                let edge = Box::new(InspectEdge { index, candidate, camera: context.camera, hit });
                self.interaction.pick = pending.map(|pending| (pending, PickKind::InspectEdge(edge)));
            }
            None => {
                let wall = index.wall_at(&context.camera, hit.map(|h| h.point));
                let Some(ui) = &mut self.ui else { return };
                let Some(scene) = &self.scene else { return };
                ui.tools.inspect.refine_last(scene, &index, None, wall);
                trace(format_args!("inspect wall"));
            }
        }
    }

    fn pick_in_quad(&mut self) {
        let (at, menu) = match (self.interaction.menu_at.take(), self.interaction.click.take()) {
            (Some(at), _) => (at, true),
            (None, Some((at, _))) => (at, false),
            _ => return,
        };
        let (Some(quad), Some(scene)) = (&self.quad, &self.scene) else { return };
        let Some((pane, local)) = quad.at(at.map(|v| v as f32)) else { return };
        // The picker reads whichever camera was drawn last.
        quad.render(&self.renderer, scene, &self.camera, pane, false);
        let renderer = &self.renderer;
        let picker = self.picker.get_or_insert_with(|| picking::Picker::new(renderer));
        let pending = picker.begin(renderer, scene, quad.pane_size(), local.map(|v| v as u32));
        self.interaction.pick = Some((pending, if menu { PickKind::Menu(at) } else { PickKind::Select }));
    }

    fn show_error(&self, name: &str, error: &str) {
        eprintln!("VTX: {}: {}", name, error);
        let message = error.lines().next().unwrap_or("Unable to open model");
        self.window
            .set_title(&format!("VTX  ·  {}  ·  {}", name, message));
    }

    /// An open or reload failed: say so in the window, not only the title.
    fn open_failed(&mut self, name: &str, error: &str) {
        self.show_error(name, error);
        let message = error.lines().next().unwrap_or("Unable to open model");
        self.set_activity(ui::Activity::Failed {
            name: name.to_owned(),
            message: message.to_owned(),
        });
    }

    fn opening(&mut self, name: &str, verb: &str) {
        self.window.set_title(&format!("VTX  ·  {verb} {name}…"));
        self.set_activity(ui::Activity::opening(name.to_owned()));
    }

    fn parts_visibility_changed(&mut self) {
        if let Some(ui) = &mut self.ui { ui.tools.selection.invalidate(); }
        self.interaction.invalidate_view();
        self.interaction.hover_due = None;
        if let Some(ui) = &mut self.ui {
            ui.tools.clear();
            ui.tools.index = None;
            ui.tools.indexing = false;
            ui.tools.index_failed = false;
        }
        self.scene_dirty = true;
        self.window.request_redraw();
    }

    /// Start, finish or cancel the edge analysis the tools need.
    fn poll_features(&mut self) {
        let (Some(ui), Some(scene)) = (&mut self.ui, &self.scene) else {
            return;
        };
        let interaction = &mut self.interaction;
        if !ui.tools.needs_features() && interaction.feature_job.is_some() {
            interaction.feature_job = None;
            ui.tools.indexing = false;
        }
        if !canvas_pick_enabled(&ui.tools)
            && !matches!(interaction.pick, Some((_, PickKind::Menu(_) | PickKind::Select | PickKind::Inspect(_) | PickKind::InspectEdge(_))))
            && (interaction.feature_job.is_some() || interaction.pick.is_some() || ui.tools.pending)
        {
            interaction.feature_job = None;
            interaction.cancel_pick();
            ui.tools.indexing = false;
            ui.tools.cancel_pending();
        }
        if ui.tools.needs_features()
            && !ui.tools.dragging_explode
            && ui.tools.index.is_none()
            && !ui.tools.index_failed
            && interaction.feature_job.is_none()
        {
            let uploader = &self.renderer.uploader;
            match features::Job::start_cached(scene, &uploader.device, &uploader.queue, &ui.tools.feature_cache, &self.camera) {
                Ok(job) => {
                    interaction.feature_job = Some(job);
                    ui.tools.indexing = true;
                }
                Err(error) => {
                    ui.tools.index_failed = true;
                    ui.tools.message = error;
                }
            }
            self.window.request_redraw();
        }
        if let Some(result) = interaction.feature_job.as_ref().and_then(features::Job::poll) {
            interaction.feature_job = None;
            match result {
                Ok(index) => {
                    let selected = scene.parts_review.state().selected();
                    ui.tools.set_index(index, scene);
                    self.scene_dirty |= selected != scene.parts_review.state().selected();
                    if interaction.hover_at.is_some() {
                        interaction.hover_due = Some(Instant::now());
                    }
                }
                Err(error) => {
                    ui.tools.indexing = false;
                    ui.tools.index_failed = true;
                    ui.tools.cancel_pending();
                    ui.tools.message = format!("Could not analyze these edges: {error}");
                }
            }
            self.window.request_redraw();
        }
    }

    /// Apply a finished surface pick: a hover candidate's visibility, or a
    /// canvas click for the active tool.
    fn poll_pick(&mut self) {
        let Some((pending, _)) = &self.interaction.pick else {
            return;
        };
        let Some(scene) = self.scene.as_ref() else { self.interaction.cancel_pick(); return };
        let hit = match pending.poll_hit(&self.renderer.uploader.device, scene) {
            Ok(None) => return,
            Ok(Some(hit)) => hit,
            Err(error) => {
                self.interaction.pick = None;
                if let Some(ui) = &mut self.ui {
                    ui.tools.pending = false;
                    ui.tools.message = format!("Could not read this surface: {error}");
                }
                self.window.request_redraw();
                return;
            }
        };
        let point = hit.map(|h| h.point);
        let kind = self.interaction.pick.take().map(|(_, kind)| kind);
        let size = self.size();
        if let (Some(kind), Some(ui), Some(scene)) = (kind, &mut self.ui, &self.scene) {
            match kind {
                PickKind::Hover(candidate) => {
                    let current = self.cursor.is_some_and(|p| {
                        (p.x - candidate.pointer[0] as f64).abs() < 4.
                            && (p.y - candidate.pointer[1] as f64).abs() < 4.
                    });
                    if current
                        && hover_allowed(&ui.tools)
                        && candidate.view == edges::key(&self.camera, size)
                        && self.dragging.is_none()
                        && !ui.ctx.is_pointer_over_area()
                    {
                        let visible = edges::visible(&candidate, point, &self.camera, scene);
                        let hovered = ui.tools.index.as_ref().and_then(|index| {
                            visible.then(|| index.features[candidate.id].clone())
                        });
                        if ui.tools.hovered != hovered {
                            ui.tools.hovered = hovered;
                            self.window.request_redraw();
                        }
                    }
                    return;
                }
                PickKind::Menu(at) => {
                    let pos = egui::pos2(at[0] as f32, at[1] as f32) / ui.ctx.pixels_per_point();
                    self.scene_dirty |= ui.tools.selection.pick(scene, hit, Some(pos));
                }
                PickKind::Select => {
                    self.scene_dirty |= ui.tools.selection.pick(scene, hit, None);
                }
                PickKind::Inspect(context) => {
                    trace(format_args!("inspect part"));
                    self.inspect_hit(context, hit);
                }
                PickKind::InspectEdge(edge) => {
                    let InspectEdge { index, candidate, camera, hit } = *edge;
                    let found = edges::visible(&candidate, point, &camera, scene).then(|| index.features[candidate.id].clone());
                    let wall = index.wall_at(&camera, hit.map(|h| h.point));
                    if ui.tools.inspect.items().is_empty() && found.is_some() {
                        // Just outside a single body, but on its edge.
                        ui.tools.inspect.put(inspect::Item::new(scene, None, None), false);
                    }
                    ui.tools.inspect.refine_last(scene, &index, found, wall);
                    trace(format_args!("inspect edge"));
                }
                PickKind::Click(context, candidate) => {
                    if ui.tools.section && ui.tools.section_pick {
                        let uploader = &self.renderer.uploader;
                        ui.tools.section_picked(point, &context, scene, &uploader.device, &uploader.queue);
                    } else if ui.tools.markup.placing {
                        if ui.tools.serial == context.serial {
                            ui.tools.markup.picked(point, &context.camera, scene);
                        }
                        ui.tools.pending = false;
                    } else if ui.tools.analyzing() && ui.tools.analysis.picking {
                        if ui.tools.serial == context.serial { ui.tools.analysis.pick(hit); }
                        ui.tools.pending=false;
                    } else if ui.tools.inspect_surface() {
                        if ui.tools.serial == context.serial {
                            self.scene_dirty |= ui.tools.selection.pick(scene, hit, None);
                        }
                        ui.tools.pending = false;
                    } else if ui.tools.serial != context.serial {
                        ui.tools.pending = false;
                    } else if matches!(ui.tools.mode, ui::Mode::Faces | ui::Mode::PointFace)
                        || (ui.tools.mode == ui::Mode::Smart && candidate.is_none())
                    {
                        ui.tools.face_pick(hit, scene);
                    } else if (ui.tools.mode == ui::Mode::Edge || ui.tools.smart_edges())
                        && ui.tools.index.is_some()
                    {
                        let selected = candidate
                            .filter(|c| edges::visible(c, point, &context.camera, scene))
                            .and_then(|c| {
                                ui.tools.index.as_ref().map(|index| index.features[c.id].clone())
                            });
                        if !context.additive {
                            let surface = if selected.is_none() { hit } else { None };
                            self.scene_dirty |= ui.tools.selection.pick(scene, surface, None);
                        }
                        if selected.is_none() && ui.tools.mode == ui::Mode::Smart {
                            ui.tools.face_pick(hit, scene);
                        } else {
                            ui.tools.select_edge(selected, context.additive);
                            ui.tools.pending = false;
                            ui.tools.message.clear();
                        }
                    } else {
                        if ui.tools.mode == ui::Mode::Edge && !context.additive && ui.tools.serial == context.serial {
                            self.scene_dirty |= ui.tools.selection.pick(scene, hit, None);
                        }
                        ui.tools.picked_at(point, &context, scene);
                    }
                }
            }
        }
        self.window.request_redraw();
    }

    /// Once the pointer has settled, look for the edge under it.
    fn search_hover(&mut self) {
        if !self.interaction.hover_due.is_some_and(|due| due <= Instant::now())
            || self.interaction.pick.is_some()
        {
            return;
        }
        let radius = 10. * self.window.scale_factor();
        let size = self.size();
        let (Some(at), Some(scene), Some(ui)) = (self.interaction.hover_at, &self.scene, &mut self.ui) else {
            return;
        };
        if placing_point(&ui.tools) {
            return;
        }
        if let Some(index) = &ui.tools.index {
            self.interaction.hover_due = None;
            let circular = ui.tools.measure && ui.tools.mode == ui::Mode::Diameter;
            let found = self.interaction.nearest(index, &self.camera, scene, size, at, radius, circular);
            if self.interaction.hover_found(found, &mut ui.tools) {
                self.window.request_redraw();
            }
        } else if ui.tools.index_failed {
            self.interaction.hover_due = None;
        }
    }

    /// Write the first frame's snapshot to the Explorer preview cache once
    /// its readback completes.
    #[cfg(windows)]
    fn save_snapshot(&mut self) {
        let (Some(preview), Some(snapshot)) = (&self.embedded, &self.snapshot) else {
            return;
        };
        match snapshot.pixels(&self.renderer.uploader.device) {
            Ok(Some(mut pixels)) => {
                let snapshot = self.snapshot.take().unwrap();
                let parent = preview.parent;
                let child = self.preview_child.unwrap_or(0);
                let _ = thread::Builder::new()
                    .name("vtx preview cache".into())
                    .spawn(move || {
                        if snapshot.bgra {
                            for p in pixels.chunks_exact_mut(4) {
                                p.swap(0, 2);
                            }
                        }
                        if image::save_buffer(&snapshot.path, &pixels, 1920, 1440, image::ColorType::Rgba8)
                            .is_ok()
                        {
                            embedded::EmbeddedPreview::cached(parent, child);
                        }
                    });
            }
            Err(error) => {
                eprintln!("VTX: snapshot readback failed: {error}");
                self.snapshot = None;
            }
            Ok(None) => (),
        }
    }

    fn confirm_discard_markup(&self) -> bool {
        if !self.ui.as_ref().is_some_and(|ui| ui.tools.markup.unsaved()) {
            return true;
        }
        rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Unsaved review")
            .set_description("Discard unsaved review changes, including notes or saved views?")
            .set_buttons(rfd::MessageButtons::YesNo)
            .show() == rfd::MessageDialogResult::Yes
    }

    fn markup_action(&mut self) {
        let Some(action) = self.ui.as_mut().and_then(|ui| ui.tools.markup.action.take()) else {
            return;
        };
        if matches!(action, markup::Action::Open) && !self.confirm_discard_markup() {
            return;
        }
        let tools = &mut self.ui.as_mut().unwrap().tools;
        let Some(model) = tools.markup.model_path().map(Path::to_path_buf) else {
            tools.markup.message = "Open a local model before using markup files.".into();
            self.window.request_redraw();
            return;
        };
        let Some(scene) = &self.scene else { return; };
        let dialog = rfd::FileDialog::new().set_parent(&*self.window).add_filter("VTX review", &["json"]);
        let camera = &mut self.camera;
        let mut restored = false;
        let result = match action {
            markup::Action::Save => {
                let default = format!("{}.vtx-markup.json", model_name(&model));
                dialog.set_file_name(default).save_file().map(|path| {
                    let review = markup::Review::capture_tools(camera, scene, tools);
                    tools.markup.save(&model, &path, &review)
                        .map(|()| "Review saved.")
                })
            }
            markup::Action::Open => dialog.pick_file().map(|path| {
                tools.markup.load(&model, &path, scene).map(|review| {
                    if let Some(review) = review {
                        review.view.restore(camera);
                        review.restore_tools(tools);
                        scene.parts_review.restore_hidden(scene, &review.hidden_parts);
                        restored = true;
                        "Review loaded."
                    } else {
                        tools.history.restore(Vec::new());
                        "Annotations loaded."
                    }
                })
            }),
        };
        if let Some(result) = result {
            tools.markup.message = result.map_or_else(|error| error.to_string(), str::to_owned);
        }
        if restored {
            self.journal = Default::default();
            self.parts_visibility_changed();
            self.scene_dirty = true;
        }
        self.window.request_redraw();
    }
}

struct App {
    exporting: bool,
    proxy: EventLoopProxy<Event>,
    viewer: Option<Viewer>,
    startup: Option<PathBuf>,
    queued: std::collections::VecDeque<PathBuf>,
    loading: bool,
    pcb_loader: pcb::Loader,
    fatal: Option<Box<dyn Error>>,
    preview: Option<Preview>,
    updater: updates::Controller,
    current_file: Option<PathBuf>,
    current_stamp: Option<file_review::Stamp>,
    reload_in_progress: Option<bool>,
    watch_enabled: bool,
    watch: Option<file_review::Watch>,
    watch_generation: u64,
    pending_change: Option<file_review::Stamp>,
    folder_scan: bool,
    hot: Option<hot::Hot>,
}

impl App {
    fn start_load(&mut self, path: PathBuf, uploader: UploadTarget) -> std::io::Result<()> {
        cad_import::cancel_all();
        if self.preview.is_none() && pcb::matches(&path) {
            return self.start_pcb(path, uploader);
        }
        let proxy = self.proxy.clone();
        spawn_import(path, uploader, move |loaded| {
            let _ = proxy.send_event(Event::Loaded(loaded));
        })?;
        self.loading = true;
        Ok(())
    }

    fn open(&mut self, path: PathBuf) {
        if self.loading {
            if !self.queued.contains(&path) { self.queued.push_back(path); }
            return;
        }
        if self.reuse_tab(&path) { return; }
        let Some(viewer) = self.viewer.as_mut() else { return; };
        let name = model_name(&path);
        viewer.opening(&name, "Opening");
        let uploader = UploadTarget::ready(viewer.renderer.uploader.clone());
        if let Err(error) = self.start_load(path, uploader) {
            if let Some(viewer) = &mut self.viewer {
                viewer.open_failed(&name, &error.to_string());
            }
        }
    }

    fn reload(&mut self, automatic: bool) {
        if self.loading || self.viewer.as_ref().is_some_and(Viewer::comparing) {
            return;
        }
        let (Some(viewer), Some(path)) = (self.viewer.as_mut(), self.current_file.clone()) else {
            return;
        };
        if automatic {
            if viewer.ui.as_ref().is_some_and(|ui| ui.tools.markup.unsaved()) {
                return;
            }
        } else if !viewer.confirm_discard_markup() {
            return;
        }
        self.pending_change = None;
        let name = model_name(&path);
        let uploader = UploadTarget::ready(viewer.renderer.uploader.clone());
        viewer.opening(&name, "Reloading");
        match self.start_load(path, uploader) {
            Ok(()) => self.reload_in_progress = Some(automatic),
            Err(error) => self.viewer.as_mut().unwrap().open_failed(&name, &error.to_string()),
        }
    }

    fn show_update_state(&mut self) {
        if let Some(viewer) = &mut self.viewer {
            if let Some(ui) = &mut viewer.ui {
                ui.update_state = self.updater.state.clone();
            }
            viewer.window.request_redraw();
        }
    }

    fn choose_and_open(&mut self) {
        let Some(viewer) = &self.viewer else {
            return;
        };
        let paths = rfd::FileDialog::new()
            .add_filter("Models and drawings", model::FORMATS)
            .set_parent(&*viewer.window)
            .pick_files();
        if let Some(paths) = paths {
            self.cancel_pcb();
            self.queued.extend(paths);
        }
    }

    fn reset_watch(&mut self) {
        self.watch = None;
        self.watch_generation = self.watch_generation.wrapping_add(1);
        self.pending_change = None;
        let (Some(path), Some(stamp)) = (&self.current_file, self.current_stamp) else {
            return;
        };
        if self.watch_enabled {
            let proxy = self.proxy.clone();
            let generation = self.watch_generation;
            match file_review::Watch::start(path.clone(), stamp, move |changed| {
                let _ = proxy.send_event(Event::FileChanged(generation, changed));
            }) {
                Ok(watch) => self.watch = Some(watch),
                Err(error) => {
                    self.watch_enabled = false;
                    if let Some(viewer) = &self.viewer {
                        viewer.show_error(&viewer.name, &format!("Could not watch file: {error}"));
                    }
                }
            }
        }
    }

    fn file_action(&mut self, action: file_review::Action) {
        use file_review::Action;
        match action {
            Action::ToggleWatch => {
                if let Some(ui) = self.viewer.as_mut().and_then(|v| v.ui.as_mut()) {
                    ui.tools.preferences.store.update(|p| p.auto_reload = !p.auto_reload);
                }
            }
            Action::Reload => self.reload(false),
            Action::Previous | Action::Next => {
                if self.loading || self.folder_scan {
                    return;
                }
                let Some(path) = self.current_file.clone() else {
                    return;
                };
                let proxy = self.proxy.clone();
                let next = matches!(action, Action::Next);
                match thread::Builder::new().name("vtx folder browse".into()).spawn(move || {
                    let result = file_review::adjacent(&path, next);
                    let _ = proxy.send_event(Event::FolderFile(path, result));
                }) {
                    Ok(_) => self.folder_scan = true,
                    Err(error) => {
                        if let Some(viewer) = &self.viewer {
                            viewer.show_error(&viewer.name, &error.to_string());
                        }
                    }
                }
            }
        }
    }
}

impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        trace(format_args!("resumed"));
        if self.viewer.is_none() {
            let startup = self.startup.take().map(|path| {
                let name = model_name(&path);
                let (sender, uploader) = UploadTarget::deferred();
                (name, self.start_load(path, uploader).map(|()| sender))
            });
            let opening = startup
                .as_ref()
                .filter(|(_, result)| result.is_ok())
                .map(|(name, _)| name.clone());
            let mut viewer = match Viewer::new(
                event_loop,
                self.preview.clone(),
                opening,
                self.hot.as_ref(),
            ) {
                Ok(viewer) => viewer,
                Err(error) => {
                    self.fatal = Some(error);
                    event_loop.exit();
                    return;
                }
            };
            if let Some((name, result)) = startup {
                match result {
                    Ok(sender) => {
                        let _ = sender.send(viewer.renderer.uploader.clone());
                    }
                    Err(error) => viewer.open_failed(&name, &error.to_string()),
                }
            }
            trace(format_args!("viewer ready"));
            self.watch_enabled = viewer.sync_settings().unwrap_or(false);
            self.viewer = Some(viewer);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        if let Some(hot) = &mut self.hot {
            hot.changed();
        }
        let loaded = match event {
            Event::Board(token, loaded) => {
                self.finish_pcb(token, *loaded);
                return;
            }
            Event::Loaded(loaded) => {
                trace(format_args!("loaded {}", loaded.name));
                loaded
            }
            Event::FileChanged(generation, stamp) => {
                if generation == self.watch_generation {
                    self.pending_change = (Some(stamp) != self.current_stamp).then_some(stamp);
                }
                return;
            }
            Event::FolderFile(path, result) => {
                self.folder_scan = false;
                if !self.loading && self.current_file.as_ref() == Some(&path) {
                    match result {
                        Ok(Some(path)) => self.open(path),
                        Ok(None) => {},
                        Err(error) => {
                            if let Some(viewer) = &self.viewer {
                                viewer.show_error(&viewer.name, &error.to_string());
                            }
                        }
                    }
                }
                return;
            }
            Event::Exported(message) => {
                self.exporting = false;
                if let Some(viewer) = &mut self.viewer {
                    if let Some(ui) = &mut viewer.ui {
                        ui.tools.notice = Some((message, Instant::now() + Duration::from_secs(7)));
                    }
                    viewer.window.request_redraw();
                }
                return;
            }
            Event::Update(notice) => {
                self.updater.receive(notice);
                self.show_update_state();
                return;
            }
        };
        self.loading = false;
        let reload = self.reload_in_progress.take();
        let Some(viewer) = self.viewer.as_mut() else { return; };
        if let Some(ui) = &mut viewer.ui { ui.tools.bar.loading = false; }
        if reload == Some(true) && viewer.ui.as_ref().is_some_and(|ui| ui.tools.markup.unsaved()) {
            self.pending_change = loaded.model_stamp;
            viewer.window.set_title(&format!("VTX  ·  {}", viewer.name));
            viewer.set_activity(ui::Activity::Idle);
            return;
        }
        match loaded.result {
            Ok(scene) => {
                if reload.is_none() && (viewer.scene.is_some() || viewer.pcb.is_some()) && viewer.ui.is_some() {
                    if let Some(path) = self.current_file.take() { viewer.park_for_open(path,self.current_stamp.take()); }
                }
                viewer.renderer.set_markers(&[]);
                viewer.journal = Default::default();
                viewer.set_activity(ui::Activity::Idle);
                viewer.window.set_title(&format!("VTX  ·  {}", loaded.name));
                viewer.name = loaded.name.clone();
                let old_scene = viewer.scene.as_ref().filter(|_| reload.is_some());
                let restore_camera = old_scene.is_some_and(|old| old.plan_view == scene.plan_view);
                let same_revision = reload.is_some() && loaded.model_stamp.is_some()
                    && loaded.model_stamp == self.current_stamp;
                let review_section = restore_camera && viewer.ui.as_ref().is_some_and(|ui| ui.tools.section);
                let review_plane = viewer.ui.as_ref().map(|ui| ui.tools.section_settings());
                if let Some(old) = old_scene.filter(|_| same_revision) {
                    let hidden = old.parts_review.hidden_ids();
                    if !hidden.is_empty() {
                        scene.parts_review.restore_hidden(&scene, &hidden);
                    }
                }
                self.current_file = Some(loaded.path.clone());
                self.current_stamp = loaded.model_stamp;
                viewer.camera.clip = [0.; 4];
                if !restore_camera || scene.explosion.is_none() {
                    viewer.camera.explode = 0.;
                    viewer.camera.legacy_explode = false;
                }
                viewer.interaction.reset();
                let z_up = viewer.ui.as_ref().is_some_and(|ui| ui.tools.preferences.store.prefs().z_up);
                let default_base = axes::default_for(&loaded.path, z_up);
                if reload.is_none() {
                    viewer.camera.base = axes::load(&loaded.path, default_base);
                }
                viewer.saved_base = viewer.camera.base;
                if let Some(ui) = &mut viewer.ui {
                    let parts_open = ui.tools.parts_open;
                    let markup = same_revision.then(|| std::mem::take(&mut ui.tools.markup));
                    let history = same_revision.then(|| (std::mem::take(&mut ui.tools.history), ui.tools.source_units, ui.tools.inches));
                    let mut recent = std::mem::take(&mut ui.tools.recent);
                    let preferences = std::mem::take(&mut ui.tools.preferences);
                    let prefs = preferences.store.prefs();
                    if reload.is_none() {
                        viewer.camera.style = prefs.display_style;
                        viewer.camera.section_volume = Default::default();
                        if prefs.remember_files { recent.remember(&loaded.path); }
                    }
                    ui.tools = ui::Tools::default();
                    ui.tools.default_base = default_base;
                    ui.tools.apply_units(prefs);
                    if let Some((mut measurements, source, inches)) = history {
                        measurements.clear_current();
                        ui.tools.history = measurements;
                        ui.tools.source_units = source;
                        ui.tools.inches = inches;
                    }
                    ui.tools.preferences = preferences;
                    ui.tools.recent = recent;
                    ui.tools.parts_open = parts_open;
                    if review_section {
                        if let Some(plane) = review_plane {
                            ui.tools.restore_section(plane);
                        }
                    }
                    if let Some(markup) = markup {
                        ui.tools.markup = markup;
                        ui.tools.markup.placing = false;
                    } else {
                        ui.tools.markup.set_model(loaded.path, loaded.model_stamp);
                        if let Some((pins, units, _)) = pin_cache::load(&ui.tools.markup) {
                            ui.tools.history.restore(pins);
                            ui.tools.source_units = units;
                        }
                    }
                }
                if let Some(old) = old_scene.filter(|_| restore_camera) {
                    let scale = scene.diameter / old.diameter;
                    viewer.camera.zoom = (viewer.camera.zoom * scale).clamp(0.05, 30.);
                    for axis in 0..3 {
                        viewer.camera.pan[axis] += old.center[axis] - scene.center[axis];
                    }
                } else {
                    viewer.camera.fit(&scene, viewer.aspect());
                }
                viewer.scene = Some(scene);
                if let Some(quad) = &mut viewer.quad { quad.reset(); }
                viewer.first_frame = Some(loaded.started);
                // A hidden Windows child receives no WM_PAINT. Present its
                // first complete scene explicitly, then reveal it over the
                // saved image without a blank loading frame.
                #[cfg(windows)]
                if viewer.embedded.is_some() {
                    if let Err(error) = viewer.redraw() {
                        self.fatal = Some(error.into());
                        event_loop.exit();
                    }
                }
                viewer.scene_dirty = true;
                viewer.window.request_redraw();
                if let (Some(hot), Some(path)) = (&mut self.hot, &self.current_file) {
                    hot.loaded(path, viewer);
                }
                viewer.refresh_tabs();
                viewer.observe();
                viewer.reveal_now();
                if self.watch_enabled {
                    self.reset_watch();
                }
            }
            Err(error) => {
                if self.preview.is_some() {
                    self.fatal = Some(Box::new(error));
                    event_loop.exit();
                } else {
                    viewer.open_failed(&loaded.name, &error.message);
                    viewer.reveal_now();
                }
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if event_loop.exiting() { return; }
        if let Some(watch) = self.viewer.as_mut().and_then(Viewer::sync_settings) {
            self.watch_enabled = watch;
            self.reset_watch();
        }
        let automatic = self.viewer.as_ref().and_then(|v| v.applied.as_ref()).is_some_and(|p| p.auto_check);
        if let Some(viewer) = &mut self.viewer {
            if viewer.reveal.is_some_and(|at| at <= Instant::now()) {
                viewer.reveal_now();
            }
        }
        if let (Some(hot), Some(viewer)) = (&mut self.hot, &self.viewer) {
            if viewer.reveal.is_none() {
                hot.persist(viewer, self.current_file.as_deref());
            }
        }
        // Serialize imports so a group of dropped files cannot start competing GPU uploads.
        while !self.loading {
            let Some(path) = self.queued.pop_front() else { break };
            self.open(path);
        }
        if self.pending_change.is_some() {
            self.reload(true);
        }
        let first_view = self.viewer.as_ref().is_some_and(|v| {
            v.ui.is_some() && v.reveal.is_none() && v.first_frame.is_none()
        }) && !self.loading;
        let manual = self
            .viewer
            .as_mut()
            .and_then(|v| v.ui.as_mut())
            .is_some_and(|ui| std::mem::take(&mut ui.update_check));
        if first_view && (manual || (automatic && self.updater.automatic_due())) {
            let proxy = self.proxy.clone();
            self.updater.check(manual, move |notice| {
                let _ = proxy.send_event(Event::Update(notice));
            });
            self.show_update_state();
        }
        let restart = self
            .viewer
            .as_mut()
            .and_then(|v| v.ui.as_mut())
            .is_some_and(|ui| std::mem::take(&mut ui.update_restart));
        if restart {
            if self.viewer.as_ref().is_some_and(|v| !v.confirm_all()) {
                return;
            }
            let args = self
                .current_file
                .as_ref()
                .map(|p| vec![p.as_os_str().to_owned()])
                .unwrap_or_default();
            match self.updater.apply_on_exit(true, args) {
                Ok(()) => {
                    event_loop.exit();
                    return;
                }
                Err(error) => {
                    self.updater.state.message = error;
                    self.show_update_state();
                }
            }
        }
        let mut deadline = None;
        if let Some(viewer) = &mut self.viewer {
            if viewer.ui.is_some() {
                if !viewer.comparing() {
                    viewer.poll_features();
                    viewer.poll_pick();
                    viewer.poll_inspect();
                }
                if viewer.capture.busy() {
                    let ui = viewer.ui.as_mut().unwrap();
                    if let Some(status) = viewer.capture.poll(&viewer.renderer.uploader.device, &ui.ctx) {
                        ui.tools.notice = Some((status, Instant::now() + Duration::from_secs(3)));
                        viewer.window.request_redraw();
                    }
                }
                if viewer.ui.as_ref().is_some_and(|ui| !hover_allowed(&ui.tools)) {
                    viewer.interaction.cancel_hover(None);
                }
                viewer.search_hover();
                if viewer.ui_repaint.is_some_and(|at| at <= Instant::now()) {
                    viewer.ui_repaint = None;
                    viewer.window.request_redraw();
                }
                // A one-pixel pick completes in well under a millisecond, so a
                // coarse poll would dominate hover latency.
                deadline = if viewer.interaction.pick.is_some() {
                    Some(Instant::now() + Duration::from_millis(2))
                } else if viewer.interaction.feature_job.is_some() || viewer.interaction.inspecting.is_some() || viewer.capture.busy() {
                    Some(Instant::now() + Duration::from_millis(8))
                } else {
                    [viewer.ui_repaint, viewer.interaction.hover_due].iter().flatten().min().copied()
                };
            }
            #[cfg(windows)]
            if let Some(preview) = &viewer.embedded {
                if !preview.alive() {
                    event_loop.exit();
                    return;
                }
                viewer.save_snapshot();
                let delay = if viewer.snapshot.is_some() { 16 } else { 500 };
                deadline = Some(Instant::now() + Duration::from_millis(delay));
            }
        }
        let reveal = self.viewer.as_ref().and_then(|v| v.reveal);
        let hot = self.hot.as_ref().and_then(hot::Hot::deadline);
        let settings = self.viewer.as_ref().filter(|v| v.ui.is_some()).map(|v| v.settings_due);
        let update = automatic.then(|| self.updater.deadline()).flatten();
        let deadline = [deadline, update, reveal, hot, settings].iter().flatten().min().copied();
        event_loop.set_control_flow(deadline.map_or(
            winit::event_loop::ControlFlow::Wait,
            winit::event_loop::ControlFlow::WaitUntil,
        ));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        // Pointer motion alone changes nothing a hot session records; a
        // drag it drives is followed by a frame.
        if !matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::AxisMotion { .. }) {
            trace(format_args!("event {event:?}"));
            if let Some(hot) = &mut self.hot {
                hot.changed();
            }
        }
        if let WindowEvent::KeyboardInput { event: key, .. } = &event {
            use winit::keyboard::{Key, NamedKey};
            if key.state.is_pressed() && !key.repeat {
                if key.logical_key == Key::Named(NamedKey::Escape) {
                    self.cancel_pcb();
                }
                // Handle the document shortcut before egui treats Tab as
                // focus traversal, including while a PCB import is pending.
                if key.logical_key == Key::Named(NamedKey::Tab) && self.cycle_tab() {
                    return;
                }
            }
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        if viewer.window.id() != id {
            return;
        }
        if matches!(event, WindowEvent::CloseRequested) {
            if self.exporting {
                if let Some(ui) = &mut viewer.ui {
                    ui.tools.notice = Some(("Please wait for export to finish before closing".into(), Instant::now() + Duration::from_secs(5)));
                }
                viewer.window.request_redraw();
                return;
            }
            if !viewer.confirm_all() { return; }
            event_loop.exit();
            viewer.window.set_visible(false);
            viewer.interaction.reset();
            cad_import::shutdown();
            if self.preview.is_none() {
                if let Err(error) = self.updater.apply_on_exit(false, Vec::new()) {
                    eprintln!("VTX: {error}");
                }
            }
            return;
        }
        if let WindowEvent::KeyboardInput {event: key, ..} = &event {
            use winit::keyboard::{Key, NamedKey};
            if viewer.pcb.is_none() && key.state.is_pressed() && !key.repeat {
                if let Some(ui) = &mut viewer.ui {
                    if key.logical_key == Key::Named(NamedKey::F11)
                        || (ui.tools.focused() && key.logical_key == Key::Named(NamedKey::Escape)) {
                        ui.tools.toggle_focus();
                        viewer.interaction.cancel_pick();
                        viewer.interaction.cancel_hover(Some(&mut ui.tools));
                        ui.tools.cancel_pending();
                        viewer.window.request_redraw();
                        return;
                    }
                }
            }
        }
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            viewer.modifiers = modifiers.state();
        }
        if let Some(ui) = &mut viewer.ui {
            let response = ui.event(&viewer.window, &event);
            if ui::schedule_repaint(&event, response.repaint) {
                viewer.window.request_redraw();
            }
            // Always track the cursor when crossing UI boundaries, and end a
            // canvas drag even if its release happens over a tool panel.
            if response.consumed && !matches!(&event, WindowEvent::CursorMoved { .. }) {
                if matches!(
                    &event,
                    WindowEvent::MouseInput {
                        state: ElementState::Released,
                        ..
                    }
                ) {
                    viewer.dragging = None;
                    viewer.interaction.press = None;
                    viewer.interaction.right_press = None;
                }
                return;
            }
        }
        // The PCB canvas owns pointer input via egui, not the CAD orbit/picker.
        if viewer.pcb.is_some() && matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. }) {
            return;
        }
        match event {
            WindowEvent::DroppedFile(path) => {
                if self.preview.is_none() {
                    self.open(path)
                }
            }
            WindowEvent::Resized(size) => viewer.resize(size),
            WindowEvent::RedrawRequested => match {
                // PCB imports can be interrupted by selecting another tab.
                if let Some(ui)=&mut viewer.ui { ui.tools.bar.loading=self.loading && !self.pcb_loader.pending(); }
                viewer.redraw()
            } {
                Ok(()) => (),
                Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                    viewer.resize(viewer.window.inner_size());
                }
                Err(wgpu::SurfaceError::Timeout) => viewer.window.request_redraw(),
                Err(error) => {
                    self.fatal = Some(error.into());
                    event_loop.exit();
                }
            },
            WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed() && !event.repeat =>
            {
                use winit::keyboard::{Key, NamedKey};
                if self.preview.is_none() {
                    let key = event.logical_key.as_ref();
                    let command = viewer.modifiers.control_key() || viewer.modifiers.super_key();
                    if viewer.comparing() {
                        match key {
                            Key::Named(NamedKey::Escape) => self.tab_action(tabs::Action::Finish),
                            Key::Character(k) if !command && k.eq_ignore_ascii_case("f") => viewer.frame_scene(),
                            _ => (),
                        }
                        return;
                    }
                    if command && !viewer.modifiers.alt_key() {
                        if let Some(ui) = &viewer.ui {
                            let bar = &ui.tools.bar;
                            let shift = viewer.modifiers.shift_key();
                            let action = match key {
                                Key::Character(k) if k.eq_ignore_ascii_case("w") => Some(tabs::Action::Close(bar.active)),
                                Key::Character(k) if k.eq_ignore_ascii_case("z") => Some(tabs::Action::Undo(shift)),
                                Key::Character(k) if k.eq_ignore_ascii_case("y") => Some(tabs::Action::Undo(true)),
                                _ => None,
                            };
                            if let Some(action) = action { self.tab_action(action); return; }
                        }
                    }
                    if let (Some(ui), Some(scene), Key::Character(key)) = (&mut viewer.ui, &viewer.scene, event.logical_key.as_ref()) {
                        use selection::Action::*;
                        let modifiers = viewer.modifiers;
                        let key = key.to_ascii_lowercase();
                        if modifiers.shift_key() && !modifiers.alt_key() && (modifiers.control_key() || modifiers.super_key()) {
                            ui.tools.capture = match key.as_str() {
                                "c" => Some(capture::Request::Copy),
                                "s" => Some(capture::Request::Save),
                                _ => None,
                            };
                        } else if !modifiers.intersects(ModifiersState::CONTROL | ModifiersState::SUPER | ModifiersState::ALT) {
                            let selected = scene.parts_review.state().selected().is_some();
                            let action = match key.as_str() {
                                "h" if modifiers.shift_key() => Some(Restore),
                                "h" if selected => Some(Hide),
                                "i" if selected => Some(Isolate),
                                "t" if selected => Some(Transparent),
                                "f" if selected => Some(Focus),
                                "n" => Some(Normal),
                                _ => None,
                            };
                            if action.is_some() {
                                ui.tools.selection.action = action;
                                viewer.window.request_redraw();
                                return;
                            }
                        }
                    }
                    use file_review::Action;
                    let action = match event.logical_key.as_ref() {
                        Key::Character(key) if key.eq_ignore_ascii_case("r")
                            && (viewer.modifiers.control_key() || viewer.modifiers.super_key()) => {
                            Some(if viewer.modifiers.shift_key() { Action::ToggleWatch } else { Action::Reload })
                        }
                        Key::Named(NamedKey::ArrowLeft) if viewer.modifiers.alt_key() => Some(Action::Previous),
                        Key::Named(NamedKey::ArrowRight) if viewer.modifiers.alt_key() => Some(Action::Next),
                        _ => None,
                    };
                    if let Some(action) = action {
                        self.file_action(action);
                        return;
                    }
                }
                if viewer.pcb.is_some() {
                    if event.logical_key.to_text().and_then(|key| shortcut(key, viewer.modifiers)) == Some(Shortcut::Open) {
                        self.choose_and_open();
                    }
                    return;
                }
                if event.logical_key
                    == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
                {
                    if let Some(ui) = &mut viewer.ui {
                        if ui.tools.selection.dismiss() { viewer.window.request_redraw(); return; }
                        ui.tools.selection.invalidate();
                        ui.tools.inspect.clear();
                        if let Some(scene) = &viewer.scene { scene.parts_review.select(scene, None); }
                        ui.tools.analysis.picking = false;
                        ui.tools.measure = false;
                        ui.tools.section = false;
                        ui.tools.section_pick = false;
                        ui.tools.pending = false;
                        ui.tools.clear();
                        ui.tools.edge_discovery = false;
                        ui.tools.markup.placing = false;
                    }
                    viewer.interaction.cancel_pick();
                    viewer.interaction.cancel_hover(None);
                    viewer.camera.clip = [0.; 4];
                    viewer.scene_dirty = true;
                    viewer.window.request_redraw();
                    return;
                }
                let shortcut = event.logical_key.to_text().and_then(|key| shortcut(key, viewer.modifiers));
                if let Some(shortcut) = shortcut {
                    if shortcut == Shortcut::Measure && viewer.ui.is_some() {
                        let ui = viewer.ui.as_mut().unwrap();
                        ui.tools.markup.placing = false;
                        ui.tools.toggle_measure();
                        viewer.window.request_redraw();
                    } else if shortcut == Shortcut::Section && viewer.ui.is_some() {
                        let ui = viewer.ui.as_mut().unwrap();
                        ui.tools.section = !ui.tools.section;
                        viewer.scene_dirty = true;
                        viewer.window.request_redraw();
                    } else if self.preview.is_some()
                        && matches!(shortcut, Shortcut::Section | Shortcut::Explode)
                    {
                        if let Some(scene) = &viewer.scene {
                            if shortcut == Shortcut::Section && !scene.plan_view && scene.raster_size.is_none() {
                                viewer.camera.clip = if viewer.camera.clip[0] == 0. {
                                    [1., 0., 0., scene.center[0]]
                                } else {
                                    [0.; 4]
                                };
                            } else if shortcut == Shortcut::Explode && scene.explosion.is_some() {
                                viewer.camera.explode = if viewer.camera.explode == 0. { 1. } else { 0. };
                                viewer.camera.frame(scene, viewer.aspect());
                            }
                            viewer.scene_dirty = true;
                            viewer.window.request_redraw();
                        }
                    } else if shortcut == Shortcut::Open
                        && self.preview.is_none()
                        && !self.loading
                    {
                        self.choose_and_open();
                    } else if shortcut == Shortcut::Edges {
                        viewer.camera.edges = !viewer.camera.edges;
                        let edges = viewer.camera.edges;
                        if let Some(ui) = &mut viewer.ui { ui.tools.preferences.store.update(|p| p.edges = edges); }
                        viewer.scene_dirty = true;
                        viewer.window.request_redraw();
                    } else if shortcut == Shortcut::Background {
                        viewer.camera.light_background = !viewer.camera.light_background;
                        let light = viewer.camera.light_background;
                        if let Some(ui) = &mut viewer.ui {
                            ui.tools.preferences.store.update(|p| p.background = if light == !p.dark {
                                settings::Background::Theme
                            } else if light { settings::Background::Light } else { settings::Background::Dark });
                        }
                        viewer.scene_dirty = true;
                        viewer.window.request_redraw();
                    } else if shortcut == Shortcut::Details {
                        if let Some(scene) = &viewer.scene {
                            let mut details = format!(
                                "{} triangles\n{} import warnings\nE: edge outlines | B: light/dark background | R: fit view\n\n",
                                scene.triangles, scene.issues
                            );
                            if scene.diagnostics.is_empty() {
                                details.push_str("No additional import diagnostics.");
                            } else {
                                details.push_str(
                                    &scene
                                        .diagnostics
                                        .iter()
                                        .take(8)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join("\n\n"),
                                );
                                if scene.diagnostics.len() > 8 {
                                    details.push_str(&format!("\n\n{} additional details are available in --check diagnostics.", scene.diagnostics.len() - 8));
                                }
                            }
                            rfd::MessageDialog::new()
                                .set_parent(&*viewer.window)
                                .set_title("VTX model details")
                                .set_description(&details)
                                .show();
                        }
                    } else if shortcut == Shortcut::FourViews {
                        if let Some(ui) = &mut viewer.ui {
                            ui.tools.quad_action = Some(ui::QuadAction::Toggle);
                            viewer.window.request_redraw();
                        }
                    } else if shortcut == Shortcut::Frame {
                        viewer.frame_scene();
                    } else if shortcut == Shortcut::Fit {
                        if let Some(scene) = &viewer.scene {
                            viewer.camera.fit(scene, viewer.aspect());
                        }
                        viewer.scene_dirty = true;
                        viewer.window.request_redraw();
                    }
                }
            }
            WindowEvent::Focused(false) => {
                viewer.interaction.cancel_hover(viewer.ui.as_mut().map(|ui| &mut ui.tools));
                viewer.dragging = None;
                viewer.modifiers = ModifiersState::empty();
                viewer.middle_clicks.clear();
            }
            WindowEvent::CursorLeft { .. } => {
                viewer.cursor = None;
                viewer.interaction.cancel_hover(viewer.ui.as_mut().map(|ui| &mut ui.tools));
                viewer.window.request_redraw();
            }
            WindowEvent::CursorEntered { .. } =>
            {
                #[cfg(windows)]
                if viewer.embedded.is_some() {
                    embedded::EmbeddedPreview::focus_on_hover(&viewer.window);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if viewer.ui.as_ref().is_some_and(|ui| ui.tools.focused()) && button != MouseButton::Middle {return;}
                if viewer.comparing() && button != MouseButton::Middle { return; }
                if state.is_pressed() && viewer.ui.as_mut().is_some_and(|ui| ui.tools.selection.dismiss()) {
                    viewer.window.request_redraw();
                    if button == MouseButton::Left { return; }
                }
                if button == MouseButton::Right && viewer.ui.is_some() {
                    if state.is_pressed() {
                        viewer.interaction.right_press = viewer.cursor;
                    } else if let (Some(start), Some(end)) = (viewer.interaction.right_press.take(), viewer.cursor) {
                        if (start.x - end.x).hypot(start.y - end.y) < 5.
                            && viewer.scene.as_ref().is_some_and(|s| !s.plan_view && s.raster_size.is_none())
                        {
                            let ui = viewer.ui.as_mut().unwrap();
                            viewer.interaction.cancel_pick();
                            viewer.interaction.cancel_hover(Some(&mut ui.tools));
                            ui.tools.cancel_pending();
                            viewer.interaction.menu_at = Some(viewer.pixel(end));
                            viewer.window.request_redraw();
                        }
                    }
                }
                if state.is_pressed() {
                    if let (Some(quad), Some(p)) = (&mut viewer.quad, viewer.cursor) {
                        if let Some((pane, _)) = quad.at([p.x as f32, p.y as f32]) { quad.active = pane; }
                    }
                }
                if button == MouseButton::Left && viewer.quad.is_some() {
                    if state.is_pressed() {
                        viewer.interaction.press = viewer.cursor;
                    } else if let (Some(start), Some(end)) = (viewer.interaction.press.take(), viewer.cursor) {
                        if (start.x - end.x).hypot(start.y - end.y) < 5. && viewer.interaction.pick.is_none() {
                            viewer.interaction.click = Some((viewer.pixel(end), false));
                            viewer.window.request_redraw();
                        }
                    }
                    return;
                }
                if button == MouseButton::Left && viewer.ui.is_some() {
                    if state == ElementState::Pressed {
                        viewer.interaction.press = viewer.cursor;
                        if viewer.scene.as_ref().is_some_and(|s| s.plan_view)
                            && viewer.ui.as_ref().is_some_and(|ui| !ui.tools.measure && !ui.tools.markup.placing)
                        {
                            viewer.dragging = Some(MouseButton::Left);
                        }
                    } else {
                        // A drawing pan ends here even when the pointer left
                        // the window before the release.
                        viewer.dragging = None;
                        let (Some(start), Some(end)) = (viewer.interaction.press.take(), viewer.cursor) else {
                            return;
                        };
                        if viewer.scene.as_ref().is_some_and(|s| s.raster_size.is_some())
                            && viewer.ui.as_ref().is_none_or(|ui| !ui.tools.markup.placing) {
                            return;
                        }
                        if viewer.interaction.hover_pick() {
                            viewer.interaction.pick = None;
                        }
                        if (start.x - end.x).abs() < 5.
                            && (start.y - end.y).abs() < 5.
                            && viewer.interaction.pick.is_none()
                            && viewer.scene.is_some()
                        {
                            viewer.interaction.click = Some((viewer.pixel(end), viewer.modifiers.control_key()));
                            let asks = viewer.asks();
                            if let Some(ui) = viewer.ui.as_mut().filter(|_| !asks) {
                                if !ui.tools.measure && !placing_point(&ui.tools) && !ui.tools.inspect_surface() {
                                    if ui.tools.mode != ui::Mode::Edge {
                                        ui.tools.clear();
                                    }
                                    ui.tools.mode = ui::Mode::Edge;
                                    ui.tools.edge_discovery = true;
                                }
                                ui.tools.pending = true;
                                ui.tools.message.clear();
                            }
                            viewer.interaction.hover_queue = None;
                            viewer.window.request_redraw();
                        }
                    }
                    return;
                }
                if matches!(
                    button,
                    MouseButton::Left | MouseButton::Right | MouseButton::Middle
                ) {
                    if state == ElementState::Pressed {
                        #[cfg(windows)]
                        if viewer.embedded.is_some() {
                            embedded::EmbeddedPreview::focus(&viewer.window);
                        } else {
                            viewer.window.focus_window();
                        }
                        #[cfg(not(windows))]
                        viewer.window.focus_window();
                        viewer.dragging = Some(button);
                        if button == MouseButton::Middle && viewer.modifiers.is_empty() {
                            viewer
                                .middle_clicks
                                .press(viewer.cursor.map(|p| [p.x, p.y]));
                        } else {
                            viewer.middle_clicks.clear();
                        }
                    } else if viewer.dragging == Some(button) {
                        viewer.dragging = None;
                        if button == MouseButton::Middle
                            && viewer.modifiers.is_empty()
                            && viewer.middle_clicks.release(
                                Instant::now(),
                                viewer.cursor.map(|p| [p.x, p.y]),
                                viewer.navigation.double_click_ms,
                            )
                        {
                            viewer.frame_scene();
                        }
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                viewer.interaction.hover_recheck = true;
                #[cfg(windows)]
                if viewer.embedded.is_some() {
                    embedded::EmbeddedPreview::focus_on_hover(&viewer.window);
                }
                viewer.middle_clicks.motion([position.x, position.y]);
                if viewer.dragging.is_some() {
                    viewer.interaction.cancel_hover(viewer.ui.as_mut().map(|ui| &mut ui.tools));
                }
                if let Some(previous) = viewer
                    .cursor
                    .replace(position)
                    .filter(|_| viewer.dragging.is_some())
                {
                    let scene = viewer.scene.as_ref().map(|s| (s.diameter, s.plan_view));
                    if let Some((diameter, plan_view)) = scene {
                        let size = viewer.navigation_size();
                        let delta = [
                            (position.x - previous.x) as f32,
                            (position.y - previous.y) as f32,
                        ];
                        let Some(drag) = navigation::drag(viewer.dragging, viewer.modifiers, plan_view) else { return };
                        let speed = viewer.navigation.rotate_speed;
                        let pane = viewer.quad.as_ref().map(|quad| quad.active);
                        viewer.navigate(pane, |camera, pane| match drag {
                            navigation::Drag::Zoom => camera.zoom_at(-delta[1] * 0.01, None, diameter, size),
                            // Turning a drawing view would break its name; slide it instead.
                            navigation::Drag::Orbit | navigation::Drag::Roll if pane != quad::FREE => {
                                camera.pan_by(delta, diameter, size)
                            }
                            navigation::Drag::Orbit => camera.orbit(delta, speed),
                            navigation::Drag::Pan => camera.pan_by(delta, diameter, size),
                            navigation::Drag::Roll => camera.roll(delta[0], speed),
                        });
                    }
                }
                viewer.queue_hover(std::time::Duration::ZERO, false);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(position) => position.y as f32 / 40.0,
                };
                if let Some(diameter) = viewer.scene.as_ref().map(|s| s.diameter) {
                    let size = viewer.navigation_size();
                    let pointer = viewer.cursor.map(|p| [p.x as f32, p.y as f32]);
                    let pane = viewer.quad.as_ref().zip(pointer).and_then(|(quad, p)| quad.at(p));
                    let anchor = if viewer.navigation.zoom_about_center { None } else if viewer.quad.is_some() {
                        pane.map(|(_, local)| local)
                    } else {
                        let offset = (viewer.config.width - size[0]) as f32;
                        pointer.map(|[x, y]| [if x >= offset { x - offset } else { x }, y])
                    };
                    let exponent = viewer.navigation.wheel_exponent(lines);
                    viewer.navigate(pane.map(|(pane, _)| pane), |camera, _| camera.zoom_at(exponent, anchor, diameter, size));
                }
                // Zoom is anchored at the pointer, so the edge under it usually
                // stays under it. The frame rechecks rather than drops the
                // highlight; search again once the wheel settles, not every notch.
                viewer.queue_hover(WHEEL_SETTLE, true);
                viewer.window.request_redraw();
            }
            _ => (),
        }
        if let Some(viewer) = &mut self.viewer {
            if let Some(action) = viewer.ui.as_mut().and_then(|ui| ui.tools.bar.action.take()) {
                self.tab_action(action);
                return;
            }
            viewer.markup_action();
            let size = viewer.size();
            if let Some(ui) = &mut viewer.ui {
                if let Some(path) = ui.tools.recent_open.take() {
                    self.open(path);
                    return;
                }
                if let (Some(pdf), Some(scene)) = (ui.tools.report.take(), &viewer.scene) {
                    if let Err(error) = viewer.capture.report(pdf, &viewer.renderer, scene, &viewer.camera, size, &viewer.name, &ui.tools) {
                        ui.tools.notice = Some((error.to_string(), Instant::now() + Duration::from_secs(4)));
                        viewer.window.request_redraw();
                    }
                }
                if let (Some((ext, unit)), Some(scene)) = (ui.tools.export_target.take(), &viewer.scene) {
                    let message = if self.exporting {
                        Some("Another export is in progress".to_owned())
                    } else if let Some(path) = export::choose(&viewer.name, ext) {
                        let gpu = viewer.renderer.uploader.clone();
                        let proxy = self.proxy.clone();
                        let start = export::Job::capture(scene, &gpu, &path, Some(ext), unit).and_then(|job| {
                            std::thread::Builder::new().name("export".into()).spawn(move || {
                                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.save(&gpu, &path)));
                                let message = match result {
                                    Ok(Ok(_)) => format!("Exported {}", path.display()),
                                    Ok(Err(e)) => format!("Export failed: {e}"),
                                    Err(_) => "Export failed unexpectedly".to_string(),
                                };
                                let _ = proxy.send_event(Event::Exported(message));
                            }).map_err(|e| e.to_string())
                        });
                        self.exporting = start.is_ok();
                        Some(match start {
                            Ok(_) => "Exporting model…".to_string(),
                            Err(e) => format!("Export failed: {e}"),
                        })
                    } else { None };
                    if let Some(text) = message {
                        ui.tools.notice = Some((text, Instant::now() + Duration::from_secs(7)));
                        viewer.window.request_redraw();
                    }
                }
                if let (Some(request), Some(scene)) = (ui.tools.capture.take(), &viewer.scene) {
                    if let Err(error) = viewer.capture.start(request, &viewer.renderer, scene, &viewer.camera, size) {
                        ui.tools.notice = Some((error.to_string(), Instant::now() + Duration::from_secs(3)));
                        viewer.window.request_redraw();
                    }
                }
            }
            if let Some(action) = viewer.ui.as_mut().and_then(|ui| ui.tools.file_action.take()) {
                self.file_action(action);
                return;
            }
            if viewer
                .ui
                .as_mut()
                .is_some_and(|ui| std::mem::take(&mut ui.tools.open))
            {
                self.choose_and_open();
            }
        }
    }
}

pub fn run() -> Result<()> {
    updates::startup();
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    // Apply policy before any loader can run, including CLI and preview modes.
    step_cache::enable(settings::Store::cache_enabled());
    let mut arg = |usage: &'static str| args.next().ok_or(usage);
    let (startup, hot, preview) = match first.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--clear-step-cache") => {
            step_cache::clear()?;
            println!("Cleared local STEP cache");
            return Ok(());
        }
        Some(command) if cli::handles(command) => {
            let command = command.to_owned();
            std::process::exit(cli::run(&command, args));
        }
        Some("--version") => {
            println!("VTX {}", updates::VERSION);
            return Ok(());
        }
        Some("--open-with-types") => {
            updates::open_with_types().for_each(|ext| println!("{ext}"));
            return Ok(());
        }
        Some("--update-smoke") => {
            let path = arg("Usage: vtx --update-smoke LOCAL_FEED [--apply]")?;
            let apply = args.next().is_some_and(|s| s == "--apply");
            return updates::smoke(Path::new(&path), apply).map_err(Into::into);
        }
        Some("--saved-preview") => {
            let path = arg("Usage: vtx --saved-preview MODEL OUTPUT.png")?;
            let output = arg("Missing preview output path")?;
            return crate::solidworks::saved_preview(Path::new(&path), Path::new(&output));
        }
        Some("--preview") => {
            let path = arg("Usage: vtx --preview MODEL OUTPUT.png")?;
            let output = arg("Missing preview output path")?;
            let allow_incomplete = args.next().is_some_and(|s| s == "--allow-incomplete-decals");
            return render::preview(Path::new(&path), Path::new(&output), allow_incomplete);
        }
        Some("--check") => {
            let path = arg("Usage: vtx --check MODEL [SCREENSHOT.png]")?;
            let screenshot = args.next();
            return render::check(Path::new(&path), screenshot.as_deref().map(Path::new));
        }
        Some("--bench-open") => {
            return render::bench_open(&args.map(PathBuf::from).collect::<Vec<_>>());
        }
        #[cfg(all(feature = "packaged-desktop", not(test)))]
        Some(flag @ ("--bench-stability" | "--ui-check")) => {
            return Err(format!("{flag} is unavailable in packaged builds; use a developer build").into());
        }
        #[cfg(any(test, not(feature = "packaged-desktop")))]
        Some("--bench-stability") => {
            return render::bench_stability(&args.map(PathBuf::from).collect::<Vec<_>>());
        }
        #[cfg(any(test, not(feature = "packaged-desktop")))]
        Some("--ui-check") => {
            let model = arg("Usage: vtx --ui-check MODEL OUTPUT.png [clean|measure|section|section-face|ortho|explode|markup|panels]")?;
            let output = arg("Missing UI screenshot output")?;
            let mode = args.next().unwrap_or_else(|| "clean".into());
            return render::inspect_check(Path::new(&model), Path::new(&output), &mode.to_string_lossy());
        }
        Some("--hot-in" | "--hot-out") => {
            let (hot, model) = hot::Hot::from_args(first.unwrap(), &mut args)?;
            (model, Some(hot), None)
        }
        Some("--explorer-preview") => {
            #[cfg(not(windows))]
            return Err("Embedded Explorer preview requires Windows".into());
            #[cfg(windows)]
            {
                let parent = arg("Missing Explorer preview owner")?.to_string_lossy().parse::<usize>()?;
                let model = arg("Missing Explorer model path")?;
                let preview = embedded::EmbeddedPreview::new(parent, args.next().map(PathBuf::from))?;
                (Some(PathBuf::from(model)), None, Some(preview))
            }
        }
        // Never open a window for a mistyped option.
        Some(flag) if flag.starts_with('-') && !Path::new(flag).exists() => {
            return Err(format!("Unknown option {flag}. Run vtx --help").into());
        }
        _ => (first.map(PathBuf::from), None, None),
    };
    let mut builder = EventLoop::<Event>::with_user_event();
    #[cfg(windows)]
    if preview.is_some() {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        builder.with_dpi_aware(false);
    }
    let event_loop = builder.build()?;
    let mut app = App::new(event_loop.create_proxy(), startup, hot, preview);
    if app.hot.is_none() && app.preview.is_none() {
        app.queued.extend(args.map(PathBuf::from));
    }
    event_loop.run_app(&mut app)?;
    app.fatal.map_or(Ok(()), Err)
}

impl App {
    fn new(proxy: EventLoopProxy<Event>, startup: Option<PathBuf>, hot: Option<hot::Hot>, preview: Option<Preview>) -> Self {
        Self {
            proxy,
            exporting: false,
            viewer: None,
            startup,
            queued: Default::default(),
            loading: false,
            pcb_loader: Default::default(),
            fatal: None,
            preview,
            updater: updates::Controller::default(),
            current_file: None,
            current_stamp: None,
            reload_in_progress: None,
            watch_enabled: false,
            watch: None,
            watch_generation: 0,
            pending_change: None,
            folder_scan: false,
            hot,
        }
    }
}
