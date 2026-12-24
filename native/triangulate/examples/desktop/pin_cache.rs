//! Private pin snapshots. Never open the model or record its path in the cache.
use super::{
    dimensions::{History, Pin},
    markup::{atomic_write, Markup},
    Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_BYTES: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u8,
    key: String,
    pins: Vec<Pin>,
    source_units: Option<f64>,
    inches: bool,
}

fn directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    #[cfg(not(windows))]
    let root = PathBuf::from(std::env::var_os("HOME")?).join(".local/state");
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let Component::Prefix(prefix) = root.components().next()? else {
            return None;
        };
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return None;
        }
    }
    root.is_absolute().then(|| root.join("VTX/pins"))
}

fn key(markup: &Markup) -> Option<String> {
    let (path, size, modified) = markup.identity()?;
    let nanos = match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    let mut hash = Sha256::new();
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(size.to_le_bytes());
    hash.update(nanos.to_le_bytes());
    Some(format!("{:x}", hash.finalize()))
}

fn valid_units(units: Option<f64>) -> bool {
    units.is_none_or(|scale| [0.001, 0.0254, 1.0].contains(&scale))
}

pub fn save(markup: &Markup, history: &History, source_units: Option<f64>, inches: bool) -> Result<()> {
    let dir = directory().ok_or("Local pin storage unavailable")?;
    save_in(&dir, markup, history, source_units, inches)
}

fn save_in(
    dir: &Path,
    markup: &Markup,
    history: &History,
    source_units: Option<f64>,
    inches: bool,
) -> Result<()> {
    let key = key(markup).ok_or("Missing pin model identity")?;
    let target = dir.join(format!("{key}.json"));
    if !history.has_pins() {
        return match fs::remove_file(target) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        };
    }
    if !valid_units(source_units) {
        return Err("Invalid pin units".into());
    }
    let bytes = serde_json::to_vec(&Snapshot {
        version: 1,
        key,
        pins: history.pins(),
        source_units,
        inches,
    })?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Pin snapshot too large".into());
    }
    fs::create_dir_all(dir)?;
    atomic_write(&target, &bytes)?;
    Ok(())
}

pub fn load(markup: &Markup) -> Option<(Vec<Pin>, Option<f64>, bool)> {
    load_in(&directory()?, markup)
}

fn load_in(dir: &Path, markup: &Markup) -> Option<(Vec<Pin>, Option<f64>, bool)> {
    let key = key(markup)?;
    let file = fs::File::open(dir.join(format!("{key}.json"))).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let data: Snapshot = serde_json::from_slice(&bytes).ok()?;
    if data.version != 1 || data.key != key || data.pins.is_empty() || !valid_units(data.source_units) {
        return None;
    }
    // Reject the entire snapshot if History would drop invalid, duplicate or excess pins.
    let count = data.pins.len();
    let mut history = History::default();
    history.restore(data.pins);
    let pins = history.pins();
    (pins.len() == count).then_some((pins, data.source_units, data.inches))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_snapshot_round_trip_and_removal() -> Result<()> {
        let stamp = std::time::SystemTime::now();
        let dir = std::env::temp_dir().join(format!(
            "vtx-pins-{}-{}",
            std::process::id(),
            stamp.duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&dir)?;
        let model = dir.join("private-model.step");
        let cache = dir.join("cache");
        let mut markup = Markup::default();
        let mut history = History::default();
        assert!(save_in(&cache, &markup, &history, None, false).is_err());
        markup.set_model(model.clone(), Some((42, stamp)));
        let pin: Pin = serde_json::from_value(serde_json::json!({
            "label":"Span", "value":{"Length":2.5}, "endpoints":null,
            "explode":0.0, "legacy_explode":false
        }))?;
        history.restore(vec![pin]);
        save_in(&cache, &markup, &history, None, false)?;
        save_in(&cache, &markup, &history, Some(0.001), true)?;
        assert_eq!(
            load_in(&cache, &markup),
            Some((history.pins(), Some(0.001), true))
        );
        let file = cache.join(format!("{}.json", key(&markup).unwrap()));
        let json = fs::read_to_string(&file)?;
        assert!(!json.contains("private-model"));
        let mut other = Markup::default();
        for identity in [(43, stamp), (42, stamp + std::time::Duration::from_secs(1))] {
            other.set_model(model.clone(), Some(identity));
            assert_ne!(key(&markup), key(&other));
        }
        other.set_model(dir.join("other.step"), Some((42, stamp)));
        let wrong = cache.join(format!("{}.json", key(&other).unwrap()));
        fs::copy(&file, &wrong)?;
        assert!(load_in(&cache, &other).is_none());
        fs::remove_file(wrong)?;
        for bad in [
            json.replace("Span", ""),
            json.replace("0.001", "-1"),
            "{".into(),
            json + &" ".repeat(MAX_BYTES as usize),
        ] {
            fs::write(&file, bad)?;
            assert!(load_in(&cache, &markup).is_none());
        }
        save_in(&cache, &markup, &History::default(), None, false)?;
        assert_eq!(fs::read_dir(&cache)?.count(), 0);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
