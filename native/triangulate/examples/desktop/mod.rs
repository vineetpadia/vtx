mod camera;
mod cad_import;
mod edges;
mod explode;
#[cfg(windows)]
mod embedded;
mod features;
mod file_review;
mod hot;
mod model;
mod markup;
mod navigation;
mod parts;
mod picking;
mod render;
mod saved_image;
mod ui;
mod section;
mod ui_gpu;
mod updates;

// A surface pick must use the literal pointer pixel, never an edge-snapped
// candidate left over from measurement or automatic edge discovery.
fn edge_pick_enabled(tools: &ui::Tools) -> bool {
    tools.mode == ui::Mode::Edge && !tools.markup.placing
        && !(tools.section && tools.section_pick)
}

fn canvas_pick_enabled(tools: &ui::Tools) -> bool {
    tools.measure || tools.edge_discovery || tools.markup.placing
        || (tools.section && tools.section_pick)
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

struct Loaded {
    name: String,
    path: PathBuf,
    model_stamp: Option<(u64, std::time::SystemTime)>,
    started: Instant,
    result: std::result::Result<Scene, ImportError>,
}
enum Event {
    Loaded(Loaded),
    Update(updates::Notice),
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

struct Viewer {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    depth: wgpu::TextureView,
    scene: Option<Scene>,
    camera: Camera,
    cursor: Option<PhysicalPosition<f64>>,
    dragging: Option<MouseButton>,
    modifiers: ModifiersState,
    navigation: navigation::Settings,
    middle_clicks: navigation::Clicks,
    first_frame: Option<Instant>,
    /// While the window is still hidden: when to reveal it at the latest.
    reveal: Option<Instant>,
    /// A hot-reloaded window that was maximized, maximized once revealed.
    maximize_on_reveal: bool,
    ui: Option<ui::Ui>,
    ui_enabled: bool,
    ui_repaint: Option<Instant>,
    name: String,
    model_identity: Option<(PathBuf, Option<file_review::Stamp>)>,
    scene_dirty: bool,
    picker: Option<picking::Picker>,
    pending_pick: Option<picking::Pending>,
    pick_context: Option<ui::PickContext>,
    feature_job: Option<features::Job>,
    screen_edges: Option<edges::ScreenEdges>,
    hover_due: Option<Instant>,
    hover_recheck: bool,
    hover_at: Option<[u32; 2]>,
    hover_queue: Option<edges::Candidate>,
    pending_hover: Option<edges::Candidate>,
    click_candidate: Option<edges::Candidate>,
    pick_additive: bool,
    pick_at: Option<[u32; 2]>,
    measure_click: Option<PhysicalPosition<f64>>,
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
        preview_parent: Option<usize>,
        cache: Option<PathBuf>,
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
            .with_visible(preview_parent.is_some());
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
        let embedded = preview_parent
            .map(|parent| embedded::EmbeddedPreview::new(parent, cache))
            .transpose()?;
        #[cfg(windows)]
        let attributes = if let Some(preview) = &embedded {
            preview.attributes(attributes)?
        } else {
            attributes
        };
        #[cfg(not(windows))]
        let _ = (preview_parent, cache);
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
        let ui_enabled = preview_parent.is_none();
        let ui = ui_enabled.then(|| {
            let mut ui = ui::Ui::new(&window, &renderer.uploader.device, config.format);
            if let Some(name) = opening {
                ui.activity = ui::Activity::opening(name);
            }
            ui
        });
        // Measured from GPU readiness: the model import runs in parallel.
        let reveal = (preview_parent.is_none()).then(|| Instant::now() + grace);
        window.request_redraw();
        Ok(Self {
            window,
            surface,
            config,
            renderer,
            depth,
            scene: None,
            camera: Camera::default(),
            cursor: None,
            dragging: None,
            modifiers: ModifiersState::empty(),
            navigation: navigation::Settings::load(),
            middle_clicks: navigation::Clicks::default(),
            first_frame: None,
            reveal,
            maximize_on_reveal: rect.is_some_and(|rect| rect.maximized),
            ui,
            ui_enabled,
            ui_repaint: None,
            name: "Open a model".into(),
            model_identity: None,
            scene_dirty: true,
            picker: None,
            pending_pick: None,
            pick_context: None,
            feature_job: None,
            screen_edges: None,
            hover_due: None,
            hover_recheck: false,
            hover_at: None,
            hover_queue: None,
            pending_hover: None,
            click_candidate: None,
            pick_additive: false,
            pick_at: None,
            measure_click: None,
            #[cfg(windows)]
            embedded,
            #[cfg(windows)]
            preview_child: None,
            #[cfg(windows)]
            snapshot: None,
        })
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
    /// around a camera step, reads as a flash.
    fn revalidate_hover(&mut self) {
        let (Some(ui), Some(scene)) = (self.ui.as_mut(), self.scene.as_ref()) else {
            return;
        };
        let Some(feature) = &ui.tools.hovered else {
            return;
        };
        // Slightly wider than the pick radius, so the highlight does not
        // toggle while the pointer sits on the boundary.
        let reach = HOVER_KEEP_RADIUS * self.window.scale_factor();
        let size = [self.config.width, self.config.height];
        let camera = &self.camera;
        let keep = self.cursor.is_some_and(|p| {
            edges::screen_distance(feature, camera, scene, size, [p.x, p.y]) <= reach
        });
        if !keep {
            ui.tools.hovered = None;
            self.window.request_redraw();
        }
    }

    fn queue_hover(&mut self, delay: std::time::Duration, restart: bool) {
        if self.ui.is_none() || self.scene.is_none() || self.dragging.is_some()
            || self.scene.as_ref().is_some_and(|s| s.raster_size.is_some()) {
            return;
        }
        if let Some(p) = self.cursor {
            let ui = self.ui.as_mut().unwrap();
            if ui.tools.markup.placing || (ui.tools.section && ui.tools.section_pick) {
                self.hover_due = None;
                self.hover_queue = None;
                return;
            }
            if ui.ctx.is_pointer_over_area() {
                self.hover_due = None;
                self.hover_at = None;
                ui.tools.hovered = None;
                return;
            }
            if ui.tools.measure && !matches!(ui.tools.mode, ui::Mode::Edge | ui::Mode::Diameter) {
                return;
            }
            ui.tools.edge_discovery = true;
            self.hover_at = Some([
                p.x.clamp(0., self.config.width.saturating_sub(1) as f64) as u32,
                p.y.clamp(0., self.config.height.saturating_sub(1) as f64) as u32,
            ]);
            let due = Instant::now() + delay;
            if restart {
                self.hover_due = Some(due);
            } else {
                self.hover_due.get_or_insert(due);
            }
        }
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
        let ui_frame = if let Some(ui) = &mut self.ui {
            Some(ui.begin(
                Some(&self.window),
                self.scene.as_ref(),
                &mut self.camera,
                [self.config.width, self.config.height],
                &self.name,
            ))
        } else {
            None
        };
        if self.scene.as_ref().is_some_and(|scene| scene.parts_review.visibility_revision() != visibility) {
            self.parts_visibility_changed();
        }
        if explode != self.camera.explode || legacy_explode != self.camera.legacy_explode {
            self.feature_job = None;
            self.screen_edges = None;
            self.hover_queue = None;
            self.pending_hover = None;
            self.pending_pick = None;
            self.pick_at = None;
            self.pick_context = None;
            if let Some(ui) = &mut self.ui {
                ui.tools.indexing = false;
            }
        }
        if placing != self.ui.as_ref().map(|ui| (ui.tools.markup.placing, ui.tools.section && ui.tools.section_pick)) {
            self.pending_pick = None;
            self.pending_hover = None;
            self.pick_at = None;
            self.pick_context = None;
            self.hover_due = None;
            self.hover_at = None;
            self.hover_queue = None;
        }
        if ui_frame.as_ref().is_some_and(|frame| frame.changed) {
            self.scene_dirty = true;
        }
        let mut encoder = self
            .renderer
            .uploader
            .device
            .create_command_encoder(&Default::default());
        if self.scene_dirty || !self.renderer.present_cached(&mut encoder, &view) {
            self.renderer.draw(
                &mut encoder,
                &view,
                &self.depth,
                self.scene.as_ref(),
                &self.camera,
                self.config.width as f32 / self.config.height as f32,
                [self.config.width, self.config.height],
            );
            self.scene_dirty = false;
        }
        if let (Some(ui), Some(ui_frame)) = (&mut self.ui, &ui_frame) {
            ui.paint(
                &self.renderer.uploader.device,
                &self.renderer.uploader.queue,
                &mut encoder,
                &view,
                [self.config.width, self.config.height],
                ui_frame,
            );
        }
        self.renderer.uploader.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        frame.present();
        trace(format_args!(
            "present scene={} ui={} {}x{} cpu={:.2}ms",
            self.scene.is_some(),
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
            self.ui_repaint =
                (delay < std::time::Duration::from_secs(2)).then(|| Instant::now() + delay);
            ui.finish(&self.window, frame);
        }
        // egui's hit regions reflect the current pointer only after this
        // frame. Recheck a move once, without scheduling an idle hover loop.
        if std::mem::take(&mut self.hover_recheck) {
            self.queue_hover(std::time::Duration::ZERO, false);
        }
        if let (Some(at), Some(scene)) = (self.pick_at.take(), &self.scene) {
            trace(format_args!("begin canvas pick {at:?} section={:?}", self.ui.as_ref().map(|ui| (ui.tools.section_pick, ui.tools.serial))));
            self.pick_context = Some(ui::PickContext {
                camera: self.camera.clone(),
                size: [self.config.width, self.config.height],
                at,
                serial: self.ui.as_ref().map_or(0, |ui| ui.tools.serial),
                additive: self.pick_additive,
            });
            self.click_candidate = None;
            if let Some(index) = self
                .ui
                .as_ref()
                .and_then(|ui| ui.tools.index.as_ref())
                .filter(|_| {
                    self.ui
                        .as_ref()
                        .is_some_and(|ui| edge_pick_enabled(&ui.tools))
                })
            {
                let size = [self.config.width, self.config.height];
                if self
                    .screen_edges
                    .as_ref()
                    .is_none_or(|cache| !cache.matches(&self.camera, size))
                {
                    self.screen_edges =
                        Some(edges::ScreenEdges::new(index, &self.camera, scene, size));
                }
                self.click_candidate = self.screen_edges.as_ref().unwrap().nearest(
                    index,
                    at,
                    10. * self.window.scale_factor(),
                    false,
                    scene,
                    &self.camera,
                );
            }
            if self.picker.is_none() {
                self.picker = Some(picking::Picker::new(&self.renderer));
            }
            self.pending_pick = Some(self.picker.as_ref().unwrap().begin(
                &self.renderer,
                scene,
                [self.config.width, self.config.height],
                self.click_candidate.as_ref().map_or(at, |c| c.at),
            ));
            self.pending_hover = None;
        } else if self.pending_pick.is_none() {
            if let (Some(candidate), Some(scene)) = (self.hover_queue.take(), &self.scene) {
                let size = [self.config.width, self.config.height];
                if candidate.view == edges::key(&self.camera, size) {
                    if self.picker.is_none() {
                        self.picker = Some(picking::Picker::new(&self.renderer));
                    }
                    self.pending_pick = Some(self.picker.as_ref().unwrap().begin(
                        &self.renderer,
                        scene,
                        size,
                        candidate.at,
                    ));
                    self.pending_hover = Some(candidate);
                    self.pick_context = None;
                }
            }
        }
        #[cfg(windows)]
        if self.embedded.is_some() {
            embedded::EmbeddedPreview::presented_zoom(&self.window, self.camera.zoom);
        }
        if let Some(started) = self.first_frame.take() {
            if std::env::var_os("STEPFLASH_PROFILE").is_some() {
                eprintln!(
                    "vtx_first_present_ms={:.3}",
                    started.elapsed().as_secs_f64() * 1000.0
                );
            }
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
        self.feature_job = None;
        self.screen_edges = None;
        self.hover_due = None;
        self.hover_queue = None;
        self.pending_hover = None;
        self.pending_pick = None;
        self.pick_at = None;
        self.pick_context = None;
        if let Some(ui) = &mut self.ui {
            ui.tools.clear();
            ui.tools.index = None;
            ui.tools.indexing = false;
            ui.tools.index_failed = false;
        }
        self.scene_dirty = true;
        self.window.request_redraw();
    }

    fn confirm_discard_markup(&self) -> bool {
        if !self.ui.as_ref().is_some_and(|ui| ui.tools.markup.unsaved()) {
            return true;
        }
        rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Unsaved annotations")
            .set_description("Discard unsaved annotations?")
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
                    tools.markup.save(&model, &path, &markup::Review::capture(camera, scene))
                        .map(|()| "Review saved.")
                })
            }
            markup::Action::Open => dialog.pick_file().map(|path| {
                tools.markup.load(&model, &path, scene).map(|review| {
                    if let Some(review) = review {
                        review.view.restore(camera);
                        tools.restore_section(review.view.section());
                        scene.parts_review.restore_hidden(scene, &review.hidden_parts);
                        restored = true;
                        "Review loaded."
                    } else {
                        "Annotations loaded."
                    }
                })
            }),
        };
        if let Some(result) = result {
            tools.markup.message = result.map_or_else(|error| error.to_string(), str::to_owned);
        }
        if restored {
            self.parts_visibility_changed();
            self.scene_dirty = true;
        }
        self.window.request_redraw();
    }
}

