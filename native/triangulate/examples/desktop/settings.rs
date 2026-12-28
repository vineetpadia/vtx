//! User-editable desktop settings. Keep the last good snapshot on read or write errors.
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    #[default]
    Theme,
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    #[serde(rename = "workbench.darkMode")]
    pub dark: bool,
    #[serde(rename = "viewer.displayStyle")]
    pub display_style: super::camera::DisplayStyle,
    #[serde(rename = "viewer.showEdges")]
    pub edges: bool,
    #[serde(rename = "viewer.orthographic")]
    pub orthographic: bool,
    #[serde(rename = "viewer.showViewCube")]
    pub cube: bool,
    /// Written only when on: older versions reject settings they do not know.
    #[serde(rename = "viewer.zUp", skip_serializing_if = "std::ops::Not::not")]
    pub z_up: bool,
    #[serde(rename = "viewer.background")]
    pub background: Background,
    #[serde(rename = "measurement.snap")]
    pub snap: bool,
    #[serde(rename = "measurement.inches")]
    pub inches: bool,
    #[serde(rename = "navigation.rotateSpeed")]
    pub rotate_speed: Option<f32>,
    #[serde(rename = "navigation.reverseWheel")]
    pub reverse_wheel: Option<bool>,
    #[serde(rename = "navigation.zoomAboutCenter")]
    pub zoom_center: Option<bool>,
    #[serde(rename = "files.autoReload")]
    pub auto_reload: bool,
    #[serde(rename = "files.cacheStepGeometry")]
    pub step_cache: bool,
    #[serde(rename = "files.rememberFiles")]
    pub remember_files: bool,
    #[serde(rename = "updates.autoCheck")]
    pub auto_check: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            dark: false,
            display_style: Default::default(),
            edges: true,
            orthographic: false,
            cube: true,
            z_up: false,
            background: Background::Theme,
            snap: true,
            inches: false,
            rotate_speed: None,
            reverse_wheel: None,
            zoom_center: None,
            auto_reload: false,
            remember_files: true,
            step_cache: true,
            auto_check: true,
        }
    }
}

impl Preferences {
    pub fn light_background(&self) -> bool {
        match self.background {
            Background::Theme => !self.dark,
            Background::Light => true,
            Background::Dark => false,
        }
    }

    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return Err(io::Error::other("Expected a JSON settings object"));
        }
        let prefs: Self = serde_json::from_slice(bytes)?;
        prefs.validate()?;
        Ok(prefs)
    }

    fn validate(&self) -> io::Result<()> {
        if self.rotate_speed.is_some_and(|v| !(0.1..=5.0).contains(&v)) {
            return Err(io::Error::other(
                "navigation.rotateSpeed must be between 0.1 and 5",
            ));
        }
        Ok(())
    }
}

fn settings_path() -> Option<PathBuf> {
    let dir = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    let root = dir("APPDATA").or_else(|| dir("LOCALAPPDATA"))?;
    #[cfg(target_os = "macos")]
    let root = dir("HOME")?.join("Library/Application Support");
    #[cfg(not(any(windows, target_os = "macos")))]
    let root = dir("XDG_CONFIG_HOME").or_else(|| dir("HOME").map(|p| p.join(".config")))?;
    Some(root.join("VTX/settings.json"))
}

fn read_settings(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 128 * 1024;
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("settings.json exceeds 128 KiB"));
    }
    Ok(bytes)
}

#[derive(Default)]
pub struct Store {
    // Embedded view choices belong to the pane, not standalone settings.json.
    pane: bool,
    path: PathBuf,
    prefs: Preferences,
    snapshot: Option<Vec<u8>>,
    error: Option<String>,
}

