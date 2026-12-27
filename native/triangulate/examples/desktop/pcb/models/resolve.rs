//! Where a footprint's 3D model file lives on this machine.
//!
//! Boards travel: the reference names the author's variables, separators, file
//! case and library version. Everything read from the machine is gathered once in
//! `Roots`, so the rules below are plain functions of a string and a directory
//! tree. Nothing here opens a model, and no reference can cause network access.
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

/// Extensions the importer reads, and the order in which a missing model is
/// replaced by a sibling of the same name.
const STEP: [&str; 6] = ["step", "stp", "stpz", "step.gz", "stp.gz", "p21"];
const VRML: [&str; 2] = ["wrl", "wrz"];
const MAX_LISTING: usize = 200_000;

type Vars = HashMap<String, String>;

#[derive(Debug, Default)]
pub struct Roots {
    pub project: PathBuf,
    /// VTX_3DMODEL_DIR. Wins over every other library directory.
    pub chosen: Option<PathBuf>,
    /// Process environment, KiCad configuration and project text variables,
    /// already merged in that order of preference.
    pub vars: Vars,
    /// 3D library directories from variables, then standard install locations.
    pub libraries: Vec<PathBuf>,
    /// KiCad package manager directories.
    pub packages: Vec<PathBuf>,
    pub windows: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Source {
    File(PathBuf),
    /// Name inside the board's own (embedded_files ...).
    Embedded(String),
}
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub source: Source,
    /// The extension differs from the one the board names.
    pub substituted: bool,
    /// The variable or path prefix that had to be replaced by another directory.
    pub redirected: Option<(String, PathBuf)>,
}

/// `KICAD6_3DMODEL_DIR`, `KICAD_3DMODEL_DIR` and `KISYS3DMOD` name the stock
/// library. Returns its version, 0 when the name has none.
fn library_version(name: &str) -> Option<u32> {
    if name == "KISYS3DMOD" {
        return Some(0);
    }
    let digits = name.strip_prefix("KICAD")?.strip_suffix("_3DMODEL_DIR")?;
    if digits.is_empty() {
        return Some(0);
    }
    digits.parse().ok()
}
fn package_variable(name: &str) -> bool {
    name.strip_prefix("KICAD")
        .and_then(|s| s.strip_suffix("_3RD_PARTY"))
        .is_some_and(|s| s.trim_matches('_').bytes().all(|b| b.is_ascii_digit()))
}

/// Text after the last directory that every KiCad release calls its 3D library.
fn library_tail(path: &str) -> Option<&str> {
    let lower = path.to_ascii_lowercase(); // same byte offsets
    ["/3dmodels/", "/packages3d/"]
        .iter()
        .filter_map(|m| lower.rfind(m).map(|i| &path[i + m.len()..]))
        .next()
        .filter(|s| !s.is_empty())
}

fn drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'/')
}

/// Leading variable in any spelling KiCad has written: `${V}/x`, `$(V)/x`,
/// `:V:x`, also behind a stray slash (`/${V}/x`).
fn leading_variable(path: &str) -> Option<(&str, &str)> {
    let p = path.trim_start_matches('/');
    let (name, rest) = if let Some(p) = p.strip_prefix("${") {
        p.split_once('}')?
    } else if let Some(p) = p.strip_prefix("$(") {
        p.split_once(')')?
    } else if let Some(p) = p.strip_prefix(':') {
        p.split_once(':')?
    } else {
        return None;
    };
    (!name.is_empty() && !name.contains('/')).then(|| (name, rest.trim_start_matches('/')))
}

