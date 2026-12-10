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

use super::{markup, trace, Viewer};

const VERSION: u32 = 1;
/// The longest a hot instance stays hidden waiting for its model. Until it
/// is revealed, the previous instance remains on screen.
pub const MODEL_WAIT: Duration = Duration::from_secs(120);
/// A camera drag changes the session every frame; write at most this often.
const WRITE_INTERVAL: Duration = Duration::from_millis(100);
const USAGE: &str = "Usage: vtx --hot-in SESSION.json --hot-out SESSION.json [MODEL]";

#[derive(Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub model: Option<PathBuf>,
    pub review: Option<markup::Review>,
    pub edges: bool,
    pub light_background: bool,
    pub measure: bool,
    pub parts_open: bool,
    pub annotate_open: bool,
    #[serde(default)]
    pub(super) annotations: Option<markup::HotNotes>,
    pub window: Option<WindowRect>,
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
        let session = input.as_deref().and_then(read);
        let model = model.or_else(|| session.as_ref().and_then(|s| s.model.clone()));
        let hot = Self {
            out: out.ok_or(USAGE)?,
            window: session.as_ref().and_then(|s| s.window),
            pending: session.filter(|_| model.is_some()),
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
        let Some(session) = self.pending.take() else {
            return;
        };
        match session.apply(path, viewer) {
            Ok(()) => trace(format_args!("hot session applied")),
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
        let ui = viewer.ui.as_ref();
        let review = viewer.scene.as_ref().map(|scene| {
            let mut review = markup::Review::capture(&viewer.camera, scene);
            if let Some(ui) = ui {
                review.view.set_section(ui.tools.section_settings());
            }
            review
        });
        Self {
            version: VERSION,
            model: model.map(Path::to_path_buf),
            review,
            edges: viewer.camera.edges,
            light_background: viewer.camera.light_background,
            measure: ui.is_some_and(|ui| ui.tools.measure),
            parts_open: ui.is_some_and(|ui| ui.tools.parts_open),
            annotate_open: ui.is_some_and(|ui| ui.tools.markup.open),
            annotations: ui.map(|ui| ui.tools.markup.hot_notes()),
            window,
        }
    }

    fn apply(self, path: &Path, viewer: &mut Viewer) -> Result<(), &'static str> {
        if !self.model.as_deref().is_some_and(|model| same_file(model, path)) {
            return Err("a different model loaded");
        }
        let scene = viewer.scene.as_ref().ok_or("no scene")?;
        if self.review.as_ref().is_some_and(|review| !review.valid(scene)) {
            return Err("the review does not fit this model");
        }
        viewer.camera.edges = self.edges;
        viewer.camera.light_background = self.light_background;
        if let Some(review) = &self.review {
            review.view.restore(&mut viewer.camera);
            scene.parts_review.restore_hidden(scene, &review.hidden_parts);
        }
        if let Some(ui) = &mut viewer.ui {
            if let Some(review) = &self.review {
                ui.tools.restore_section(review.view.section());
            }
            ui.tools.measure = self.measure;
            ui.tools.parts_open = self.parts_open;
            ui.tools.markup.open = self.annotate_open;
            if let Some(notes) = self.annotations {
                ui.tools.markup.restore_hot_notes(notes, scene);
            }
        }
        viewer.parts_visibility_changed();
        Ok(())
    }
}

fn read(path: &Path) -> Option<Session> {
    let bytes = fs::read(path).ok()?;
    match serde_json::from_slice::<Session>(&bytes) {
        Ok(session) if session.version == VERSION => {
            trace(format_args!("hot session read {}", path.display()));
            Some(session)
        }
        Ok(_) => {
            trace(format_args!("hot session ignored: version"));
            None
        }
        Err(error) => {
            trace(format_args!("hot session ignored: {error}"));
            None
        }
    }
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
