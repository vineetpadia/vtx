use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

const LIMIT: usize = 8;

#[derive(Default)]
pub struct Recent {
    worker: Option<Worker>,
    files: Vec<PathBuf>,
    pending: usize,
}

struct Worker {
    changes: mpsc::Sender<Change>,
    snapshots: mpsc::Receiver<Vec<PathBuf>>,
    thread: std::thread::JoinHandle<()>,
}

enum Change {
    Remember(PathBuf),
    Clear,
}

impl Recent {
    pub fn remember(&mut self, path: &Path) {
        if path.file_name().is_some() && !path.to_string_lossy().contains("://") {
            self.change(Change::Remember(path.to_owned()));
        }
    }

    fn refresh(&mut self) {
        if self.worker.is_none() {
            self.worker = Worker::start();
            self.pending = usize::from(self.worker.is_some());
        }
        if let Some(worker) = &self.worker {
            for files in worker.snapshots.try_iter() {
                self.files = files;
                self.pending -= 1;
            }
        }
    }

    fn change(&mut self, change: Change) {
        self.refresh();
        if let Some(worker) = &self.worker {
            if worker.changes.send(change).is_ok() {
                self.pending += 1;
            }
        }
    }

    pub fn menu(&mut self, ui: &mut egui::Ui) -> Option<PathBuf> {
        let mut selected = None;
        ui.menu_button("Recent files", |ui| {
            self.refresh();
            if self.worker.is_none() {
                ui.weak("History unavailable");
                return;
            }
            if self.pending != 0 {
                ui.weak("Loading…");
                ui.ctx().request_repaint_after(Duration::from_millis(50));
                return;
            }
            if self.files.is_empty() {
                ui.weak("No recent files");
                return;
            }
            for path in &self.files {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if ui
                    .button(name.as_ref())
                    .on_hover_text(path.display().to_string())
                    .clicked()
                {
                    selected = Some(path.clone());
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("Clear history").clicked() {
                self.change(Change::Clear);
                ui.close();
            }
        });
        selected
    }
}

// One lazy worker orders startup opens, saves and clears without disk I/O on the UI thread.
impl Worker {
    fn start() -> Option<Self> {
        let (changes, requests) = mpsc::channel();
        let (publish, snapshots) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .spawn(move || {
                let location = history_path();
                let mut files = location.as_deref().map(load).unwrap_or_default();
                let _ = publish.send(files.clone());
                for change in requests {
                    match change {
                        Change::Remember(path) => {
                            if let Some(path) = std::path::absolute(path)
                                .ok()
                                .as_deref()
                                .and_then(local_path)
                            {
                                promote(&mut files, path);
                            }
                        }
                        Change::Clear => files.clear(),
                    }
                    let _ = publish.send(files.clone());
                    if let Some(path) = &location {
                        let _ = save(path, &files);
                    }
                }
            })
            .ok()?;
        Some(Self {
            changes,
            snapshots,
            thread,
        })
    }
}

impl Drop for Recent {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.changes);
            let _ = worker.thread.join();
        }
    }
}

fn history_path() -> Option<PathBuf> {
    state_file("recent.json")
}

/// A file for remembered state, separate from the user's settings.
pub fn state_file(name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    #[cfg(not(windows))]
    let root = PathBuf::from(std::env::var_os("HOME")?).join(".local/state");
    local_path(&root.join("VTX").join(name))
}

// Lexical only: never canonicalize, stat or otherwise probe a model, even on hover.
fn local_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.file_name().is_none() || path.to_str()?.contains('\0') {
        return None;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let Component::Prefix(prefix) = path.components().next()? else {
            return None;
        };
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return None;
        }
    }
    Some(path.to_owned())
}

pub fn key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        PathBuf::from(text.trim_start_matches(r"\\?\").to_lowercase())
    }
    #[cfg(not(windows))]
    path.to_owned()
}

fn promote(files: &mut Vec<PathBuf>, path: PathBuf) {
    let id = key(&path);
    files.retain(|old| key(old) != id);
    files.insert(0, path);
    files.truncate(LIMIT);
}

fn load(path: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(saved) = std::fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice::<Vec<PathBuf>>(&data).ok())
    {
        for path in saved.iter().rev().filter_map(|p| local_path(p)) {
            promote(&mut files, path);
        }
    }
    files
}

fn save(path: &Path, files: &[PathBuf]) -> std::io::Result<()> {
    use std::io::Write;
    if files.is_empty() {
        return std::fs::remove_file(path);
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?
        .write_all(&serde_json::to_vec(files)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_recent_first_and_bounded() {
        let mut files = Vec::new();
        for i in 0..10 {
            promote(&mut files, format!("{}.step", i).into());
        }
        promote(&mut files, "3.step".into());
        assert_eq!(files.len(), 8);
        assert_eq!(files[0], Path::new("3.step"));
        assert_eq!(files[1], Path::new("9.step"));
        assert_eq!(files[7], Path::new("2.step"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_aliases_and_unc() {
        let mut files = Vec::new();
        promote(&mut files, r"\\?\C:\Models\Part.step".into());
        promote(&mut files, "c:/models/PART.STEP".into());
        assert_eq!(files.len(), 1);
        assert!(local_path(Path::new(r"\\server\share\part.step")).is_none());
    }

    #[test]
    fn missing_models_survive_reload_and_clear_removes_history() {
        let dir = std::env::temp_dir().join(format!("vtx-recent-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("recent.json");
        let model = dir.join("missing part.step");
        std::fs::write(&path, "bad json").unwrap();
        assert!(load(&path).is_empty());
        save(&path, &[model.clone(), "relative".into(), model.clone()]).unwrap();
        assert_eq!(load(&path), vec![model]);
        save(&path, &[]).unwrap();
        assert!(!path.exists());
        std::fs::remove_dir(dir).unwrap();
    }
}