/// Expand every known variable, including variables inside values. None if one
/// is unknown. Depth and length are bounded because values can name each other.
fn expand(text: &str, roots: &Roots, depth: usize) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let close = match tail.as_bytes().first() {
            Some(b'{') => '}',
            Some(b'(') => ')',
            _ => {
                out.push('$');
                rest = tail;
                continue;
            }
        };
        let Some(end) = tail.find(close) else {
            out.push('$');
            rest = tail;
            continue;
        };
        out.push_str(&roots.value(&tail[1..end], depth + 1)?);
        if out.len() > 32 * 1024 {
            return None;
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

fn percent_decoded(path: &str) -> Option<String> {
    if !path.contains('%') {
        return None;
    }
    let text = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?;
    (text != path && !text.contains('\0')).then(|| text.into_owned())
}

/// A name such as `NUL` or `com1.step` opens a device in any directory.
fn windows_device(path: &str) -> bool {
    path.split('/').any(|part| {
        let stem = part.split(['.', ':']).next().unwrap_or("").trim_end();
        let upper = stem.to_ascii_uppercase();
        matches!(
            &*upper,
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit())
    })
}

impl Roots {
    fn value(&self, name: &str, depth: usize) -> Option<String> {
        if depth > 8 {
            return None;
        }
        if name == "KIPRJMOD" {
            return self.project.to_str().map(str::to_owned);
        }
        let value = self.vars.get(name).or_else(|| {
            // Windows variables are case-insensitive.
            let mut all = self.vars.iter().filter(|_| self.windows);
            all.find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|kv| kv.1)
        })?;
        let value = expand(value.trim(), self, depth)?;
        (!value.is_empty()).then_some(value)
    }

    /// Complete `libraries` from the variables: newest version first, then the
    /// given install locations.
    pub fn with_libraries(mut self, installed: Vec<PathBuf>) -> Self {
        let mut named: Vec<_> = self
            .vars
            .keys()
            .filter_map(|k| Some((library_version(k)?, k.clone())))
            .collect();
        named.sort_unstable_by(|a, b| b.cmp(a));
        let named = named.iter().filter_map(|(_, k)| self.value(k, 0));
        let mut all: Vec<PathBuf> = Vec::new();
        for dir in named.map(PathBuf::from).chain(installed) {
            if !all.contains(&dir) && dir.is_dir() {
                all.push(dir);
            }
        }
        self.libraries = all;
        self
    }

    /// Read the environment, KiCad's configuration and the install locations.
    pub fn detect(board: &Path) -> Self {
        let parent = board.parent().filter(|p| !p.as_os_str().is_empty());
        let project = parent.unwrap_or_else(|| Path::new("."));
        let project = std::path::absolute(project).unwrap_or_else(|_| project.into());
        let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        let mut vars: Vars = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let os = std::env::consts::OS;
        for found in config_directories(os, &env)
            .iter()
            .flat_map(|dir| versions(dir))
            .filter_map(|dir| json(&dir.join("kicad_common.json")))
            .map(|v| strings(&v["environment"]["vars"]))
        {
            merge(&mut vars, found);
        }
        if let Some(v) = json(&board.with_extension("kicad_pro")) {
            merge(&mut vars, strings(&v["text_variables"]));
        }
        Self {
            project,
            chosen: env("VTX_3DMODEL_DIR").map(PathBuf::from),
            vars,
            libraries: Vec::new(),
            packages: user_directories(os, &env, "3rdparty"),
            windows: cfg!(windows),
        }
        .with_libraries({
            let mut dirs = glob_all(&install_patterns(os, &env));
            dirs.extend(user_directories(os, &env, "3dmodels"));
            dirs
        })
    }
}

/// Earlier sources win.
fn merge(vars: &mut Vars, more: Vars) {
    for (k, v) in more {
        vars.entry(k).or_insert(v);
    }
}
fn json(path: &Path) -> Option<serde_json::Value> {
    let bytes = super::read_file(path, 16 << 20).ok()?;
    serde_json::from_slice(&bytes).ok()
}
fn strings(v: &serde_json::Value) -> Vars {
    let text = |(k, v): (&String, &serde_json::Value)| Some((k.clone(), v.as_str()?.to_owned()));
    v.as_object()
        .map(|o| o.iter().filter_map(text).collect())
        .unwrap_or_default()
}

type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

fn config_directories(os: &str, env: Env<'_>) -> Vec<PathBuf> {
    let join = |name: &str, tail: &str| env(name).map(|v| PathBuf::from(v).join(tail));
    let mut out = vec![env("KICAD_CONFIG_HOME").map(PathBuf::from)];
    match os {
        "windows" => out.push(join("APPDATA", "kicad")),
        "macos" => out.push(join("HOME", "Library/Preferences/kicad")),
        _ => out.extend([
            join("XDG_CONFIG_HOME", "kicad"),
            join("HOME", ".config/kicad"),
            join("HOME", ".var/app/org.kicad.KiCad/config/kicad"),
            join("HOME", "snap/kicad/current/.config/kicad"),
        ]),
    }
    out.into_iter().flatten().collect()
}

