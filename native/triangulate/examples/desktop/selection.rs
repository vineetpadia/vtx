//! Viewport actions share the Parts selection; only the picked face is transient.
use super::{camera::Camera, model::Scene, parts, picking::Hit};
use egui::{Context, Pos2};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Focus,
    Hide,
    Isolate,
    Transparent,
    Restore,
    Normal,
    Section,
    /// Stand the model on the opposite side, or turn this face to the viewer.
    Top,
    Front,
    CopyName,
    Note,
}

#[derive(Default)]
pub struct Selection {
    face: Option<Hit>,
    menu: Option<Pos2>,
    pub action: Option<Action>,
    pub orient: Option<super::axes::Change>,
    /// A place to write a note about.
    pub note: Option<[f32; 3]>,
}

impl Selection {
    pub fn pick(&mut self, scene: &Scene, hit: Option<Hit>, menu: Option<Pos2>) -> bool {
        let id = hit
            .and_then(|h| h.component)
            .filter(|&id| scene.explosion.as_ref().is_some_and(|e| e.contains(id)));
        self.face = hit.filter(|h| h.normal.is_some()).map(|mut h| {
            h.component = id;
            h
        });
        self.menu = menu.filter(|_| {
            id.is_some() || self.face.is_some() || {
                let state = scene.parts_review.state();
                state.has_hidden() || state.has_transparency()
            }
        });
        scene.parts_review.select(scene, id)
    }

    /// Select a part by name rather than by clicking it.
    pub fn pick_part(&mut self, scene: &Scene, id: usize) {
        self.face = None;
        self.menu = None;
        scene.parts_review.select(scene, Some(id));
    }

    pub fn dismiss(&mut self) -> bool {
        self.menu.take().is_some()
    }
    pub fn open(&self) -> bool {
        self.menu.is_some()
    }
    pub fn invalidate(&mut self) {
        *self = Self::default();
    }

    pub fn run(
        &mut self,
        ctx: &Context,
        scene: &Scene,
        camera: &mut Camera,
        aspect: f32,
    ) -> (bool, Option<super::section::Plane>) {
        use Action::*;
        let parts = &scene.parts_review;
        let state = parts.state();
        let selected = state.selected().filter(|&id| state.visible(id));
        if self.face.is_some_and(|h| h.component != selected) {
            self.face = None;
        }
        if let Some(pos) = self.menu {
            let popup = egui::Area::new(egui::Id::new("surface_actions"))
                .fixed_pos(pos)
                .movable(false)
                .order(egui::Order::Foreground)
                .default_size(egui::vec2(205., 380.))
                .fade_in(false)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style())
                        .show(ui, |ui| {
                            ui.set_width(195.);
                            let mut action = None;
                            let mut item = |ui: &mut egui::Ui, label: &str, key: &str, command| {
                                if ui
                                    .add(
                                        egui::Button::new(label)
                                            .shortcut_text(key)
                                            .frame(false)
                                            .min_size(egui::vec2(195., 24.)),
                                    )
                                    .clicked()
                                {
                                    action = Some(command);
                                }
                            };
                            if let Some(id) = selected {
                                let label = parts
                                    .labels
                                    .get(&id)
                                    .cloned()
                                    .unwrap_or_else(|| format!("Part {}", id + 1));
                                ui.add(
                                    egui::Label::new(egui::RichText::new(parts::leaf(&label)).strong())
                                        .truncate(),
                                )
                                .on_hover_text(label);
                                ui.separator();
                                item(ui, "Zoom to selection", "F", Focus);
                                item(ui, "Isolate", "I", Isolate);
                                item(ui, "Hide", "H", Hide);
                                item(
                                    ui,
                                    if state.transparent(id) {
                                        "Restore opacity"
                                    } else {
                                        "Make transparent"
                                    },
                                    "T",
                                    Transparent,
                                );
                                if parts.labels.contains_key(&id) {
                                    item(ui, "Copy part name", "", CopyName);
                                }
                            }
                            if self.face.is_some() {
                                if selected.is_some() {
                                    ui.separator();
                                }
                                item(ui, "Note", "", Note);
                                item(ui, "Look straight at", "N", Normal);
                                item(ui, "Section through face", "", Section);
                                item(ui, "Set as Top", "", Top);
                                item(ui, "Set as Front", "", Front);
                            }
                            if state.has_hidden() || state.has_transparency() {
                                ui.separator();
                                item(ui, "Show all", "Shift+H", Restore);
                            }
                            action
                        })
                        .inner
                });
            if let Some(action) = popup.inner {
                self.action = Some(action);
                self.menu = None;
            } else if popup.response.clicked_elsewhere() {
                self.menu = None;
            }
        }
        drop(state);
        let Some(action) = self.action.take() else {
            return (false, None);
        };
        self.menu = None;
        let mut plane = None;
        let changed = match (action, selected) {
            (Focus, Some(id)) => {
                if let Some(bounds) = parts::component_bounds(scene, id, camera) {
                    camera.fit_bounds(scene, bounds, aspect);
                }
                true
            }
            (Hide, Some(id)) => {
                parts.select(scene, None);
                parts.show(scene, &[id], false)
            }
            (Isolate, Some(id)) => parts.isolate(scene, id),
            (Transparent, Some(id)) => parts.toggle_transparent(scene, id),
            (Restore, _) => parts.show_all(scene),
            (CopyName, Some(id)) => {
                if let Some(name) = parts.labels.get(&id) {
                    ctx.copy_text(super::parts::leaf(name).to_owned());
                }
                false
            }
            (Note, _) => {
                self.note = self.face.map(|hit| hit.point);
                false
            }
            (Top | Front, _) => {
                self.orient = self.face.and_then(|hit| hit.normal)
                    .map(if action == Top { super::axes::Change::Top } else { super::axes::Change::Front });
                false
            }
            (Normal | Section, _) => {
                if let Some(Hit {
                    normal: Some(normal),
                    point,
                    ..
                }) = self.face
                {
                    if action == Section {
                        plane = super::section::Plane::through(
                            normal.map(f64::from),
                            point.map(f64::from),
                        );
                    } else {
                        camera.look_at_plane(normal, false);
                        if let Some(bounds) =
                            selected.and_then(|id| parts::component_bounds(scene, id, camera))
                        {
                            camera.fit_bounds(scene, bounds, aspect);
                        } else {
                            camera.frame(scene, aspect);
                        }
                    }
                }
                true
            }
            _ => false,
        };
        (changed, plane)
    }
}