struct App {
    proxy: EventLoopProxy<Event>,
    viewer: Option<Viewer>,
    startup: Option<PathBuf>,
    loading: bool,
    fatal: Option<Box<dyn Error>>,
    preview_parent: Option<usize>,
    preview_cache: Option<PathBuf>,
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
        let proxy = self.proxy.clone();
        spawn_import(path, uploader, move |loaded| {
            let _ = proxy.send_event(Event::Loaded(loaded));
        })?;
        self.loading = true;
        Ok(())
    }

    fn open(&mut self, path: PathBuf) {
        if self.loading {
            return;
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        if !viewer.confirm_discard_markup() {
            return;
        }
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
        if self.loading {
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
                self.watch_enabled = !self.watch_enabled;
                self.reset_watch();
                if let Some(viewer) = &mut self.viewer {
                    if let Some(ui) = &mut viewer.ui {
                        ui.tools.watch_file = self.watch_enabled;
                    }
                    viewer.window.request_redraw();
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
                self.preview_parent,
                self.preview_cache.clone(),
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
            self.viewer = Some(viewer);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        let loaded = match event {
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
            Event::Update(notice) => {
                self.updater.receive(notice);
                if let Some(viewer) = &mut self.viewer {
                    if let Some(ui) = &mut viewer.ui {
                        ui.update_state = self.updater.state.clone();
                    }
                    viewer.window.request_redraw();
                }
                return;
            }
        };
        self.loading = false;
        let reload = self.reload_in_progress.take();
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        if reload == Some(true) && viewer.ui.as_ref().is_some_and(|ui| ui.tools.markup.unsaved()) {
            self.pending_change = loaded.model_stamp;
            viewer.window.set_title(&format!("VTX  ·  {}", viewer.name));
            viewer.set_activity(ui::Activity::Idle);
            return;
        }
        match loaded.result {
            Ok(scene) => {
                viewer.set_activity(ui::Activity::Idle);
                let mut title = format!("VTX  ·  {}", loaded.name);
                if scene.triangles > 0 {
                    title.push_str(&format!("  ·  {} triangles", scene.triangles));
                }
                if scene.points > 0 {
                    title.push_str(&format!("  ·  {} points", scene.points));
                }
                if scene.lines > 0 {
                    title.push_str(&format!("  ·  {} segments", scene.lines));
                }
                if let Some(notice) = scene.notice {
                    title.push_str("  ·  ");
                    title.push_str(notice);
                }
                if scene.issues > 0 {
                    title.push_str(&format!("  ·  {} import warnings", scene.issues));
                }
                if !scene.diagnostics.is_empty() {
                    title.push_str("  ·  I: details");
                }
                if viewer.ui_enabled {
                    title = format!("VTX  ·  {}", loaded.name);
                }
                viewer.window.set_title(&title);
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
                if viewer.ui_enabled {
                    viewer.model_identity = Some((loaded.path, loaded.model_stamp));
                }
                viewer.camera.clip = [0.; 4];
                if !restore_camera || scene.explosion.is_none() {
                    viewer.camera.explode = 0.;
                    viewer.camera.legacy_explode = false;
                }
                viewer.pending_pick = None;
                viewer.pick_context = None;
                viewer.feature_job = None;
                viewer.screen_edges = None;
                viewer.hover_due = None;
                viewer.hover_at = None;
                viewer.hover_queue = None;
                viewer.pending_hover = None;
                viewer.click_candidate = None;
                viewer.pick_at = None;
                if let Some(ui) = &mut viewer.ui {
                    let parts_open = ui.tools.parts_open;
                    let markup = same_revision.then(|| std::mem::take(&mut ui.tools.markup));
                    ui.tools = ui::Tools::default();
                    ui.tools.watch_file = self.watch_enabled;
                    ui.tools.parts_open = parts_open;
                    if review_section {
                        if let Some(plane) = review_plane {
                            ui.tools.restore_section(plane);
                        }
                    }
                    if let Some(markup) = markup {
                        ui.tools.markup = markup;
                        ui.tools.markup.placing = false;
                    } else if let Some((path, stamp)) = &viewer.model_identity {
                        ui.tools.markup.set_model(path.clone(), *stamp);
                    }
                }
                if let Some(old) = old_scene.filter(|_| restore_camera) {
                    let scale = scene.diameter / old.diameter;
                    viewer.camera.zoom = (viewer.camera.zoom * scale).clamp(0.05, 30.);
                    for axis in 0..3 {
                        viewer.camera.pan[axis] += old.center[axis] - scene.center[axis];
                    }
                } else {
                    viewer.camera.fit(
                        &scene,
                        viewer.config.width as f32 / viewer.config.height as f32,
                    );
                }
                viewer.scene = Some(scene);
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
                viewer.reveal_now();
                if self.watch_enabled {
                    self.reset_watch();
                }
            }
            Err(error) => {
                if self.preview_parent.is_some() {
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
        if self.pending_change.is_some() {
            self.reload(true);
        }
        let first_view = self.viewer.as_ref().is_some_and(|v| {
            v.ui_enabled && v.ui.is_some() && v.reveal.is_none() && v.first_frame.is_none()
        }) && !self.loading;
        let manual = self
            .viewer
            .as_mut()
            .and_then(|v| v.ui.as_mut())
            .is_some_and(|ui| std::mem::take(&mut ui.update_check));
        if first_view && (self.updater.automatic_due() || manual) {
            let proxy = self.proxy.clone();
            self.updater.check(manual, move |notice| {
                let _ = proxy.send_event(Event::Update(notice));
            });
            if let Some(viewer) = &mut self.viewer {
                if let Some(ui) = &mut viewer.ui {
                    ui.update_state = self.updater.state.clone();
                }
                viewer.window.request_redraw();
            }
        }
        let restart = self
            .viewer
            .as_mut()
            .and_then(|v| v.ui.as_mut())
            .is_some_and(|ui| std::mem::take(&mut ui.update_restart));
        if restart {
            if self.viewer.as_ref().is_some_and(|v| !v.confirm_discard_markup()) {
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
                    if let Some(viewer) = &mut self.viewer {
                        if let Some(ui) = &mut viewer.ui {
                            ui.update_state = self.updater.state.clone();
                        }
                        viewer.window.request_redraw();
                    }
                }
            }
        }
        if let Some(viewer) = &mut self.viewer {
            if viewer.ui_enabled {
                if let (Some(ui), Some(scene)) = (&mut viewer.ui, &viewer.scene) {
                    if !ui.tools.needs_features() && viewer.feature_job.is_some() {
                        viewer.feature_job = None;
                        ui.tools.indexing = false;
                    }
                    if !canvas_pick_enabled(&ui.tools)
                        && (viewer.feature_job.is_some()
                            || viewer.pending_pick.is_some()
                            || ui.tools.pending)
                    {
                        viewer.feature_job = None;
                        viewer.pending_pick = None;
                        viewer.pick_context = None;
                        ui.tools.indexing = false;
                        ui.tools.cancel_pending();
                    }
                    if ui.tools.needs_features()
                        && !ui.tools.dragging_explode
                        && ui.tools.index.is_none()
                        && !ui.tools.index_failed
                        && viewer.feature_job.is_none()
                    {
                        match features::Job::start(
                            scene,
                            &viewer.renderer.uploader.device,
                            &viewer.renderer.uploader.queue,
                        ) {
                            Ok(job) => {
                                viewer.feature_job = Some(job);
                                ui.tools.indexing = true;
                            }
                            Err(error) => {
                                ui.tools.index_failed = true;
                                ui.tools.message = error;
                            }
                        }
                        viewer.window.request_redraw();
                    }
                    if let Some(result) = viewer.feature_job.as_ref().and_then(features::Job::poll)
                    {
                        viewer.feature_job = None;
                        match result {
                            Ok(index) => {
                                ui.tools.set_index(index, scene);
                                if viewer.hover_at.is_some() {
                                    viewer.hover_due = Some(Instant::now());
                                }
                            }
                            Err(error) => {
                                ui.tools.indexing = false;
                                ui.tools.index_failed = true;
                                ui.tools.cancel_pending();
                                ui.tools.message =
                                    format!("Could not analyze these edges: {error}");
                            }
                        }
                        viewer.window.request_redraw();
                    }
                }
                if let Some(pending) = &viewer.pending_pick {
                    match pending.poll(&viewer.renderer.uploader.device) {
                        Ok(Some(point)) => {
                            viewer.pending_pick = None;
                            if let Some(candidate) = viewer.pending_hover.take() {
                                if let (Some(ui), Some(scene)) = (&mut viewer.ui, &viewer.scene) {
                                    let current = viewer.cursor.is_some_and(|p| {
                                        (p.x - candidate.pointer[0] as f64).abs() < 4.
                                            && (p.y - candidate.pointer[1] as f64).abs() < 4.
                                    });
                                    if current
                                        && (!ui.tools.measure
                                            || matches!(
                                                ui.tools.mode,
                                                ui::Mode::Edge | ui::Mode::Diameter
                                            ))
                                        && candidate.view
                                            == edges::key(
                                                &viewer.camera,
                                                [viewer.config.width, viewer.config.height],
                                            )
                                        && viewer.dragging.is_none()
                                        && !ui.ctx.is_pointer_over_area()
                                    {
                                        let visible = edges::visible(
                                            &candidate,
                                            point,
                                            &viewer.camera,
                                            scene,
                                        );
                                        ui.tools.hovered =
                                            ui.tools.index.as_ref().and_then(|index| {
                                                visible
                                                    .then(|| index.features[candidate.id].clone())
                                            });
                                    }
                                }
                            } else if let (Some(ui), Some(scene), Some(context)) =
                                (&mut viewer.ui, &viewer.scene, viewer.pick_context.take())
                            {
                                trace(format_args!("canvas pick result {point:?} section={} serial={}/{}", ui.tools.section_pick, context.serial, ui.tools.serial));
                                if ui.tools.section && ui.tools.section_pick {
                                    ui.tools.section_picked(point, &context, scene,
                                        &viewer.renderer.uploader.device, &viewer.renderer.uploader.queue);
                                } else if ui.tools.markup.placing {
                                    if ui.tools.serial == context.serial {
                                        ui.tools.markup.picked(point, &context.camera, scene);
                                    }
                                    ui.tools.pending = false;
                                } else if ui.tools.mode == ui::Mode::Edge
                                    && ui.tools.index.is_some()
                                    && ui.tools.serial == context.serial
                                {
                                    let selected = viewer
                                        .click_candidate
                                        .take()
                                        .filter(|c| {
                                            edges::visible(c, point, &context.camera, scene)
                                        })
                                        .and_then(|c| {
                                            ui.tools
                                                .index
                                                .as_ref()
                                                .map(|index| index.features[c.id].clone())
                                        });
                                    ui.tools.select_edge(selected, context.additive);
                                    ui.tools.pending = false;
                                    ui.tools.message.clear();
                                } else {
                                    ui.tools.picked_at(point, &context, scene);
                                }
                            }
                            viewer.window.request_redraw();
                        }
                        Err(error) => {
                            viewer.pending_pick = None;
                            if let Some(ui) = &mut viewer.ui {
                                ui.tools.pending = false;
                                ui.tools.message = format!("Could not read this surface: {error}");
                            }
                            viewer.window.request_redraw();
                        }
                        Ok(None) => (),
                    }
                }
                if viewer.ui.as_ref().is_some_and(|ui| {
                    ui.tools.measure
                        && !matches!(ui.tools.mode, ui::Mode::Edge | ui::Mode::Diameter)
                }) {
                    viewer.hover_due = None;
                    viewer.hover_queue = None;
                }
                if viewer.hover_due.is_some_and(|due| due <= Instant::now())
                    && viewer.ui.as_ref().is_none_or(|ui| !ui.tools.markup.placing && !(ui.tools.section && ui.tools.section_pick))
                    && viewer.pending_pick.is_none()
                {
                    let camera = &viewer.camera;
                    if let (Some(at), Some(scene), Some(ui)) =
                        (viewer.hover_at, &viewer.scene, &mut viewer.ui)
                    {
                        if let Some(index) = &ui.tools.index {
                            viewer.hover_due = None;
                            let size = [viewer.config.width, viewer.config.height];
                            if viewer
                                .screen_edges
                                .as_ref()
                                .is_none_or(|cache| !cache.matches(camera, size))
                            {
                                let built = edges::ScreenEdges::new(index, camera, scene, size);
                                trace(format_args!(
                                    "screen edges {} features {:.2} ms",
                                    index.features.len(),
                                    built.build_ms
                                ));
                                viewer.screen_edges = Some(built);
                            }
                            viewer.hover_queue = viewer.screen_edges.as_ref().unwrap().nearest(
                                index,
                                at,
                                10. * viewer.window.scale_factor(),
                                ui.tools.measure && ui.tools.mode == ui::Mode::Diameter,
                                scene,
                                camera,
                            );
                            if viewer.hover_queue.is_none() {
                                ui.tools.hovered = None;
                            }
                            viewer.window.request_redraw();
                        } else if ui.tools.index_failed {
                            viewer.hover_due = None;
                        }
                    }
                }
                if viewer.ui_repaint.is_some_and(|at| at <= Instant::now()) {
                    viewer.ui_repaint = None;
                    viewer.window.request_redraw();
                }
                // A one-pixel pick completes in well under a millisecond, so a
                // coarse poll would dominate hover latency.
                let deadline = if viewer.pending_pick.is_some() {
                    Some(Instant::now() + std::time::Duration::from_millis(2))
                } else if viewer.feature_job.is_some() {
                    Some(Instant::now() + std::time::Duration::from_millis(8))
                } else {
                    match (viewer.ui_repaint, viewer.hover_due) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    }
                };
                event_loop.set_control_flow(deadline.map_or(
                    winit::event_loop::ControlFlow::Wait,
                    winit::event_loop::ControlFlow::WaitUntil,
                ));
            }
        }
        #[cfg(windows)]
        if let Some(viewer) = &mut self.viewer {
            if let Some(preview) = &viewer.embedded {
                if !preview.alive() {
                    event_loop.exit();
                    return;
                }
                if let Some(snapshot) = &viewer.snapshot {
                    match snapshot.pixels(&viewer.renderer.uploader.device) {
                        Ok(Some(mut pixels)) => {
                            let snapshot = viewer.snapshot.take().unwrap();
                            let parent = preview.parent;
                            let child = viewer.preview_child.unwrap_or(0);
                            let _ = thread::Builder::new()
                                .name("vtx preview cache".into())
                                .spawn(move || {
                                    if snapshot.bgra {
                                        for p in pixels.chunks_exact_mut(4) {
                                            p.swap(0, 2);
                                        }
                                    }
                                    if image::save_buffer(
                                        &snapshot.path,
                                        &pixels,
                                        1920,
                                        1440,
                                        image::ColorType::Rgba8,
                                    )
                                    .is_ok()
                                    {
                                        embedded::EmbeddedPreview::cached(parent, child);
                                    }
                                });
                        }
                        Err(error) => {
                            eprintln!("VTX: snapshot readback failed: {error}");
                            viewer.snapshot = None;
                        }
                        Ok(None) => (),
                    }
                }
                let delay = if viewer.snapshot.is_some() { 16 } else { 500 };
                event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(
                    Instant::now() + std::time::Duration::from_millis(delay),
                ));
            }
        }
        let reveal = self.viewer.as_ref().and_then(|v| v.reveal);
        let hot = self.hot.as_ref().and_then(hot::Hot::deadline);
        for deadline in [self.updater.deadline(), reveal, hot].into_iter().flatten().copied() {
            use winit::event_loop::ControlFlow;
            match event_loop.control_flow() {
                ControlFlow::Wait => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
                ControlFlow::WaitUntil(current) if deadline < current => {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(deadline))
                }
                _ => (),
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if !matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::AxisMotion { .. }) {
            trace(format_args!("event {event:?}"));
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        if viewer.window.id() != id {
            return;
        }
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            viewer.modifiers = modifiers.state();
        }
        if let Some(ui) = &mut viewer.ui {
            let response = ui.event(&viewer.window, &event);
            if matches!(&event, WindowEvent::MouseInput { .. }) {
                trace(format_args!("mouse UI consumed={} cursor={:?} section_pick={}", response.consumed, viewer.cursor, ui.tools.section_pick));
            }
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
                    viewer.measure_click = None;
                }
                return;
            }
        }
        match event {
            WindowEvent::CloseRequested => {
                if !viewer.confirm_discard_markup() {
                    return;
                }
                cad_import::shutdown();
                if self.preview_parent.is_none() {
                    if let Err(error) = self.updater.apply_on_exit(false, Vec::new()) {
                        eprintln!("VTX: {error}");
                    }
                }
                event_loop.exit();
            }
            WindowEvent::DroppedFile(path) => {
                if self.preview_parent.is_none() {
                    self.open(path)
                }
            }
            WindowEvent::Resized(size) => viewer.resize(size),
            WindowEvent::RedrawRequested => match viewer.redraw() {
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
            WindowEvent::ModifiersChanged(modifiers) => viewer.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed() && !event.repeat =>
            {
                use winit::keyboard::{Key, NamedKey};
                if self.preview_parent.is_none() {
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
                if event.logical_key
                    == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
                {
                    if let Some(ui) = &mut viewer.ui {
                        ui.tools.measure = false;
                        ui.tools.section = false;
                        ui.tools.section_pick = false;
                        ui.tools.pending = false;
                        ui.tools.clear();
                        ui.tools.edge_discovery = false;
                        ui.tools.markup.placing = false;
                    }
                    viewer.pending_pick = None;
                    viewer.pick_at = None;
                    viewer.hover_due = None;
                    viewer.hover_at = None;
                    viewer.hover_queue = None;
                    viewer.pending_hover = None;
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
                        ui.tools.measure = !ui.tools.measure;
                        viewer.window.request_redraw();
                    } else if shortcut == Shortcut::Section && viewer.ui.is_some() {
                        let ui = viewer.ui.as_mut().unwrap();
                        ui.tools.section = !ui.tools.section;
                        viewer.scene_dirty = true;
                        viewer.window.request_redraw();
                    } else if self.preview_parent.is_some()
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
                                viewer.camera.frame(scene, viewer.config.width as f32 / viewer.config.height as f32);
                            }
                            viewer.scene_dirty = true;
                            viewer.window.request_redraw();
                        }
                    } else if shortcut == Shortcut::Open
                        && self.preview_parent.is_none()
                        && !self.loading
                    {
                        let path = rfd::FileDialog::new()
                            .add_filter("Models and drawings", model::FORMATS)
                            .set_parent(&*viewer.window)
                            .pick_file();
                        if let Some(path) = path {
                            self.open(path);
                        }
                    } else if shortcut == Shortcut::Edges {
                        viewer.camera.edges = !viewer.camera.edges;
                        viewer.scene_dirty = true;
                        viewer.window.request_redraw();
                    } else if shortcut == Shortcut::Background {
                        viewer.camera.light_background = !viewer.camera.light_background;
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
                    } else if shortcut == Shortcut::Frame {
                        if let Some(scene) = &viewer.scene {
                            viewer.camera.frame(
                                scene,
                                viewer.config.width as f32 / viewer.config.height as f32,
                            );
                            viewer.scene_dirty = true;
                            viewer.window.request_redraw();
                        }
                    } else if shortcut == Shortcut::Fit {
                        if let Some(scene) = &viewer.scene {
                            viewer.camera.fit(
                                scene,
                                viewer.config.width as f32 / viewer.config.height as f32,
                            );
                        }
                        viewer.scene_dirty = true;
                        viewer.window.request_redraw();
                    }
                }
            }
            WindowEvent::Focused(false) => {
                viewer.hover_due = None;
                viewer.hover_at = None;
                viewer.hover_queue = None;
                if let Some(ui) = &mut viewer.ui {
                    ui.tools.hovered = None;
                }
                viewer.dragging = None;
                viewer.modifiers = ModifiersState::empty();
                viewer.middle_clicks.clear();
            }
            WindowEvent::CursorLeft { .. } => {
                viewer.cursor = None;
                viewer.hover_due = None;
                viewer.hover_at = None;
                viewer.hover_queue = None;
                if let Some(ui) = &mut viewer.ui {
                    ui.tools.hovered = None;
                }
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
                if button == MouseButton::Left && viewer.ui.is_some() {
                    if state == ElementState::Pressed {
                        viewer.measure_click = viewer.cursor;
                        if viewer.scene.as_ref().is_some_and(|s| s.plan_view)
                            && viewer.ui.as_ref().is_some_and(|ui| !ui.tools.measure && !ui.tools.markup.placing)
                        {
                            viewer.dragging = Some(MouseButton::Left);
                        }
                    } else {
                        // A drawing pan ends here even when the pointer left
                        // the window before the release.
                        viewer.dragging = None;
                        let (Some(start), Some(end)) = (viewer.measure_click.take(), viewer.cursor) else {
                            return;
                        };
                        trace(format_args!("canvas release {start:?}->{end:?} pending={}", viewer.pending_pick.is_some()));
                        if viewer.scene.as_ref().is_some_and(|s| s.raster_size.is_some())
                            && viewer.ui.as_ref().is_none_or(|ui| !ui.tools.markup.placing) {
                            return;
                        }
                        if viewer.pending_hover.take().is_some() {
                            viewer.pending_pick = None;
                        }
                        if (start.x - end.x).abs() < 5.
                            && (start.y - end.y).abs() < 5.
                            && viewer.pending_pick.is_none()
                            && viewer.scene.is_some()
                        {
                            viewer.pick_at = Some([
                                end.x
                                    .max(0.)
                                    .min(viewer.config.width.saturating_sub(1) as f64)
                                    as u32,
                                end.y
                                    .max(0.)
                                    .min(viewer.config.height.saturating_sub(1) as f64)
                                    as u32,
                            ]);
                            if let Some(ui) = &mut viewer.ui {
                                if !ui.tools.measure && !ui.tools.markup.placing && !(ui.tools.section && ui.tools.section_pick) {
                                    if ui.tools.mode != ui::Mode::Edge {
                                        ui.tools.clear();
                                    }
                                    ui.tools.mode = ui::Mode::Edge;
                                    ui.tools.edge_discovery = true;
                                }
                                ui.tools.pending = true;
                                ui.tools.message.clear();
                            }
                            viewer.pick_additive = viewer.modifiers.control_key();
                            viewer.hover_queue = None;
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
                            if let Some(scene) = &viewer.scene {
                                viewer.camera.frame(
                                    scene,
                                    viewer.config.width as f32 / viewer.config.height as f32,
                                );
                                viewer.scene_dirty = true;
                                viewer.window.request_redraw();
                            }
                        }
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                viewer.hover_recheck = true;
                #[cfg(windows)]
                if viewer.embedded.is_some() {
                    embedded::EmbeddedPreview::focus_on_hover(&viewer.window);
                }
                viewer.middle_clicks.motion([position.x, position.y]);
                if viewer.dragging.is_some() {
                    viewer.hover_due = None;
                    viewer.hover_at = None;
                    viewer.hover_queue = None;
                    if let Some(ui) = &mut viewer.ui {
                        ui.tools.hovered = None;
                    }
                }
                if let Some(previous) = viewer
                    .cursor
                    .replace(position)
                    .filter(|_| viewer.dragging.is_some())
                {
                    if let Some(scene) = viewer.scene.as_ref() {
                        let size = viewer.window.inner_size();
                        let delta = [
                            (position.x - previous.x) as f32,
                            (position.y - previous.y) as f32,
                        ];
                        match navigation::drag(viewer.dragging, viewer.modifiers, scene.plan_view) {
                            Some(navigation::Drag::Orbit) => {
                                viewer.camera.orbit(delta, viewer.navigation.rotate_speed)
                            }
                            Some(navigation::Drag::Pan) => viewer.camera.pan_by(
                                delta,
                                scene.diameter,
                                [size.width, size.height],
                            ),
                            Some(navigation::Drag::Zoom) => viewer.camera.zoom_at(
                                -delta[1] * 0.01,
                                None,
                                scene.diameter,
                                [size.width, size.height],
                            ),
                            Some(navigation::Drag::Roll) => {
                                viewer.camera.roll(delta[0], viewer.navigation.rotate_speed)
                            }
                            None => return,
                        }
                    }
                    viewer.scene_dirty = true;
                    viewer.window.request_redraw();
                } else {
                    viewer.revalidate_hover();
                }
                viewer.queue_hover(std::time::Duration::ZERO, false);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(position) => position.y as f32 / 40.0,
                };
                if let Some(scene) = &viewer.scene {
                    let size = viewer.window.inner_size();
                    let anchor = if viewer.navigation.zoom_about_center {
                        None
                    } else {
                        viewer.cursor.map(|p| [p.x as f32, p.y as f32])
                    };
                    viewer.camera.zoom_at(
                        viewer.navigation.wheel_exponent(lines),
                        anchor,
                        scene.diameter,
                        [size.width, size.height],
                    );
                }
                viewer.scene_dirty = true;
                // Zoom is anchored at the pointer, so the edge under it usually
                // stays under it. Recheck rather than drop the highlight, and
                // search again once the wheel settles instead of every notch.
                viewer.revalidate_hover();
                viewer.queue_hover(WHEEL_SETTLE, true);
                viewer.window.request_redraw();
            }
            _ => (),
        }
        if let Some(viewer) = &mut self.viewer {
            viewer.markup_action();
            if let Some(action) = viewer.ui.as_mut().and_then(|ui| ui.tools.file_action.take()) {
                self.file_action(action);
                return;
            }
            if viewer
                .ui
                .as_mut()
                .is_some_and(|ui| std::mem::take(&mut ui.tools.open))
            {
                let path = rfd::FileDialog::new()
                    .add_filter("Models and drawings", model::FORMATS)
                    .set_parent(&*viewer.window)
                    .pick_file();
                if let Some(path) = path {
                    self.open(path);
                }
            }
        }
    }
}