/// `name` in the per-version data directories KiCad creates for each user.
fn user_directories(os: &str, env: Env<'_>, name: &str) -> Vec<PathBuf> {
    let base = match os {
        "windows" => env("USERPROFILE").map(|v| PathBuf::from(v).join("Documents/KiCad")),
        "macos" => env("HOME").map(|v| PathBuf::from(v).join("Documents/KiCad")),
        _ => env("XDG_DATA_HOME")
            .map(|v| PathBuf::from(v).join("kicad"))
            .or_else(|| env("HOME").map(|v| PathBuf::from(v).join(".local/share/kicad"))),
    };
    let dirs = base.iter().flat_map(|b| versions(b));
    dirs.map(|d| d.join(name)).filter(|d| d.is_dir()).collect()
}

/// `*` stands for one whole path component, newest version first.
fn install_patterns(os: &str, env: Env<'_>) -> Vec<PathBuf> {
    let under = |name: &str, tail: &str| env(name).map(|v| PathBuf::from(v).join(tail));
    let fixed = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
    match os {
        "windows" => [
            ("ProgramFiles", "KiCad/*/share/kicad/3dmodels"),
            ("ProgramW6432", "KiCad/*/share/kicad/3dmodels"),
            ("LOCALAPPDATA", "Programs/KiCad/*/share/kicad/3dmodels"),
            ("ProgramFiles", "KiCad/share/kicad/modules/packages3d"),
        ]
        .iter()
        .filter_map(|(v, tail)| under(v, tail))
        .chain(fixed(&["C:/Program Files/KiCad/*/share/kicad/3dmodels"]))
        .collect(),
        "macos" => fixed(&[
            "/Applications/KiCad/KiCad.app/Contents/SharedSupport/3dmodels",
            "/Applications/KiCad.app/Contents/SharedSupport/3dmodels",
            "/Library/Application Support/kicad/3dmodels",
            "/Library/Application Support/kicad/packages3d",
        ])
        .into_iter()
        .chain(under(
            "HOME",
            "Applications/KiCad/KiCad.app/Contents/SharedSupport/3dmodels",
        ))
        .collect(),
        _ => {
            const FLATPAK: [&str; 2] = [
                "runtime/org.kicad.KiCad.Library.Packages3D/*/*/active/files/3dmodels",
                "app/org.kicad.KiCad/current/active/files/share/kicad/3dmodels",
            ];
            let mut out = fixed(&[
                "/usr/share/kicad/3dmodels",
                "/usr/local/share/kicad/3dmodels",
                "/usr/share/kicad-nightly/3dmodels",
                "/usr/share/kicad/modules/packages3d",
            ]);
            for tail in FLATPAK {
                out.push(Path::new("/var/lib/flatpak").join(tail));
                out.extend(under("HOME", ".local/share/flatpak").map(|p| p.join(tail)));
            }
            out.extend(fixed(&[
                "/snap/kicad/current/usr/share/kicad/3dmodels",
                "/var/lib/snapd/snap/kicad/current/usr/share/kicad/3dmodels",
            ]));
            out
        }
    }
}

/// Compare `10.0` after `9.0`, unlike plain text.
fn version_key(name: &str) -> Vec<u32> {
    name.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

/// Subdirectories, newest version first. Empty when `dir` cannot be read.
fn versions(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut list: Vec<_> = entries
        .take(1024)
        .filter_map(|e| Some((e.ok()?).path()))
        .filter(|p| p.is_dir())
        .map(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            (version_key(&name), p.clone())
        })
        .collect();
    list.sort_unstable_by(|a, b| b.cmp(a));
    list.into_iter().map(|(_, p)| p).collect()
}

fn glob_all(patterns: &[PathBuf]) -> Vec<PathBuf> {
    patterns.iter().flat_map(|p| glob(p)).collect()
}
fn glob(pattern: &Path) -> Vec<PathBuf> {
    let mut found = vec![PathBuf::new()];
    for part in pattern.components() {
        if part.as_os_str() == "*" {
            found = found.iter().flat_map(|d| versions(d)).collect();
        } else {
            found.iter_mut().for_each(|d| d.push(part));
        }
    }
    found.retain(|d| d.is_dir());
    found
}

