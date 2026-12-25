use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{camera::{Camera, DisplayStyle, SectionVolume}, dimensions::Pin, model::Scene, ui::Tools, Result};

#[path = "markup_ui.rs"]
mod panel;

const MAX_NOTES: usize = 128;
const MAX_VIEWS: usize = 64;
const MAX_NAME: usize = 64;
const MAX_TEXT: usize = 2048;
const MAX_FILE: u64 = 2 * 1024 * 1024;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

pub fn stamp(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    rotation: [f32; 4],
    zoom: f32,
    pan: [f32; 3],
    orthographic: bool,
    explode: f32,
    #[serde(default)]
    clearance_layout: bool,
    section: Option<Section>,
    #[serde(default)]
    style: DisplayStyle,
    #[serde(default)]
    section_volume: SectionVolume,
    #[serde(default)]
    edges: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Section {
    axis: usize,
    position: f32,
    flip: bool,
    #[serde(default)]
    normal: Option<[f32; 3]>,
}

impl View {
    fn capture(camera: &Camera, scene: &Scene) -> Self {
        let normal = [camera.clip[0], camera.clip[1], camera.clip[2]];
        let section = (normal.iter().map(|v| v * v).sum::<f32>() > 0.5)
            .then(|| {
                let axis = (0..3).max_by(|&a, &b| normal[a].abs().total_cmp(&normal[b].abs())).unwrap();
                let sign = if normal[axis] < 0. { -1. } else { 1. };
                let normal = normal.map(|v| v * sign);
                let bounds = super::section::projection_bounds(scene, camera, normal);
                let span = bounds[1] - bounds[0];
                let position = if span > 0. {
                    ((camera.clip[3] / sign - bounds[0]) / span).clamp(0., 1.)
                } else {
                    0.5
                };
                Section {
                    axis,
                    position,
                    flip: sign < 0.,
                    normal: Some(normal),
                }
            });
        Self {
            rotation: camera.rotation.coords.into(),
            zoom: camera.zoom,
            pan: camera.pan,
            orthographic: camera.orthographic,
            explode: camera.explode,
            clearance_layout: !camera.legacy_explode,
            section,
            style: camera.style,
            section_volume: camera.section_volume,
            edges: Some(camera.edges),
        }
    }

    fn valid(&self, scene: &Scene) -> bool {
        self.rotation.iter().all(|v| v.is_finite())
            && (0.99..=1.01).contains(&self.rotation.iter().map(|v| v * v).sum::<f32>())
            && (0.05..=30.).contains(&self.zoom)
            && self.pan.iter().all(|v| v.is_finite())
            && (0. ..=1.).contains(&self.explode)
            && (self.explode == 0. || scene.explosion.is_some())
            && self.section_volume.valid()
            && self
                .section
                .is_none_or(|s| s.axis < 3 && (0. ..=1.).contains(&s.position)
                    && s.normal.is_none_or(|n| n.iter().all(|v| v.is_finite())
                        && (0.99..=1.01).contains(&n.iter().map(|v| v * v).sum::<f32>())))
    }

    pub fn restore(self, camera: &mut Camera) {
        let [x, y, z, w] = self.rotation;
        camera.rotation = nalgebra_glm::quat_normalize(&nalgebra_glm::quat(x, y, z, w));
        camera.zoom = self.zoom;
        camera.pan = self.pan;
        camera.orthographic = self.orthographic;
        camera.explode = self.explode;
        camera.legacy_explode = self.explode > 0. && !self.clearance_layout;
        camera.style = self.style;
        camera.section_volume = self.section_volume;
        if let Some(edges) = self.edges { camera.edges = edges; }
    }

    pub fn section(self) -> (bool, usize, f32, bool, Option<[f32; 3]>) {
        self.section.map_or((false, 0, 0.5, false, None), |s| {
            (true, s.axis, s.position, s.flip, s.normal)
        })
    }

    /// Record the section as the tool holds it, rather than as recovered
    /// from the clip plane, so it restores exactly.
    pub(super) fn set_section(&mut self, (on, axis, position, flip, normal): (bool, usize, f32, bool, Option<[f32; 3]>)) {
        self.section = on.then_some(Section { axis, position, flip, normal });
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Ink {
    #[default]
    Blue,
    Red,
    Amber,
    Green,
    Violet,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Callout {
    #[default]
    Pin,
    Circle,
    Arrow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Note {
    anchor: [f32; 3],
    view: View,
    text: String,
    #[serde(default)]
    resolved: bool,
    #[serde(default, rename = "color")]
    ink: Ink,
    #[serde(default)]
    callout: Callout,
}

impl Note {
    fn status(&self) -> &'static str {
        if self.resolved { "Resolved" } else { "Open" }
    }

    fn active(&self, camera: &Camera) -> bool {
        (camera.explode - self.view.explode).abs() < 1e-5
            && (camera.explode == 0. || camera.legacy_explode != self.view.clearance_layout)
            && !camera.clipped(self.anchor.map(f64::from))
    }

    fn valid_text(&self) -> bool {
        (1..=MAX_TEXT).contains(&self.text.trim().len())
    }

    fn valid(&self, scene: &Scene) -> bool {
        self.anchor.iter().all(|v| v.is_finite()) && self.view.valid(scene)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedView {
    name: String,
    view: View,
    hidden_parts: Vec<usize>,
}

impl SavedView {
    fn capture(name: &str, scene: &Scene, camera: &Camera) -> Self {
        Self {
            name: name.to_owned(),
            view: View::capture(camera, scene),
            hidden_parts: scene.parts_review.hidden_ids(),
        }
    }

    fn restore(&self, scene: &Scene) -> View {
        scene.parts_review.restore_hidden(scene, &self.hidden_parts);
        self.view
    }
}

fn valid_hidden(scene: &Scene, ids: &[usize]) -> bool {
    ids.iter().all(|id| scene.explosion.as_ref().is_some_and(|e| e.contains(*id)))
}

fn valid_content(scene: &Scene, notes: &[Note], views: &[SavedView]) -> bool {
    notes.len() <= MAX_NOTES && views.len() <= MAX_VIEWS
        && notes.iter().all(|n| n.valid(scene) && n.text.len() <= MAX_TEXT)
        && views.iter().all(|v| !v.name.trim().is_empty() && v.name.chars().count() <= MAX_NAME
            && v.view.valid(scene) && valid_hidden(scene, &v.hidden_parts))
}

#[derive(Serialize)]
struct MarkupFile<'a> {
    version: u32,
    model_sha256: &'a str,
    notes: &'a [Note],
    saved_views: &'a [SavedView],
    review: &'a Review,
}

#[derive(Deserialize)]
struct LoadedMarkup {
    version: u32,
    model_sha256: String,
    notes: Vec<Note>,
    #[serde(default)]
    saved_views: Vec<SavedView>,
    #[serde(default)]
    review: Option<Review>,
}

#[derive(Serialize, Deserialize)]
pub struct Review {
    pub view: View,
    pub hidden_parts: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pins: Vec<Pin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    units: Option<ReviewUnits>,
}

// Old reviews have no unit settings. A saved `None` source, on the other
// hand, explicitly clears the source override when reopening a review.
#[derive(Serialize, Deserialize)]
struct ReviewUnits {
    source_units: Option<f64>,
    inches: bool,
}

impl Review {
    pub fn capture(camera: &Camera, scene: &Scene) -> Self {
        Self {
            view: View::capture(camera, scene),
            hidden_parts: scene.parts_review.hidden_ids(),
            pins: Vec::new(),
            units: None,
        }
    }

    pub fn capture_tools(camera: &Camera, scene: &Scene, tools: &Tools) -> Self {
        let mut review = Self::capture(camera, scene);
        review.view.set_section(tools.section_settings());
        review.pins = tools.history.pins();
        review.units = Some(ReviewUnits {
            source_units: tools.source_units,
            inches: tools.inches,
        });
        review
    }

    pub fn restore_tools(&self, tools: &mut Tools) {
        tools.restore_section(self.view.section());
        tools.history.restore(self.pins.clone());
        if let Some(units) = &self.units {
            tools.source_units = units.source_units;
            tools.inches = units.inches;
        }
    }

    pub(super) fn valid(&self, scene: &Scene) -> bool {
        self.view.valid(scene)
            && self.units.as_ref().and_then(|units| units.source_units)
                .is_none_or(|scale| [0.001, 0.0254, 1.0].contains(&scale))
            && valid_hidden(scene, &self.hidden_parts)
    }
}

pub enum Action {
    Save,
    Open,
}

#[derive(Default)]
pub struct Markup {
    pub open: bool,
    pub placing: bool,
    pub action: Option<Action>,
    pub message: String,
    notes: Vec<Note>,
    saved_views: Vec<SavedView>,
    view_name: String,
    reveal_note: bool,
    focus_text: bool,
    selected: Option<usize>,
    // A selected draft edits that note in place; an unselected draft is new.
    draft: Option<Note>,
    dirty: bool,
    revision: u64,
    saved_digest: Option<[u8; 32]>,
    digest: Option<String>,
    model: Option<(PathBuf, u64, std::time::SystemTime)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct HotNotes {
    notes: Vec<Note>,
    #[serde(default)]
    saved_views: Vec<SavedView>,
    selected: Option<usize>,
    draft: Option<Note>,
    dirty: bool,
}

pub(super) fn atomic_write(target: &Path, data: &[u8]) -> io::Result<()> {
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp = target.with_extension(format!("{}.{}.tmp", std::process::id(), id));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

impl Markup {
    pub(super) fn hot_notes(&self) -> HotNotes {
        HotNotes {
            notes: self.notes.clone(), saved_views: self.saved_views.clone(),
            selected: self.selected, draft: self.draft.clone(), dirty: self.dirty,
        }
    }

    pub(super) fn restore_hot_notes(&mut self, notes: HotNotes, scene: &Scene) {
        let selected = notes.selected.filter(|&i| i < notes.notes.len());
        if !valid_content(scene, &notes.notes, &notes.saved_views)
            || (notes.draft.is_some() && selected.is_none() && notes.notes.len() >= MAX_NOTES)
            || notes.draft.as_ref().is_some_and(|n| !n.valid(scene) || n.text.chars().count() > MAX_TEXT)
        {
            return;
        }
        let changed = self.notes != notes.notes || self.saved_views != notes.saved_views;
        self.selected = selected;
        self.notes = notes.notes;
        self.saved_views = notes.saved_views;
        self.draft = notes.draft;
        self.placing = false;
        // An undo snapshot may predate the most recent Save as. In that case
        // compare to what is actually on disk, not the old snapshot's flag.
        let dirty = self.saved_digest.map_or(notes.dirty, |saved| self.content_digest() != Some(saved));
        if changed || dirty != self.dirty {
            self.revision = self.revision.wrapping_add(1);
            self.message.clear();
        }
        self.dirty = dirty;
    }

    fn content_digest(&self) -> Option<[u8; 32]> {
        let bytes = serde_json::to_vec(&(&self.notes, &self.saved_views)).ok()?;
        Some(Sha256::digest(bytes).into())
    }

    fn saved(&mut self) {
        self.saved_digest = self.content_digest();
        if self.dirty { self.revision = self.revision.wrapping_add(1); }
        self.dirty = false;
    }

    // Selection, placement, and typing in a draft are not undo steps.
    pub fn revision(&self) -> u64 { self.revision }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.dirty = true;
        self.message.clear();
    }

    pub fn report_notes(&self) -> Vec<String> {
        self.notes.iter().enumerate().map(|(i, n)| {
            format!("#{} [{}] {}", i + 1, n.status(), n.text)
        }).collect()
    }

    pub fn report_anchors(&self, camera: &Camera) -> Vec<(usize, [f32; 3])> {
        self.notes.iter().enumerate().filter(|(_, n)| n.active(camera))
            .map(|(i, n)| (i + 1, n.anchor)).collect()
    }

    pub fn set_model(&mut self, path: PathBuf, stamp: Option<(u64, std::time::SystemTime)>) {
        let path = path.canonicalize().unwrap_or(path);
        self.model = stamp.map(|(size, modified)| (path, size, modified));
        self.digest = None;
    }

    pub fn identity(&self) -> Option<(&Path, u64, std::time::SystemTime)> {
        self.model.as_ref().map(|(path, size, modified)| (path.as_path(), *size, *modified))
    }

    pub fn model_path(&self) -> Option<&Path> {
        self.model.as_ref().map(|(path, _, _)| path.as_path())
    }

    pub fn mark_dirty(&mut self) {
        // An external tool (e.g. the measurement cache) has unsaved data too.
        self.saved_digest = None;
        if !self.dirty { self.changed(); }
    }

    pub fn unsaved(&self) -> bool {
        self.dirty || self.draft.as_ref().is_some_and(|draft| {
            self.selected.and_then(|i| self.notes.get(i))
                .map_or_else(|| !draft.text.trim().is_empty(), |note| note != draft)
        })
    }

    pub fn picked(&mut self, point: Option<[f32; 3]>, camera: &Camera, scene: &Scene) {
        if !self.placing || self.draft.is_some() || self.notes.len() >= MAX_NOTES {
            return;
        }
        if let Some(anchor) = point.filter(|p| p.iter().all(|v| v.is_finite())) {
            self.draft = Some(Note {
                anchor,
                view: View::capture(camera, scene),
                text: String::new(),
                resolved: false,
                ink: Ink::default(),
                callout: Callout::default(),
            });
            self.selected = None;
            self.placing = false;
            self.focus_text = true;
            self.message.clear();
        } else {
            self.message = "Click a visible surface to place the note.".into();
        }
    }

    /// Start a note at a chosen point, ready for typing.
    pub fn note_at(&mut self, point: [f32; 3], camera: &Camera, scene: &Scene) {
        if self.draft.is_none() {
            self.placing = true;
            self.picked(Some(point), camera, scene);
        }
        self.focus_text = self.draft.is_some();
    }

    fn add_draft(&mut self) -> Option<View> {
        if !self.draft.as_ref()?.valid_text() { return None; }
        let mut note = self.draft.take()?;
        note.text = note.text.trim().to_string();
        let view = note.view;
        if let Some(i) = self.selected {
            if self.notes[i] == note { return Some(view); }
            self.notes[i] = note;
        } else {
            self.selected = Some(self.notes.len());
            self.notes.push(note);
        }
        self.changed();
        self.reveal_note = true;
        Some(view)
    }

    #[cfg(any(test, not(feature = "packaged-desktop")))]
    pub(super) fn verify_round_trip(
        &mut self,
        model: &Path,
        target: &Path,
        point: [f32; 3],
        camera: &Camera,
        scene: &Scene,
    ) -> Result<()> {
        self.set_model(model.into(), stamp(model));
        let model = self
            .model_path()
            .ok_or("Missing review model")?
            .to_path_buf();
        self.placing = true;
        self.picked(Some(point), camera, scene);
        self.draft
            .as_mut()
            .ok_or("Surface did not create a note")?
            .text = "Check this mounting surface".into();
        self.add_draft().ok_or("Could not add the review note")?;
        self.save(&model, target, &Review::capture(camera, scene))?;
        let review = self.load(&model, target, scene)?.ok_or("Saved review view did not load")?;
        let note = self.notes.first().ok_or("Saved review note did not load")?;
        let mut restored = Camera::default();
        review.view.restore(&mut restored);
        if note.anchor != point
            || restored.style != camera.style
            || restored.section_volume != camera.section_volume
            || restored.explode != camera.explode
            || (restored.rotation.coords - camera.rotation.coords).norm() > 1e-5
            || restored.pan != camera.pan
            || restored.zoom != camera.zoom
            || review.hidden_parts != scene.parts_review.hidden_ids()
            || note.view.section() != review.view.section()
        {
            return Err("Saved annotation view or surface anchor changed after reopening".into());
        }
        self.open = true;
        self.selected = Some(0);
        Ok(())
    }

    fn model_digest(&mut self, model: &Path) -> Result<String> {
        self.check_model(model)?;
        if let Some(digest) = &self.digest {
            return Ok(digest.clone());
        }
        let mut file = File::open(model)?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        let digest = format!("{:x}", hash.finalize());
        self.check_model(model)?;
        self.digest = Some(digest.clone());
        Ok(digest)
    }

    fn check_model(&self, model: &Path) -> Result<()> {
        let metadata = fs::metadata(model)?;
        if !self.model.as_ref().is_some_and(|(path, size, modified)| {
            path == model && metadata.len() == *size && metadata.modified().ok() == Some(*modified)
        }) {
            return Err(
                "The model file changed on disk. Reopen it before using markup files.".into(),
            );
        }
        Ok(())
    }

    pub fn save(&mut self, model: &Path, target: &Path, review: &Review) -> Result<()> {
        if self
            .notes
            .iter()
            .any(|note| note.text.trim().is_empty() || note.text.len() > MAX_TEXT)
        {
            return Err("Each note must contain text and fit within 2,048 bytes.".into());
        }
        if !target.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".vtx-markup.json")
        }) {
            return Err("Use a .vtx-markup.json file for annotations.".into());
        }
        if target == model || target.exists() && target.canonicalize()? == model.canonicalize()? {
            return Err("Choose a separate markup file.".into());
        }
        let digest = self.model_digest(model)?;
        let data = serde_json::to_vec_pretty(&MarkupFile {
            version: 1,
            model_sha256: &digest,
            notes: &self.notes,
            saved_views: &self.saved_views,
            review,
        })?;
        if data.len() as u64 > MAX_FILE {
            return Err("Review file exceeds 2 MiB.".into());
        }
        atomic_write(target, &data)?;
        self.saved();
        Ok(())
    }

    pub fn load(&mut self, model: &Path, target: &Path, scene: &Scene) -> Result<Option<Review>> {
        let mut bytes = Vec::new();
        File::open(target)?
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE {
            return Err("Markup file exceeds 2 MiB.".into());
        }
        let loaded: LoadedMarkup = serde_json::from_slice(&bytes)?;
        if loaded.version != 1
            || !valid_content(scene, &loaded.notes, &loaded.saved_views)
            || loaded.notes.iter().any(|n| !n.valid_text())
            || loaded.review.as_ref().is_some_and(|review| !review.valid(scene))
        {
            return Err("Markup file contains an unsupported note or view.".into());
        }
        if loaded.model_sha256 != self.model_digest(model)? {
            return Err("This markup belongs to a different model or revision.".into());
        }
        self.dirty |= self.notes != loaded.notes || self.saved_views != loaded.saved_views;
        self.notes = loaded.notes;
        self.saved_views = loaded.saved_views;
        self.view_name.clear();
        self.selected = None;
        self.draft = None;
        self.placing = false;
        self.saved();
        Ok(loaded.review)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_markup_accepts_missing_review_or_tool_fields() {
        let mut file = serde_json::json!({"version": 1, "model_sha256": "abc", "notes": []});
        let loaded: LoadedMarkup = serde_json::from_value(file.clone()).unwrap();
        assert!(loaded.review.is_none());
        file["review"] = serde_json::json!({
            "view": {"rotation": [0, 0, 0, 1], "zoom": 1, "pan": [0, 0, 0],
                     "orthographic": false, "explode": 0},
            "hidden_parts": []
        });
        file["notes"] = serde_json::json!([{
            "view": file["review"]["view"], "anchor": [0, 0, 0], "text": "Original"
        }]);
        let loaded: LoadedMarkup = serde_json::from_value(file).unwrap();
        assert!(loaded.saved_views.is_empty());
        let note = &loaded.notes[0];
        assert_eq!(note.ink, Ink::Blue);
        assert_eq!(note.callout, Callout::Pin);
        assert!(!note.resolved);
        assert_eq!(note.view.style, DisplayStyle::default());
        assert_eq!(note.view.section_volume, SectionVolume::default());
        let mut tools = Tools::default();
        tools.inches = true;
        tools.source_units = Some(0.001);
        loaded.review.unwrap().restore_tools(&mut tools);
        assert!(tools.history.pins().is_empty());
        assert!(tools.inches);
        assert_eq!(tools.source_units, Some(0.001));
    }

    fn sample_scene() -> Scene {
        Scene {
            explosion: None, parts_review: Default::default(), raster_size: None,
            curves: Vec::new(), meters_per_unit: None, bounds: [[0.; 3], [1.; 3]],
            parts: Vec::new(), center: [0.5; 3], diameter: 1.732, triangles: 0,
            points: 0, lines: 0, plan_view: false, issues: 0, notice: None,
            retain_saved_preview: false, diagnostics: Vec::new(), upload_ms: 0., gpu_wait_ms: 0.,
        }
    }

    #[test]
    fn saved_layout_and_notes_round_trip_in_hot_and_review_files() {
        let mut scene = sample_scene();
        scene.explosion = super::super::explode::Explosion::new(
            vec![Some([[0.; 3], [0.4; 3]]), Some([[0.6; 3], [1.; 3]])],
            Vec::new(), scene.center, scene.diameter, &Default::default());
        scene.parts_review.show(&scene, &[1], false);
        let camera = Camera {
            clip: [1., 0., 0., 0.5], section_volume: SectionVolume::Slab { thickness: 0.3 },
            style: DisplayStyle::Components, explode: 0.4, zoom: 2., pan: [0.25; 3],
            orthographic: true, ..Camera::default()
        };
        let mut markup = Markup::default();
        markup.saved_views.push(SavedView::capture("Inspection", &scene, &camera));
        markup.placing = true;
        markup.picked(Some([0.4; 3]), &camera, &scene);
        let draft = markup.draft.as_mut().unwrap();
        draft.text = "Confirm clearance".into();
        draft.ink = Ink::Amber;
        draft.callout = Callout::Arrow;
        draft.resolved = true;
        markup.add_draft().unwrap();
        let review = Review::capture(&camera, &scene);
        let bytes = serde_json::to_vec(&MarkupFile {
            version: 1, model_sha256: "abc", notes: &markup.notes,
            saved_views: &markup.saved_views, review: &review,
        }).unwrap();
        let loaded: LoadedMarkup = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(loaded.notes, markup.notes);
        assert_eq!(loaded.saved_views, markup.saved_views);
        assert!(valid_content(&scene, &loaded.notes, &loaded.saved_views));
        let mut restored = Markup::default();
        let hot = serde_json::to_vec(&markup.hot_notes()).unwrap();
        restored.restore_hot_notes(serde_json::from_slice(&hot).unwrap(), &scene);
        assert_eq!(restored.hot_notes(), markup.hot_notes());
        scene.parts_review.show_all(&scene);
        let view = restored.saved_views[0].restore(&scene);
        assert_eq!(scene.parts_review.hidden_ids(), vec![1]);
        let mut actual = Camera::default();
        view.restore(&mut actual);
        assert_eq!(actual.style, camera.style);
        assert_eq!(actual.section_volume, camera.section_volume);
        assert_eq!(actual.explode, camera.explode);
        assert_eq!(actual.pan, camera.pan);
        assert_eq!(view.section(), review.view.section());
        assert!(view.section().0);
        assert_eq!(restored.report_notes(), vec!["#1 [Resolved] Confirm clearance"]);
        assert_eq!(restored.report_anchors(&camera), vec![(1, [0.4; 3])]);
        assert!(restored.report_anchors(&Camera::default()).is_empty());
        actual.clip = [1., 0., 0., 0.1];
        assert!(restored.report_anchors(&actual).is_empty());
        let mut invalid = restored.hot_notes();
        invalid.saved_views[0].hidden_parts.push(99);
        restored.restore_hot_notes(invalid, &scene);
        assert_eq!(restored.hot_notes(), markup.hot_notes());
    }

    #[test]
    fn history_tracks_commits_not_selection_or_draft_and_respects_the_save_point() {
        let scene = sample_scene();
        let mut markup = Markup::default();
        let clean = markup.hot_notes();
        markup.placing = true;
        markup.picked(Some([0.; 3]), &Camera::default(), &scene);
        markup.draft.as_mut().unwrap().text = "Finish".into();
        assert!(markup.unsaved());
        assert_eq!(markup.revision(), 0);
        markup.add_draft().unwrap();
        let added = markup.hot_notes();
        let revision = markup.revision();
        assert_ne!(revision, 0);
        markup.draft = Some(markup.notes[0].clone());
        markup.add_draft().unwrap();
        assert_eq!(revision, markup.revision());
        markup.restore_hot_notes(clean.clone(), &scene);
        assert!(!markup.unsaved());
        markup.restore_hot_notes(added.clone(), &scene);
        assert!(markup.unsaved());
        markup.saved();
        markup.draft = Some(markup.notes[0].clone());
        assert!(!markup.unsaved());
        markup.draft.as_mut().unwrap().callout = Callout::Circle;
        assert!(markup.unsaved());
        markup.add_draft().unwrap();
        assert_eq!(markup.notes.len(), 1);
        assert!(markup.unsaved());
        markup.restore_hot_notes(added, &scene);
        assert!(!markup.unsaved());
        markup.restore_hot_notes(clean, &scene);
        assert!(markup.unsaved());
    }

    #[test]
    fn markup_round_trips_pins_section_and_unit_overrides() {
        let scene = sample_scene();
        let camera = Camera::default();
        let mut tools = Tools::default();
        let pins: Vec<Pin> = serde_json::from_value(serde_json::json!([{
            "label": "Gap", "value": {"Length": 1.0}, "endpoints": [[0, 0, 0], [1, 0, 0]],
            "explode": 0, "legacy_explode": false
        }])).unwrap();
        tools.history.restore(pins.clone());
        tools.history.record("Angle", super::super::dimensions::Value::Angle(90.), None, &camera);
        tools.restore_section((true, 1, 0.25, true, None));
        for source in [Some(0.0254), None] {
            tools.source_units = source;
            tools.inches = true;
            let review = Review::capture_tools(&camera, &scene, &tools);
            let bytes = serde_json::to_vec(&MarkupFile {
                version: 1, model_sha256: "abc", notes: &[], saved_views: &[], review: &review,
            }).unwrap();
            let loaded: LoadedMarkup = serde_json::from_slice(&bytes).unwrap();
            let review = loaded.review.unwrap();
            assert!(review.valid(&scene));
            let mut restored = Tools::default();
            restored.source_units = Some(1.);
            restored.inches = false;
            review.restore_tools(&mut restored);
            assert_eq!(restored.history.pins(), pins);
            assert_eq!(restored.section_settings(), tools.section_settings());
            assert_eq!(restored.source_units, source);
            assert!(restored.inches);
        }
    }
}
