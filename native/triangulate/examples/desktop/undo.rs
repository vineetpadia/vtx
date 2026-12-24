//! One journal per document. Observe both sides of a frame, and seed a fresh
//! journal after loading a model or review. Only changed domains travel on
//! the stacks: a camera edit never copies annotations or rewinds a draft.
use super::{
    camera::Camera, dimensions::Pin, markup::HotNotes, model::Scene, parts::Visibility, ui::Tools,
};
use std::{
    collections::VecDeque,
    mem,
    time::{Duration, Instant},
};

const LIMIT: usize = 64;
const WHEEL_GAP: Duration = Duration::from_millis(300);

type Section = (bool, usize, f32, bool, Option<[f32; 3]>);
struct View {
    camera: Camera,
    section: Section,
}

#[derive(Clone, Copy, PartialEq)]
enum Motion {
    Navigate,
    Zoom,
    Section,
    Explode,
}

impl View {
    // Clip is derived from the tool settings (and temporarily disabled while
    // picking). Lighting and background belong to the viewer preferences.
    fn change(&self, camera: &Camera, section: Section) -> (bool, Option<Motion>) {
        let old = &self.camera;
        let (on, axis, _, flip, normal) = self.section;
        if old.style != camera.style
            || old.base != camera.base
            || old.edges != camera.edges
            || old.orthographic != camera.orthographic
            || old.legacy_explode != camera.legacy_explode
            || (on, axis, flip, normal) != (section.0, section.1, section.3, section.4)
            || mem::discriminant(&old.section_volume) != mem::discriminant(&camera.section_volume)
        {
            return (true, None);
        }
        let motion = if old.section_volume != camera.section_volume || self.section != section {
            Some(Motion::Section)
        } else if old.explode != camera.explode {
            Some(Motion::Explode)
        } else if old.zoom != camera.zoom {
            Some(Motion::Zoom) // cursor-centered zoom can also pan
        } else if old.rotation != camera.rotation || old.pan != camera.pan {
            Some(Motion::Navigate)
        } else {
            None
        };
        (motion.is_some(), motion)
    }

    fn apply(&self, tools: &mut Tools, camera: &mut Camera) {
        if camera.explode != self.camera.explode
            || camera.legacy_explode != self.camera.legacy_explode
        {
            tools.selection.invalidate();
            tools.index = None;
            tools.index_failed = false;
            tools.clear();
        }
        *camera = Camera {
            light_background: camera.light_background,
            cad_lighting: camera.cad_lighting,
            ..self.camera.clone()
        };
        tools.restore_section(self.section);
    }
}

struct Current {
    view: View,
    visibility: Visibility,
    notes: HotNotes,
    pins: Vec<Pin>,
    parts_revision: (u64, u64),
    notes_revision: u64,
}

#[derive(Default)]
struct Edit {
    view: Option<View>,
    visibility: Option<Visibility>,
    notes: Option<HotNotes>,
    pins: Option<Vec<Pin>>,
}

#[derive(Default)]
pub struct Journal {
    current: Option<Current>,
    undo: VecDeque<Edit>,
    redo: Vec<Edit>,
    gesture: Option<(Motion, Instant, bool)>,
}

impl Journal {
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn observe(&mut self, tools: &Tools, camera: &Camera, scene: &Scene, moving: bool) {
        let parts_revision = scene.parts_review.review_revision();
        let notes_revision = tools.markup.revision();
        let section = tools.section_settings();
        let Some(current) = &mut self.current else {
            self.current = Some(Current {
                view: View {
                    camera: camera.clone(),
                    section,
                },
                visibility: scene.parts_review.visibility(),
                notes: tools.markup.hot_notes(),
                pins: tools.history.pins(),
                parts_revision,
                notes_revision,
            });
            return;
        };
        let mut edit = Edit::default();
        if parts_revision != current.parts_revision {
            current.parts_revision = parts_revision;
            let visibility = scene.parts_review.visibility();
            if visibility != current.visibility {
                edit.visibility = Some(mem::replace(&mut current.visibility, visibility));
            }
        }
        if notes_revision != current.notes_revision {
            current.notes_revision = notes_revision;
            let previous = mem::replace(&mut current.notes, tools.markup.hot_notes());
            // Save updates the clean baseline, but isn't itself undoable.
            if tools.markup.unsaved() && previous != current.notes {
                edit.notes = Some(previous);
            }
        }
        if !tools.history.pins_match(&current.pins) {
            edit.pins = Some(mem::replace(&mut current.pins, tools.history.pins()));
        }
        let discrete = edit.visibility.is_some() || edit.notes.is_some() || edit.pins.is_some();
        let (changed, motion) = current.view.change(camera, section);
        if !changed && !discrete {
            if !moving {
                // Some input paths report motion only on the wheel event itself.
                self.gesture = self
                    .gesture
                    .and_then(|(kind, at, _)| (kind == Motion::Zoom).then_some((kind, at, false)));
            }
            return;
        }
        if changed {
            edit.view = Some(mem::replace(
                &mut current.view,
                View {
                    camera: camera.clone(),
                    section,
                },
            ));
        }
        self.redo.clear();
        let previous = self.gesture.take();
        if let Some(kind) = motion.filter(|_| !discrete) {
            let now = Instant::now();
            let merge = previous.is_some_and(|(last, at, dragging)| {
                last == kind
                    && (dragging || (kind == Motion::Zoom && now.duration_since(at) <= WHEEL_GAP))
            });
            if moving || kind == Motion::Zoom {
                self.gesture = Some((kind, now, moving));
            }
            if merge {
                // A drag back to its starting point isn't an undo step.
                if let Some(start) = self.undo.back().and_then(|e| e.view.as_ref()) {
                    if !start.change(camera, section).0 {
                        self.undo.pop_back();
                        self.gesture = None;
                    }
                }
                return;
            }
        }
        if self.undo.len() == LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(edit);
    }