#[derive(PartialEq, Clone, Copy)]
enum Family {
    Step,
    Vrml,
    Other,
}
/// Split a file name into stem and extension, treating `.step.gz` as one.
fn split_name(name: &str) -> (&str, &str) {
    let lower = name.to_ascii_lowercase();
    for e in ["step.gz", "stp.gz"] {
        if let Some(stem) = lower.strip_suffix(e).and_then(|s| s.strip_suffix('.')) {
            return (&name[..stem.len()], &name[stem.len() + 1..]);
        }
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}
fn family(ext: &str) -> Family {
    let is = |list: &[&str]| list.iter().any(|e| ext.eq_ignore_ascii_case(e));
    if is(&STEP) {
        Family::Step
    } else if is(&VRML) {
        Family::Vrml
    } else {
        Family::Other
    }
}
pub fn supported(name: &str) -> bool {
    family(split_name(name).1) != Family::Other
}

/// Resolves references and remembers directory listings, since hundreds of
/// components name files of the same few library directories.
pub struct Resolver {
    pub roots: Roots,
    listings: HashMap<PathBuf, HashMap<String, Vec<OsString>>>,
}
impl Resolver {
    pub fn new(roots: Roots) -> Self {
        Self {
            roots,
            listings: HashMap::new(),
        }
    }

    fn listing(&mut self, dir: &Path) -> &HashMap<String, Vec<OsString>> {
        self.listings.entry(dir.into()).or_insert_with(|| {
            let mut names: HashMap<String, Vec<OsString>> = HashMap::new();
            for entry in fs::read_dir(dir).into_iter().flatten().take(MAX_LISTING) {
                if let Some(name) = entry.ok().map(|e| e.file_name()) {
                    let key = name.to_string_lossy().to_lowercase();
                    names.entry(key).or_default().push(name);
                }
            }
            names.values_mut().for_each(|v| v.sort_unstable());
            names
        })
    }

    /// The named file, else the same name in other case, else a sibling format.
    fn look(&mut self, base: &Path, tail: &str) -> Option<(PathBuf, bool)> {
        let path = if tail.is_empty() {
            base.to_path_buf()
        } else {
            base.join(tail)
        };
        let name = path.file_name()?.to_str()?.to_owned();
        let (stem, ext) = split_name(&name);
        let wanted = family(ext);
        if wanted != Family::Other && path.is_file() {
            return Some((path, false));
        }
        let dir = path.parent()?.to_path_buf();
        let listing = self.listing(&dir);
        let mut names = vec![(name.to_lowercase(), false)];
        let siblings: Vec<&str> = match wanted {
            Family::Vrml => VRML.iter().chain(&STEP).copied().collect(),
            _ => STEP.iter().chain(&VRML).copied().collect(),
        };
        let stem = stem.to_lowercase();
        for e in siblings {
            // Another spelling of the same format is not worth a warning.
            names.push((format!("{stem}.{e}"), family(e) != wanted));
        }
        if wanted == Family::Other {
            names.remove(0);
        }
        for (key, substituted) in names {
            for file in listing.get(&key).into_iter().flatten() {
                let path = dir.join(file);
                if path.is_file() {
                    return Some((path, substituted));
                }
            }
        }
        // Last resort for a format we cannot read: report it as such.
        (wanted == Family::Other && path.is_file()).then_some((path, false))
    }

    /// Library directories in order of preference. `name` is the variable the
    /// board uses, whose own value precedes every other version.
    fn library_directories(&self, name: Option<&str>) -> Vec<PathBuf> {
        let own = name.and_then(|n| self.roots.value(n, 0)).map(PathBuf::from);
        let first = self.roots.chosen.iter().cloned().chain(own);
        let mut out: Vec<PathBuf> = Vec::new();
        for dir in first.chain(self.roots.libraries.iter().cloned()) {
            if !out.contains(&dir) {
                out.push(dir);
            }
        }
        out
    }

    /// Resolution order for one reference; the first directory that has the
    /// file, its other-case spelling or a sibling format wins:
    /// 1. `kicad-embed://`: the board itself.
    /// 2. A library variable: VTX_3DMODEL_DIR, the variable's own value, the
    ///    libraries of other versions (newest first), install locations.
    /// 3. A package manager variable: its value, then the default directories.
    /// 4. Any other known variable, including KIPRJMOD: its value.
    /// 5. Absolute path: as written, then its part below `3dmodels/` in the
    ///    libraries (another machine's install).
    /// 6. Relative path or unknown variable: project directory, then libraries.
    pub fn resolve(&mut self, reference: &str) -> Result<Found, String> {
        if let Some(name) = strip_scheme(reference.trim_start(), "kicad-embed://") {
            return Ok(Found {
                source: Source::Embedded(name.to_owned()),
                substituted: false,
                redirected: None,
            });
        }
        if reference.contains('\0') {
            return Err("invalid path".into());
        }
        let path = reference.replace('\\', "/");
        let mut spellings = vec![path.clone()];
        spellings.push(path.trim().to_owned());
        spellings.extend(percent_decoded(&path));
        spellings.dedup();
        let mut reason = String::new();
        for path in &spellings {
            match self.resolve_spelling(path) {
                Ok(found) => return Ok(found),
                Err(e) if reason.is_empty() => reason = e,
                Err(_) => (),
            }
        }
        Err(reason)
    }

    fn resolve_spelling(&mut self, path: &str) -> Result<Found, String> {
        let path = match strip_scheme(path, "file://") {
            // file:///C:/x and file:///usr/x
            Some(p) if drive(p.trim_start_matches('/')) => p.trim_start_matches('/'),
            Some(p) => p,
            None => path,
        };
        if path.contains("://") {
            return Err("network addresses are not opened".into());
        }
        if self.roots.windows
            && windows_device(path.get(2..).filter(|_| drive(path)).unwrap_or(path))
        {
            return Err("not a regular file".into());
        }
        let found = |(path, substituted), redirected| Found {
            source: Source::File(path),
            substituted,
            redirected,
        };
        if let Some((name, tail)) = leading_variable(path) {
            let tail = match expand(tail, &self.roots, 0) {
                Some(t) => t,
                None => tail.to_owned(),
            };
            let own = self.roots.value(name, 0).map(PathBuf::from);
            let (dirs, what) = if library_version(name).is_some() {
                (self.library_directories(Some(name)), "3D library")
            } else if package_variable(name) {
                let more = self.roots.packages.iter().cloned();
                (
                    own.clone().into_iter().chain(more).collect(),
                    "package directory",
                )
            } else if let Some(own) = &own {
                (vec![own.clone()], "directory")
            } else {
                let project = std::iter::once(self.roots.project.clone());
                (
                    project.chain(self.library_directories(None)).collect(),
                    "directory",
                )
            };
            for dir in &dirs {
                if let Some(hit) = self.look(dir, &tail) {
                    let expected = [&own, &self.roots.chosen];
                    let other = !expected.iter().any(|d| d.as_ref() == Some(dir));
                    return Ok(found(hit, other.then(|| (name.to_owned(), dir.clone()))));
                }
            }
            return Err(if own.is_some() {
                format!("file not found in {name}")
            } else if dirs.is_empty() {
                format!("{name} is not set and no {what} was found")
            } else {
                format!("{name} is not set and the file is not in any known {what}")
            });
        }
        let Some(path) = expand(path, &self.roots, 0) else {
            return Err("the path uses a variable that is not set".into());
        };
        let path = path.replace('\\', "/");
        if path.starts_with('/') || drive(&path) {
            if self.roots.windows && path.starts_with("//") {
                return Err("network and device paths are not opened".into());
            }
            // A drive letter means nothing elsewhere, and must not turn into a
            // directory called `C:` below the working directory.
            if self.roots.windows || !drive(&path) {
                if let Some(hit) = self.look(Path::new(&path), "") {
                    return Ok(found(hit, None));
                }
            }
            if let Some(tail) = library_tail(&path) {
                for dir in self.library_directories(None) {
                    if let Some(hit) = self.look(&dir, tail) {
                        let head = path[..path.len() - tail.len() - 1].to_owned();
                        return Ok(found(hit, Some((head, dir))));
                    }
                }
            }
            return Err("file not found at this absolute path".into());
        }
        let project = std::iter::once(self.roots.project.clone());
        for dir in project.chain(self.library_directories(None)) {
            if let Some(hit) = self.look(&dir, &path) {
                return Ok(found(hit, None));
            }
        }
        Err("file not found in the project or a 3D library".into())
    }
}

fn strip_scheme<'a>(path: &'a str, scheme: &str) -> Option<&'a str> {
    let head = path.get(..scheme.len())?;
    head.eq_ignore_ascii_case(scheme)
        .then(|| &path[scheme.len()..])
}

#[cfg(test)]
mod tests;