impl Store {
    #[cfg(any(test, not(feature = "packaged-desktop")))]
    pub fn preview(dark: bool) -> Self {
        Self {
            prefs: Preferences {
                dark,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    pub fn cache_enabled() -> bool {
        let Some(path) = settings_path() else {
            return false;
        };
        match read_settings(&path) {
            Ok(bytes) => Preferences::parse(&bytes).is_ok_and(|p| p.step_cache),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        }
    }

    pub fn load() -> Self {
        let mut store = Self::at(settings_path().unwrap_or_default());
        store.pane = cfg!(target_os = "linux") && std::env::var_os("VTX_ATTO_PARENT").is_some();
        if store.pane {
            store.prefs.orthographic = true;
            store.prefs.edges = true;
        }
        store
    }

    fn at(path: PathBuf) -> Self {
        let mut store = Self {
            path,
            ..Self::default()
        };
        store.poll();
        store
    }

    pub fn prefs(&self) -> &Preferences {
        &self.prefs
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn poll(&mut self) -> bool {
        match self.refresh() {
            Ok(changed) => {
                self.error = None;
                changed
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    fn refresh(&mut self) -> io::Result<bool> {
        if self.path.as_os_str().is_empty() {
            return Err(io::Error::other("User configuration directory unavailable"));
        }
        let bytes = match read_settings(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && self.snapshot.is_none() => {
                fs::create_dir_all(self.path.parent().unwrap())?;
                self.commit(&Preferences::default())?
            }
            result => result?,
        };
        if self.snapshot.as_ref() == Some(&bytes) {
            return Ok(false);
        }
        let mut prefs = Preferences::parse(&bytes)?;
        if self.pane {
            prefs.orthographic = self.prefs.orthographic;
            prefs.edges = self.prefs.edges;
        }
        let changed = self.prefs != prefs;
        self.prefs = prefs;
        self.snapshot = Some(bytes);
        Ok(changed)
    }

    pub fn update(&mut self, edit: impl FnOnce(&mut Preferences)) -> bool {
        let mut prefs = self.prefs.clone();
        edit(&mut prefs);
        prefs != self.prefs && self.save(prefs)
    }

    pub fn save(&mut self, prefs: Preferences) -> bool {
        if self.snapshot.is_none() {
            return false; // No known-good baseline; preserve the load error.
        }
        let mut saved = prefs.clone();
        if self.pane {
            let Some(original) = self.snapshot.as_deref().and_then(|s| Preferences::parse(s).ok()) else {
                return false;
            };
            saved.orthographic = original.orthographic;
            saved.edges = original.edges;
            if saved == original {
                self.prefs = prefs;
                return true;
            }
        }
        match self.commit(&saved) {
            Ok(bytes) => {
                self.snapshot = Some(bytes);
                self.prefs = prefs;
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    fn commit(&self, prefs: &Preferences) -> io::Result<Vec<u8>> {
        prefs.validate()?;
        let mut bytes = serde_json::to_vec_pretty(prefs)?;
        bytes.push(b'\n');
        // The OS releases this lock even if a writer crashes. A temporary
        // file from a dead process must never permanently block future saves.
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("json.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let tmp = self.path.with_extension("json.vtx-writing");
        match fs::remove_file(&tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => (),
        }
        let mut file = File::create_new(&tmp).map_err(|e| {
            io::Error::new(e.kind(), format!("Cannot create {}: {}", tmp.display(), e))
        })?;
        let result = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            if let Some(snapshot) = &self.snapshot {
                // Recheck immediately before replacement, including edits since the last poll.
                if read_settings(&self.path)? != *snapshot {
                    return Err(io::Error::other(
                        "Settings changed on disk; reload before saving",
                    ));
                }
                fs::rename(&tmp, &self.path)
            } else {
                // Publish complete defaults only if nobody else created settings.json.
                fs::hard_link(&tmp, &self.path)
            }
        })();
        if result.is_err() || self.snapshot.is_none() {
            let _ = fs::remove_file(tmp);
        }
        result?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Store {
        let dir =
            std::env::temp_dir().join(format!("vtx-settings-{}-{}", std::process::id(), name));
        fs::create_dir(&dir).unwrap();
        Store::at(dir.join("settings.json"))
    }

    #[test]
    fn defaults_and_partial_updates() {
        let mut s = fixture("defaults");
        let path = s.path().to_owned();
        let initial: Preferences = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(initial, Preferences::default());
        fs::write(
            &path,
            r#"{"workbench.darkMode":true,"viewer.background":"light"}"#,
        )
        .unwrap();
        assert!(s.poll());
        assert!(s.prefs().dark && s.prefs().edges && s.prefs().snap);
        assert_eq!(s.prefs().background, Background::Light);
        assert!(!s.poll());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn invalid_edits_are_preserved() {
        let mut s = fixture("invalid");
        let path = s.path().to_owned();
        for bad in [
            "{",
            "[]",
            r#"{"typo":true}"#,
            r#"{"viewer.showEdges":1}"#,
            r#"{"navigation.rotateSpeed":5.1}"#,
            r#"{"viewer.showEdges":true,"viewer.showEdges":false}"#,
        ] {
            fs::write(&path, bad).unwrap();
            assert!(!s.poll());
            assert!(s.error().is_some());
            assert!(!s.save(Preferences::default()));
            assert!(!Store::at(path.clone()).save(Preferences::default()));
            assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        }
        fs::write(&path, "{}").unwrap();
        assert!(!s.poll());
        assert!(s.error().is_none());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn incomplete_writes_and_oversized_settings_are_recoverable() {
        let mut s = fixture("recovery");
        let path = s.path().to_owned();
        fs::write(path.with_extension("json.vtx-writing"), b"{").unwrap();
        assert!(s.update(|p| p.dark = true));
        fs::write(&path, vec![b' '; 131073]).unwrap();
        assert!(!s.poll() && s.error().is_some() && s.prefs().dark);
        fs::write(&path, b"{}").unwrap();
        assert!(s.poll() && !s.prefs().dark);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn stale_writers_must_reload() {
        let mut a = fixture("writers");
        let mut b = Store::at(a.path().to_owned());
        let mut prefs = Preferences::default();
        prefs.rotate_speed = Some(f32::NAN);
        assert!(!a.save(prefs.clone()));
        prefs.rotate_speed = Some(0.1);
        assert!(a.save(prefs.clone()));
        assert!(!b.save(Preferences::default()));
        assert!(b.poll());
        assert_eq!(b.prefs(), &prefs);
        assert!(!a.poll());
        fs::remove_dir_all(a.path().parent().unwrap()).unwrap();
    }
}