    pub fn step(
        &mut self,
        redo: bool,
        tools: &mut Tools,
        camera: &mut Camera,
        scene: &Scene,
    ) -> bool {
        let Some(current) = &mut self.current else {
            return false;
        };
        let edit = if redo {
            self.redo.pop()
        } else {
            self.undo.pop_back()
        };
        let Some(mut edit) = edit else { return false };
        self.gesture = None;
        tools.cancel_pending();
        tools.hovered = None;
        if let Some(view) = &mut edit.view {
            mem::swap(view, &mut current.view);
            current.view.apply(tools, camera);
        }
        if let Some(visibility) = &mut edit.visibility {
            mem::swap(visibility, &mut current.visibility);
            scene
                .parts_review
                .restore_visibility(scene, &current.visibility);
            current.parts_revision = scene.parts_review.review_revision();
        }
        if let Some(notes) = &mut edit.notes {
            mem::swap(notes, &mut current.notes);
            tools.markup.restore_hot_notes(current.notes.clone(), scene);
        }
        if let Some(pins) = &mut edit.pins {
            mem::swap(pins, &mut current.pins);
            tools.history.restore_pin_state(&current.pins);
            current.pins = tools.history.pins();
            if super::pin_cache::save(
                &tools.markup,
                &tools.history,
                tools.source_units,
                tools.inches,
            )
            .is_err()
            {
                tools.markup.mark_dirty();
            }
        }
        current.notes_revision = tools.markup.revision();
        if redo {
            self.undo.push_back(edit);
        } else {
            self.redo.push(edit);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Scene {
        Scene {
            explosion: None,
            parts_review: Default::default(),
            raster_size: None,
            curves: Vec::new(),
            meters_per_unit: None,
            bounds: [[0.; 3], [1.; 3]],
            parts: Vec::new(),
            center: [0.5; 3],
            diameter: 1.732,
            triangles: 0,
            points: 0,
            lines: 0,
            plan_view: false,
            issues: 0,
            notice: None,
            retain_saved_preview: false,
            diagnostics: Vec::new(),
            upload_ms: 0.,
            gpu_wait_ms: 0.,
        }
    }

    #[test]
    fn drag_and_wheel_are_separate_steps_and_new_edit_branches() {
        let (mut j, mut t, mut c, s) = (
            Journal::default(),
            Tools::default(),
            Camera::default(),
            scene(),
        );
        j.observe(&t, &c, &s, false);
        for i in 1..=20 {
            c.pan[0] = i as f32;
            j.observe(&t, &c, &s, true);
        }
        j.observe(&t, &c, &s, false);
        for zoom in [1.1, 1.2, 1.3] {
            c.zoom = zoom;
            j.observe(&t, &c, &s, false);
        }
        assert!(j.step(false, &mut t, &mut c, &s));
        assert_eq!((c.pan[0], c.zoom), (20., 1.));
        j.observe(&t, &c, &s, false);
        assert!(j.step(false, &mut t, &mut c, &s));
        assert_eq!(c.pan, [0.; 3]);
        assert!(!j.can_undo());
        assert!(j.step(true, &mut t, &mut c, &s));
        assert_eq!(c.pan[0], 20.);
        assert!(j.can_redo());
        c.orthographic = !c.orthographic;
        j.observe(&t, &c, &s, false);
        assert!(!j.can_redo());
    }

    #[test]
    fn selection_pending_and_draft_are_not_edits() {
        let (mut j, mut t, mut c, mut s) = (
            Journal::default(),
            Tools::default(),
            Camera::default(),
            scene(),
        );
        s.explosion = super::super::explode::Explosion::new(
            vec![Some([[0.; 3], [0.4; 3]]), Some([[0.6; 3], [1.; 3]])],
            Vec::new(),
            s.center,
            s.diameter, &Default::default());
        j.observe(&t, &c, &s, false);
        t.pending = true;
        t.markup.placing = true;
        t.markup.picked(Some([0.; 3]), &c, &s);
        let draft = t.markup.hot_notes();
        s.parts_review.select(&s, Some(1));
        j.observe(&t, &c, &s, false);
        assert!(!j.can_undo());
        s.parts_review.toggle_transparent(&s, 0);
        j.observe(&t, &c, &s, false);
        s.parts_review.show(&s, &[1], false);
        t.restore_section((true, 2, 0.3, true, None));
        c.style = super::super::camera::DisplayStyle::XRay;
        j.observe(&t, &c, &s, false);
        assert!(j.step(false, &mut t, &mut c, &s));
        assert!(!t.section && s.parts_review.state().visible(1));
        assert!(s.parts_review.state().visible_transparency());
        assert!(j.step(false, &mut t, &mut c, &s));
        assert!(!s.parts_review.state().visible_transparency());
        assert_eq!(t.markup.hot_notes(), draft);
        for _ in 0..2 {
            j.observe(&t, &c, &s, false);
            assert!(j.step(true, &mut t, &mut c, &s));
        }
        assert_eq!(t.section_settings(), (true, 2, 0.3, true, None));
        assert!(!s.parts_review.state().visible(1));
        assert!(s.parts_review.state().transparent(0));
    }

    #[test]
    fn committed_notes_and_saved_views_round_trip() {
        let (mut j, mut t, mut c, s) = (
            Journal::default(),
            Tools::default(),
            Camera::default(),
            scene(),
        );
        j.observe(&t, &c, &s, false);
        let view = super::super::markup::Review::capture(&c, &s).view;
        let notes = serde_json::json!({
            "notes": [{"anchor": [0,0,0], "text": "Inspect", "view": view}],
            "saved_views": [{"name": "Front", "view": view, "hidden_parts": []}],
            "selected": null, "draft": null, "dirty": true
        });
        t.markup
            .restore_hot_notes(serde_json::from_value(notes).unwrap(), &s);
        let edited = t.markup.hot_notes();
        j.observe(&t, &c, &s, false);
        assert!(j.step(false, &mut t, &mut c, &s));
        assert_eq!(t.markup.hot_notes(), Tools::default().markup.hot_notes());
        j.observe(&t, &c, &s, false);
        assert!(j.step(true, &mut t, &mut c, &s));
        assert_eq!(t.markup.hot_notes(), edited);
    }

    #[test]
    fn pin_restore_without_model_identity_marks_unsaved() {
        let (mut j, mut t, mut c, s) = (
            Journal::default(),
            Tools::default(),
            Camera::default(),
            scene(),
        );
        j.observe(&t, &c, &s, false);
        let pins: Vec<Pin> = serde_json::from_value(serde_json::json!([{
            "label":"Width", "value":{"Length":2.0}, "endpoints":null,
            "explode":0.0, "legacy_explode":false
        }]))
        .unwrap();
        t.history.restore(pins.clone());
        j.observe(&t, &c, &s, false);
        assert!(j.step(false, &mut t, &mut c, &s));
        assert!(!t.history.has_pins());
        assert!(t.markup.unsaved());
        j.observe(&t, &c, &s, false);
        assert!(j.step(true, &mut t, &mut c, &s));
        assert_eq!(t.history.pins(), pins);
    }

    #[test]
    fn bounded_and_reset_on_new_document() {
        let (mut j, mut t, mut c, s) = (
            Journal::default(),
            Tools::default(),
            Camera::default(),
            scene(),
        );
        j.observe(&t, &c, &s, false);
        for _ in 0..LIMIT + 5 {
            c.edges = !c.edges;
            j.observe(&t, &c, &s, false);
        }
        assert_eq!(j.undo.len(), LIMIT);
        assert!(j.step(false, &mut t, &mut c, &s));
        j = Journal::default();
        j.observe(&t, &c, &s, false);
        assert!(!j.can_undo() && !j.can_redo());
    }
}
