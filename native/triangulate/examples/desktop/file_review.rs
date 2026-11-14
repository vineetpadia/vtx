use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime},
};

use super::{markup, model};

pub type Stamp = (u64, SystemTime);

#[derive(Clone, Copy)]
pub enum Action {
    Reload,
    Previous,
    Next,
    ToggleWatch,
}

pub struct Watch {
    // Dropping this handle wakes and stops the worker, including when switching files.
    _stop: mpsc::Sender<()>,
}

impl Watch {
    pub fn start(
        path: PathBuf,
        mut applied: Stamp,
        notify: impl Fn(Stamp) + Send + 'static,
    ) -> io::Result<Self> {
        let (stop, stopped) = mpsc::channel();
        thread::Builder::new()
            .name("vtx file watch".into())
            .spawn(move || {
                let mut previous = None;
                while stopped.recv_timeout(Duration::from_millis(500))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    let current = markup::stamp(&path);
                    // CAD can replace a file by renaming it or write it in several passes.
                    if let Some(stamp) =
                        current.filter(|stamp| current == previous && *stamp != applied)
                    {
                        applied = stamp;
                        notify(stamp);
                    }
                    previous = current;
                }
            })?;
        Ok(Self { _stop: stop })
    }
}

pub fn adjacent(path: &Path, next: bool) -> io::Result<Option<PathBuf>> {
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let Some(name) = path.file_name() else {
        return Ok(None);
    };
    let key = |name: &OsStr| (name.to_string_lossy().to_lowercase(), name.to_os_string());
    let current = key(name);
    let mut nearest = None;
    let mut wrap = None;
    for item in fs::read_dir(directory)?.flatten() {
        let item_path = item.path();
        if !item_path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| {
                model::FORMATS
                    .iter()
                    .any(|format| extension.eq_ignore_ascii_case(format))
            })
            || !item
                .file_type()
                .is_ok_and(|kind| kind.is_file() || kind.is_symlink() && item_path.is_file())
        {
            continue;
        }
        let candidate = key(&item.file_name());
        if candidate == current {
            continue;
        }
        let nearer = |other: &(String, std::ffi::OsString)| {
            if next {
                candidate < *other
            } else {
                candidate > *other
            }
        };
        if (if next {
            candidate > current
        } else {
            candidate < current
        }) && nearest.as_ref().is_none_or(nearer)
        {
            nearest = Some(candidate.clone());
        }
        if wrap.as_ref().is_none_or(nearer) {
            wrap = Some(candidate);
        }
    }
    Ok(nearest.or(wrap).map(|(_, name)| directory.join(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_navigation_filters_and_wraps() {
        let directory =
            std::env::temp_dir().join(format!("vtx-folder-navigation-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let current = directory.join("b.step");
        let first = directory.join("A.STL");
        let last = directory.join("C.glb");
        for path in [&current, &first, &last, &directory.join("bb.txt")] {
            fs::write(path, []).unwrap();
        }
        fs::create_dir(directory.join("bc.step")).unwrap();
        let neighbors = (
            adjacent(&current, true).unwrap(),
            adjacent(&current, false).unwrap(),
            adjacent(&last, true).unwrap(),
            adjacent(&first, false).unwrap(),
        );
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(
            neighbors,
            (
                Some(last.clone()),
                Some(first.clone()),
                Some(first),
                Some(last)
            )
        );
    }
}
