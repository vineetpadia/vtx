//! Development hot reload: `vtx --hot-in A.json --hot-out B.json [MODEL]`.
//! The instance restores the session in A once its model has loaded, keeps
//! B current while it runs, and writes `B.ready` with its process id once
//! its window is on screen. scripts/hot.py rebuilds and swaps instances.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use winit::window::Window;

use super::{camera::Camera, markup, model::Scene, tabs::Workspace, trace, ui::Tools, Viewer};

const VERSION: u32 = 1;
/// The longest a hot instance stays hidden waiting for its model. Until it
/// is revealed, the previous instance remains on screen.
pub const MODEL_WAIT: Duration = Duration::from_secs(120);
/// A camera drag changes the session every frame; write at most this often.
const WRITE_INTERVAL: Duration = Duration::from_millis(100);
const USAGE: &str = "Usage: vtx --hot-in SESSION.json --hot-out SESSION.json [MODEL]";

#[derive(Serialize, Deserialize)]
pub struct Session {
    version: u32,
    // Keep the current document at the top level for v1 readers and writers.
    #[serde(flatten)]
    current: Tab,
    window: Option<WindowRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tabs: Option<Layout>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Layout {
    pub active: usize,
    pub parked: Vec<Tab>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Tab {
    pub model: Option<PathBuf>,
    review: Option<markup::Review>,
    edges: bool,
    light_background: bool,
    measure: bool,
    parts_open: bool,
    annotate_open: bool,
    annotations: Option<markup::HotNotes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_part: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    transparent: Vec<usize>,
}

/// Physical pixels: the outer position and the inner size, as last seen
/// while not minimized. A maximized window keeps its maximized geometry, so
/// its replacement is drawn at the final size before it is shown.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

pub struct Hot {
    out: PathBuf,
    /// The incoming session, until its model loads. Written back unchanged
    /// meanwhile, so a failed load does not lose it for the next instance.
    pending: Option<Session>,
    /// Where to create the window, then where it was last seen.
    pub window: Option<WindowRect>,
    written: Option<String>,
    last_write: Option<Instant>,
    due: Option<Instant>,
    /// An event arrived since the session was last captured.
    changed: bool,
    ready: bool,
}

impl Hot {
    /// Parse the hot flags after `first`, the first argument. Returns the
    /// model to open: the MODEL argument, else the incoming session's.
    pub fn from_args(
        first: OsString,
        args: &mut impl Iterator<Item = OsString>,
    ) -> super::Result<(Self, Option<PathBuf>)> {
        let (mut input, mut out, mut model) = (None, None, None);
        let mut arg = Some(first);
        while let Some(current) = arg {
            if current == "--hot-in" {
                input = Some(PathBuf::from(args.next().ok_or(USAGE)?));
            } else if current == "--hot-out" {
                out = Some(PathBuf::from(args.next().ok_or(USAGE)?));
            } else if model.is_none() {
                model = Some(PathBuf::from(current));
            } else {
                return Err(USAGE.into());
            }
            arg = args.next();
        }
        let session = input.as_deref().map(read).transpose()?.flatten();
        if session.as_ref().is_some_and(|s| s.tabs.is_some() && s.current.model.is_none()) {
            return Err("hot workspace missing active model".into());
        }
        let window = session.as_ref().and_then(|s| s.window);
        // An explicit MODEL may override a single-document session. Never
        // silently discard a workspace when the incoming path doesn't match.
        let pending = session.filter(|s| s.current.model.as_deref().is_some_and(|path| {
            s.tabs.is_some() || model.as_deref().is_none_or(|arg| same_file(path, arg))
        }));
        let model = model.or_else(|| pending.as_ref().and_then(|s| s.current.model.clone()));
        let hot = Self {
            out: out.ok_or(USAGE)?,
            window,
            pending,
            written: None,
            last_write: None,
            due: None,
            changed: true,
            ready: false,
        };
        Ok((hot, model))
    }

    /// A model finished loading. Restore the incoming session if it
    /// describes this model and its review is valid for the loaded scene.
    pub fn loaded(&mut self, path: &Path, viewer: &mut Viewer) {
        let Some(session) = &self.pending else { return; };
        // Retain the complete input and withhold .ready on any failure. hot.py
        // must not retire the previous process with a partially restored set.
        match session.apply(path, viewer) {
            Ok(()) => {
                self.pending = None;
                viewer.refresh_tabs();
                trace(format_args!("hot session applied"));
            }
            Err(reason) => trace(format_args!("hot session not applied: {reason}")),
        }
    }

    /// When a deferred session write is due.
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// An event may have changed the session.
    pub fn changed(&mut self) {
        self.changed = true;
    }

    /// Capture only after an event or when a deferred write is due, not on
    /// every timer wakeup of the event loop.
    fn capture_due(&self, now: Instant) -> bool {
        self.changed || self.due.is_some_and(|due| due <= now)
    }

    /// Once the window is revealed: keep the session file current and
    /// announce readiness.
    pub fn persist(&mut self, viewer: &Viewer, model: Option<&Path>) {
        if !self.capture_due(Instant::now()) {
            return;
        }
        self.changed = false;
        let window = self.window_rect(&viewer.window);
        let json = match &mut self.pending {
            Some(pending) => {
                pending.window = window;
                serde_json::to_string_pretty(&*pending)
            }
            None => serde_json::to_string_pretty(&Session::capture(viewer, model, window)),
        };
        let json = match json {
            Ok(json) => json,
            Err(error) => {
                trace(format_args!("hot session not serialized: {error}"));
                return;
            }
        };
        let now = Instant::now();
        self.due = None;
        if self.written.as_deref() != Some(json.as_str()) {
            match self.last_write.map(|at| at + WRITE_INTERVAL).filter(|at| now < *at) {
                Some(at) => self.due = Some(at),
                None => {
                    self.last_write = Some(now);
                    match replace(&self.out, json.as_bytes()) {
                        Ok(()) => {
                            trace(format_args!("hot session written"));
                            self.written = Some(json);
                        }
                        Err(error) => {
                            trace(format_args!("hot session write failed: {error}"));
                            self.due = Some(now + WRITE_INTERVAL);
                        }
                    }
                }
            }
        }
        // Ready only once the session is on disk for the next instance.
        if !self.ready && self.written.is_some()
            && self.pending.is_none() && (model.is_none() || viewer.scene.is_some()) {
            let mut ready = self.out.clone().into_os_string();
            ready.push(".ready");
            match replace(Path::new(&ready), std::process::id().to_string().as_bytes()) {
                Ok(()) => {
                    self.ready = true;
                    trace(format_args!("hot ready"));
                }
                Err(error) => {
                    trace(format_args!("hot ready failed: {error}"));
                    self.due.get_or_insert(now + WRITE_INTERVAL);
                }
            }
        }
    }

    fn window_rect(&mut self, window: &Window) -> Option<WindowRect> {
        let size = window.inner_size();
        if window.is_minimized() != Some(true) && size.width > 0 && size.height > 0 {
            if let Ok(position) = window.outer_position() {
                self.window = Some(WindowRect {
                    x: position.x,
                    y: position.y,
                    width: size.width,
                    height: size.height,
                    maximized: window.is_maximized(),
                });
            }
        }
        self.window
    }
}

impl Session {
    fn capture(viewer: &Viewer, model: Option<&Path>, window: Option<WindowRect>) -> Self {
        let (camera, tabs) = viewer.workspace.hot_snapshot(&viewer.camera);
        Self {
            version: VERSION,
            current: Tab::capture(model, camera, viewer.scene.as_ref(), viewer.ui.as_ref().map(|u| &u.tools)),
            window,
            tabs,
        }
    }

    fn apply(&self, path: &Path, viewer: &mut Viewer) -> super::Result<()> {
        if !self.current.model.as_deref().is_some_and(|model| same_file(model, path)) {
            return Err("a different model loaded".into());
        }
        let workspace = match &self.tabs {
            Some(layout) => Some(Workspace::from_hot(layout, viewer)?),
            None => None,
        };
        let scene = viewer.scene.as_ref().ok_or("no scene")?;
        let tools = &mut viewer.ui.as_mut().ok_or("no tools")?.tools;
        self.current.apply(&mut viewer.camera, scene, tools)?;
        if let Some(workspace) = workspace {
            viewer.workspace = workspace;
        }
        viewer.parts_visibility_changed();
        Ok(())
    }
}

impl Tab {
    pub(super) fn capture(model: Option<&Path>, camera: &Camera, scene: Option<&Scene>, tools: Option<&Tools>) -> Self {
        let review = scene.map(|scene| match tools {
            Some(tools) => markup::Review::capture_tools(camera, scene, tools),
            None => markup::Review::capture(camera, scene),
        });
        let mut transparent = Vec::new();
        let selected_part = scene.and_then(|scene| {
            let state = scene.parts_review.state();
            if state.has_transparency() {
                if let Some(parts) = &scene.explosion {
                    transparent.extend(parts.component_ids().filter(|&id| state.transparent(id)));
                }
            }
            state.selected()
        });
        Self {
            model: model.map(Path::to_path_buf),
            review,
            edges: camera.edges,
            light_background: camera.light_background,
            measure: tools.is_some_and(|t| t.measure),
            parts_open: tools.is_some_and(|t| t.parts_open),
            annotate_open: tools.is_some_and(|t| t.markup.open),
            annotations: tools.map(|t| t.markup.hot_notes()),
            selected_part,
            transparent,
        }
    }

    pub(super) fn apply(&self, camera: &mut Camera, scene: &Scene, tools: &mut Tools) -> super::Result<()> {
        if self.review.as_ref().is_some_and(|review| !review.valid(scene))
            || self.selected_part.is_some_and(|id| !scene.explosion.as_ref().is_some_and(|e| e.contains(id)))
        {
            return Err("the review does not fit this model".into());
        }
        camera.edges = self.edges;
        camera.light_background = self.light_background;
        if let Some(review) = &self.review {
            review.view.restore(camera);
            scene.parts_review.restore_hidden(scene, &review.hidden_parts);
            review.restore_tools(tools);
        }
        scene.parts_review.select(scene, self.selected_part);
        for &id in &self.transparent {
            if !scene.parts_review.toggle_transparent(scene, id) {
                return Err("invalid transparent part".into());
            }
        }
        tools.measure = self.measure;
        tools.parts_open = self.parts_open;
        tools.markup.open = self.annotate_open;
        if let Some(notes) = &self.annotations {
            tools.markup.restore_hot_notes(notes.clone(), scene);
            // Markup silently rejects invalid drafts or saved views.
            if &tools.markup.hot_notes() != notes {
                return Err("annotations could not be restored".into());
            }
        }
        Ok(())
    }
}

fn read(path: &Path) -> super::Result<Option<Session>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        // hot.py supplies a nonexistent session-0 on its first launch.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let session: Session = serde_json::from_slice(&bytes)?;
    if session.version != VERSION {
        return Err("unsupported hot session version".into());
    }
    trace(format_args!("hot session read {}", path.display()));
    Ok(Some(session))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Replace `path` atomically: a reader sees the old or the new contents.
fn replace(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = PathBuf::from(temp);
    let result = fs::write(&temp, data).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v1_session_keeps_current_model_at_top_level_and_round_trips_parked_order() {
        let legacy = serde_json::json!({
            "version": 1, "model": "B.step", "review": null, "edges": true,
            "light_background": false, "measure": false, "parts_open": true,
            "annotate_open": false, "window": null
        });
        let mut session: Session = serde_json::from_value(legacy).unwrap();
        assert!(serde_json::to_value(&session).unwrap().get("tabs").is_none());
        let tab = |path: &str| Tab::capture(Some(Path::new(path)), &Camera::default(), None, None);
        session.tabs = Some(Layout { active: 1, parked: vec![tab("A.step"), tab("C.step")] });
        let json = serde_json::to_value(&session).unwrap();
        assert_eq!(json["model"], "B.step");
        let restored: Session = serde_json::from_value(json).unwrap();
        let layout = restored.tabs.unwrap();
        assert_eq!(layout.active, 1);
        assert_eq!(layout.parked[0].model.as_deref(), Some(Path::new("A.step")));
        assert_eq!(layout.parked[1].model.as_deref(), Some(Path::new("C.step")));
    }

    #[test]
    fn session_is_captured_only_after_events_or_when_a_write_is_due() {
        let (mut hot, _) =
            Hot::from_args("--hot-out".into(), &mut std::iter::once("out.json".into())).unwrap();
        let now = Instant::now();
        assert!(hot.capture_due(now));
        hot.changed = false;
        assert!(!hot.capture_due(now));
        hot.due = Some(now + WRITE_INTERVAL);
        assert!(!hot.capture_due(now));
        assert!(hot.capture_due(now + WRITE_INTERVAL));
        hot.due = None;
        hot.changed();
        assert!(hot.capture_due(now));
    }
}