pub fn run() -> Result<()> {
    updates::startup();
    let mut args = std::env::args_os().skip(1);
    let startup = args.next();
    if startup.as_deref().is_some_and(|s| s == "--version") {
        println!("VTX {}", updates::VERSION);
        return Ok(());
    }
    if startup.as_deref().is_some_and(|s| s == "--update-smoke") {
        let path = args
            .next()
            .ok_or("Usage: vtx --update-smoke LOCAL_FEED [--apply]")?;
        let apply = args.next().is_some_and(|s| s == "--apply");
        return updates::smoke(Path::new(&path), apply).map_err(Into::into);
    }
    if startup
        .as_deref()
        .is_some_and(|arg| arg == "--saved-preview")
    {
        let path = args
            .next()
            .ok_or("Usage: vtx --saved-preview MODEL OUTPUT.png")?;
        let output = args.next().ok_or("Missing preview output path")?;
        return crate::solidworks::saved_preview(Path::new(&path), Path::new(&output));
    }
    if startup.as_deref().is_some_and(|arg| arg == "--preview") {
        let path = args.next().ok_or("Usage: vtx --preview MODEL OUTPUT.png")?;
        let output = args.next().ok_or("Missing preview output path")?;
        let allow_incomplete = args
            .next()
            .is_some_and(|s| s == "--allow-incomplete-decals");
        return render::preview(Path::new(&path), Path::new(&output), allow_incomplete);
    }
    if startup.as_deref().is_some_and(|arg| arg == "--check") {
        let path = args
            .next()
            .ok_or("Usage: vtx --check MODEL [SCREENSHOT.png]")?;
        let screenshot = args.next();
        return render::check(Path::new(&path), screenshot.as_deref().map(Path::new));
    }
    if startup.as_deref().is_some_and(|arg| arg == "--bench-open") {
        return render::bench_open(&args.map(PathBuf::from).collect::<Vec<_>>());
    }
    if startup.as_deref().is_some_and(|arg| arg == "--bench-stability") {
        return render::bench_stability(&args.map(PathBuf::from).collect::<Vec<_>>());
    }
    if startup.as_deref().is_some_and(|arg| arg == "--ui-check") {
        let model = args
            .next()
            .ok_or("Usage: vtx --ui-check MODEL OUTPUT.png [clean|measure|section|section-face|ortho|explode|markup|panels]")?;
        let output = args.next().ok_or("Missing UI screenshot output")?;
        let mode = args.next().unwrap_or_else(|| "clean".into());
        return render::inspect_check(
            Path::new(&model),
            Path::new(&output),
            &mode.to_string_lossy(),
        );
    }
    let (hot, startup) = match startup {
        Some(first) if first == "--hot-in" || first == "--hot-out" => {
            let (hot, model) = hot::Hot::from_args(first, &mut args)?;
            (Some(hot), model.map(PathBuf::into_os_string))
        }
        startup => (None, startup),
    };
    let mut preview_parent = None;
    let mut preview_cache = None;
    let startup = if startup
        .as_deref()
        .is_some_and(|s| s == "--explorer-preview")
    {
        #[cfg(not(windows))]
        return Err("Embedded Explorer preview requires Windows".into());
        let parent = args
            .next()
            .ok_or("Missing Explorer preview owner")?
            .to_string_lossy()
            .parse::<usize>()?;
        let model = args.next().ok_or("Missing Explorer model path")?;
        preview_parent = Some(parent);
        preview_cache = args.next().map(PathBuf::from);
        #[cfg(windows)]
        let _ = embedded::EmbeddedPreview::new(parent, preview_cache.clone())?;
        Some(model)
    } else {
        startup
    };
    let mut builder = EventLoop::<Event>::with_user_event();
    #[cfg(windows)]
    if preview_parent.is_some() {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        builder.with_dpi_aware(false);
    }
    let event_loop = builder.build()?;
    let mut app = App {
        proxy: event_loop.create_proxy(),
        viewer: None,
        startup: startup.map(PathBuf::from),
        loading: false,
        fatal: None,
        preview_parent,
        preview_cache,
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
    };
    event_loop.run_app(&mut app)?;
    app.fatal.map_or(Ok(()), Err)
}
