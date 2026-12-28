//! A document owns its GPU scene and review state. The window, settings store,
//! recent-file worker and capture queue stay shared when the active tab changes.
use super::{
    camera::Camera,
    comparison, file_review, hot, markup,
    model::{self, Scene, UploadTarget},
    ui, undo, App, Viewer,
};
use std::{mem, path::PathBuf};

const MAX_DOCUMENTS: usize = 6;

#[derive(Clone, Copy)]
pub enum Action {
    Select(usize),
    Close(usize),
    Compare(usize),
    Finish,
    Undo(bool),
}

#[derive(Default)]
pub struct Bar {
    pub active: usize,
    pub names: Vec<String>,
    pcb: Vec<bool>,
    pub compare: Option<usize>,
    pub options: comparison::Options,
    pub action: Option<Action>,
    pub undo: bool,
    pub redo: bool,
    pub loading: bool,
}

impl Bar {
    pub fn strip(&mut self, ctx: &egui::Context) {
        if self.names.len() < 2 {
            return;
        }
        egui::TopBottomPanel::top("documents")
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(12, 3)),
            )
            .show(ctx, |ui| {
                ui.add_enabled_ui(!self.loading, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        if self.pcb.get(self.active) == Some(&false) && self.pcb.iter().filter(|&&p| !p).count() > 1 {
                            ui.menu_button("Compare", |ui| {
                                ui.weak("Compare the current model with");
                                for i in 0..self.names.len() {
                                    if i != self.active && !self.pcb[i] && ui.button(&self.names[i]).clicked() {
                                        self.action = Some(Action::Compare(i));
                                        ui.close();
                                    }
                                }
                            });
                            ui.separator();
                        }
                        egui::ScrollArea::horizontal()
                            .id_salt("tabs")
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    for i in 0..self.names.len() {
                                        ui.push_id(i, |ui| {
                                            let label = &self.names[i];
                                            let r = ui
                                                .add_sized(
                                                    [154., 24.],
                                                    egui::Button::selectable(
                                                        i == self.active,
                                                        label,
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(label);
                                            if r.clicked() {
                                                self.action = Some(Action::Select(i));
                                            }
                                            if super::ui::close_button(ui)
                                                .on_hover_text("Close tab · Ctrl+W")
                                                .clicked()
                                                || r.middle_clicked()
                                            {
                                                self.action = Some(Action::Close(i));
                                            }
                                        });
                                    }
                                })
                            });
                    })
                });
            });
    }
    pub fn comparison(&mut self, ctx: &egui::Context) {
        let Some(index) = self.compare else { return };
        egui::TopBottomPanel::top("compare_controls").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Back")
                    .on_hover_text("Exit comparison · Esc")
                    .clicked()
                {
                    self.action = Some(Action::Finish);
                }
                self.options.show(ui);
            });
            ui.horizontal(|ui| {
                let width = (ui.available_width() / 2. - 6.).max(12.);
                for (side, i) in [("A", self.active), ("B", index)] {
                    ui.add_sized(
                        [width, 20.],
                        egui::Label::new(format!("{side}   {}", self.names[i])).truncate(),
                    );
                }
            });
        });
    }
}

enum Contents {
    Cad(Scene),
    Board(super::pcb::Document),
}

impl Contents {
    fn cad(&self) -> Option<&Scene> {
        match self {
            Self::Cad(scene) => Some(scene),
            Self::Board(_) => None,
        }
    }
}

struct Document {
    path: PathBuf,
    stamp: Option<file_review::Stamp>,
    contents: Contents,
    camera: Camera,
    tools: ui::Tools,
    journal: undo::Journal,
}

#[derive(Default)]
pub struct Workspace {
    parked: Vec<Document>,
    active: usize,
    pub comparison: Option<comparison::Comparison>,
    before: Option<Camera>,
}

// Parked documents retain logical tab order, excluding the active slot.
fn parked_index(tab: usize, active: usize) -> usize {
    tab - usize::from(tab > active)
}

impl Workspace {
    pub(super) fn hot_snapshot<'a>(
        &'a self,
        camera: &'a Camera,
    ) -> (&'a Camera, Option<hot::Layout>) {
        let tabs = (!self.parked.is_empty()).then(|| hot::Layout {
            active: self.active,
            parked: self
                .parked
                .iter()
                .map(|d| {
                    hot::Tab::capture(Some(&d.path), &d.camera, d.contents.cad(), Some(&d.tools))
                })
                .collect(),
        });
        (self.before.as_ref().unwrap_or(camera), tabs)
    }

    // Stage every inactive document before installing the workspace. Never
    // block the event loop importing parked models after the window appears.
    pub(super) fn from_hot(layout: &hot::Layout, viewer: &Viewer) -> super::Result<Self> {
        if viewer.reveal.is_none()
            || layout.active > layout.parked.len()
            || layout.parked.len() >= MAX_DOCUMENTS
        {
            return Err("cannot restore hot tab layout".into());
        }
        let uploader = UploadTarget::ready(viewer.renderer.uploader.clone());
        let mut parked = Vec::with_capacity(layout.parked.len());
        for tab in &layout.parked {
            let path = tab.model.clone().ok_or("missing parked model")?;
            let stamp = markup::stamp(&path);
            let scene = model::load(&path, &uploader)?;
            let mut camera = Camera::default();
            camera.base = super::axes::load(&path, camera.base);
            camera.fit(&scene, viewer.aspect());
            let mut tools = ui::Tools::default();
            tools.markup.set_model(path.clone(), stamp);
            tab.apply(&mut camera, &scene, &mut tools)?;
            parked.push(Document {
                path,
                stamp,
                contents: Contents::Cad(scene),
                camera,
                tools,
                journal: Default::default(),
            });
        }
        Ok(Self {
            parked,
            active: layout.active,
            ..Self::default()
        })
    }

    pub fn reference(&self, tab: usize) -> Option<(&Scene, Option<f64>)> {
        if tab == self.active {
            return None;
        }
        let doc = self.parked.get(parked_index(tab, self.active))?;
        let scene = doc.contents.cad()?;
        Some((scene, scene.meters_per_unit.or(doc.tools.source_units)))
    }
    pub fn comparison_pair(&mut self, tab: usize) -> Option<(&mut comparison::Comparison, &Scene)> {
        if tab == self.active {
            return None;
        }
        let other = self.parked.get(parked_index(tab, self.active))?;
        Some((self.comparison.as_mut()?, other.contents.cad()?))
    }
    pub fn unsaved(&self) -> bool {
        self.parked.iter().any(|d| d.tools.markup.unsaved())
    }
}

impl Viewer {
    pub fn comparing(&self) -> bool {
        self.workspace.comparison.is_some()
    }
    pub fn navigation_size(&self) -> [u32; 2] {
        if self.comparing() {
            if let Some(ui) = &self.ui {
                return ui.tools.bar.options.view_size(self.size());
            }
        }
        if let Some(quad) = &self.quad {
            return quad.pane_size();
        }
        self.size()
    }
    fn end_compare(&mut self) {
        if let Some(camera) = self.workspace.before.take() {
            self.camera = camera;
            self.scene_dirty = true;
        }
        self.workspace.comparison = None;
        if let Some(ui) = &mut self.ui {
            ui.tools.bar.compare = None;
        }
    }
    pub fn refresh_tabs(&mut self) {
        let Some(ui) = &mut self.ui else { return };
        ui.tools.analysis.tabs_changed();
        let mut names: Vec<_> = self
            .workspace
            .parked
            .iter()
            .map(|d| super::model_name(&d.path))
            .collect();
        let mut pcb: Vec<_> = self.workspace.parked.iter().map(|d| matches!(d.contents, Contents::Board(_))).collect();
        if self.scene.is_some() || self.pcb.is_some() {
            names.insert(self.workspace.active, self.name.clone());
            pcb.insert(self.workspace.active, self.pcb.is_some());
        }
        ui.tools.bar.pcb = pcb;
        // Different revisions often have the same filename in different folders.
        let workspace = &self.workspace;
        let labels: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                if names
                    .iter()
                    .filter(|n| n.eq_ignore_ascii_case(name))
                    .count()
                    < 2
                {
                    return name.clone();
                }
                let path = if i == workspace.active {
                    ui.tools.markup.model_path()
                } else {
                    Some(
                        workspace.parked[parked_index(i, workspace.active)]
                            .path
                            .as_path(),
                    )
                };
                let parent = path
                    .and_then(|p| p.parent())
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                format!("{} · {parent}/{name}", i + 1)
            })
            .collect();
        ui.tools.bar.names = labels;
        ui.tools.bar.active = self.workspace.active;
        ui.tools.bar.loading = false;
        self.window.request_redraw();
    }
    fn take_document(&mut self, path: PathBuf, stamp: Option<file_review::Stamp>) -> Document {
        self.end_compare();
        self.interaction.reset();
        self.dragging = None;
        let ui = self.ui.as_mut().unwrap();
        let mut tools = mem::take(&mut ui.tools);
        tools.release_inactive(&self.renderer);
        if let Some(scene) = &mut self.scene {
            // Rebuild optional display buffers lazily rather than keeping
            // every inactive tab's style variants resident on the GPU.
            scene.parts_review.paint = Default::default();
        }
        ui.tools.preferences = mem::take(&mut tools.preferences);
        ui.tools.recent = mem::take(&mut tools.recent);
        tools.bar = Bar::default();
        Document {
            path,
            stamp,
            contents: match self.pcb.take() {
                Some(board) => Contents::Board(board),
                None => Contents::Cad(self.scene.take().unwrap()),
            },
            camera: self.camera.clone(),
            tools,
            journal: mem::take(&mut self.journal),
        }
    }
    pub fn park_for_open(&mut self, path: PathBuf, stamp: Option<file_review::Stamp>) {
        let doc = self.take_document(path, stamp);
        self.workspace.parked.insert(self.workspace.active, doc);
        self.workspace.active = self.workspace.parked.len();
    }
    pub fn confirm_all(&self) -> bool {
        if !self.workspace.unsaved() {
            return self.confirm_discard_markup();
        }
        rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Unsaved reviews")
            .set_description("Discard unsaved review changes in all open tabs?")
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
            == rfd::MessageDialogResult::Yes
    }
    pub fn observe(&mut self) {
        if self.comparing() {
            return;
        }
        if let (Some(scene), Some(ui)) = (&self.scene, &mut self.ui) {
            let moving = self.dragging.is_some() || ui.ctx.input(|i| i.pointer.any_down());
            self.journal.observe(&ui.tools, &self.camera, scene, moving);
            ui.tools.bar.undo = self.journal.can_undo();
            ui.tools.bar.redo = self.journal.can_redo();
        }
    }
}

impl App {
    pub fn cycle_tab(&mut self) -> bool {
        let Some(v) = self.viewer.as_ref() else { return false };
        let Some(ui) = v.ui.as_ref() else { return false };
        let m = v.modifiers;
        let bar = &ui.tools.bar;
        let n = bar.names.len();
        if v.comparing() || n < 2 || m.alt_key() || !(m.control_key() || m.super_key()) {
            return false;
        }
        let next = (bar.active + if m.shift_key() { n - 1 } else { 1 }) % n;
        self.tab_action(Action::Select(next));
        true
    }

    pub fn reuse_tab(&mut self, path: &std::path::Path) -> bool {
        let Some(v) = &self.viewer else { return false };
        if self.current_file.as_deref() == Some(path) {
            return true;
        }
        if let Some(index) = v.workspace.parked.iter().position(|d| d.path == path) {
            let tab = index + usize::from(index >= v.workspace.active);
            self.tab_action(Action::Select(tab));
            return true;
        }
        if v.workspace.parked.len() + 1 >= MAX_DOCUMENTS {
            self.queued.clear();
            v.show_error(
                "Open model",
                "Close a tab before opening another model (six open models maximum).",
            );
            return true;
        }
        false
    }
    pub fn tab_action(&mut self, action: Action) {
        if matches!(action, Action::Select(_) | Action::Close(_)) {
            self.cancel_pcb();
        }
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        if v.ui.is_none() || (v.scene.is_none() && v.pcb.is_none()) || self.loading {
            return;
        }
        v.window.request_redraw();
        let active = v.workspace.active;
        let count = v.workspace.parked.len() + 1;
        match action {
            Action::Finish => {
                v.end_compare();
                return;
            }
            Action::Compare(index) => {
                if index >= count || active == index || v.scene.is_none() || v.workspace.reference(index).is_none() {
                    return;
                }
                v.end_compare();
                v.interaction.reset();
                v.workspace.before = Some(v.camera.clone());
                v.workspace.comparison = Some(comparison::Comparison::new(
                    &v.renderer.uploader.device,
                    v.config.format,
                ));
                let tools = &mut v.ui.as_mut().unwrap().tools;
                tools.release_inactive(&v.renderer);
                tools.bar.compare = Some(index);
                v.scene_dirty = true;
                return;
            }
            Action::Undo(redo) => {
                if v.comparing() || v.scene.is_none() {
                    return;
                }
                v.observe();
                let scene = v.scene.as_ref().unwrap();
                let tools = &mut v.ui.as_mut().unwrap().tools;
                let rev = scene.parts_review.visibility_revision();
                if v.journal.step(redo, tools, &mut v.camera, scene) {
                    v.interaction.reset();
                    tools.indexing = false;
                    if scene.parts_review.visibility_revision() != rev {
                        v.parts_visibility_changed();
                    }
                    v.scene_dirty = true;
                }
                return;
            }
            Action::Select(index) | Action::Close(index) => {
                if index >= count {
                    return;
                }
                let close = matches!(action, Action::Close(_));
                if close && index != active {
                    let i = parked_index(index, active);
                    if v.workspace.parked[i].tools.markup.unsaved()
                        && rfd::MessageDialog::new()
                            .set_parent(&*v.window)
                            .set_title("Unsaved review")
                            .set_description(format!(
                                "Discard changes in {}?",
                                super::model_name(&v.workspace.parked[i].path)
                            ))
                            .set_buttons(rfd::MessageButtons::YesNo)
                            .show()
                            != rfd::MessageDialogResult::Yes
                    {
                        return;
                    }
                    v.end_compare();
                    v.workspace.parked.remove(i);
                    if index < active {
                        v.workspace.active -= 1;
                    }
                    v.refresh_tabs();
                    return;
                }
                if !close && index == active {
                    return;
                }
                if close && !v.confirm_discard_markup() {
                    return;
                }
                let Some(path) = self.current_file.take() else {
                    return;
                };
                let previous = v.take_document(path, self.current_stamp.take());
                let next = if close {
                    active.min(count.saturating_sub(2))
                } else {
                    index
                };
                if !close {
                    v.workspace.parked.insert(active, previous);
                }
                let ui = v.ui.as_mut().unwrap();
                if v.workspace.parked.is_empty() {
                    v.name.clear();
                    v.window.set_title(super::EMPTY_TITLE);
                    v.workspace.active = 0;
                } else {
                    let mut doc = v.workspace.parked.remove(next);
                    v.workspace.active = next;
                    self.current_stamp = doc.stamp;
                    v.name = super::model_name(&doc.path);
                    v.window.set_title(&format!("VTX  ·  {}", v.name));
                    self.current_file = Some(doc.path);
                    match doc.contents {
                        Contents::Cad(scene) => v.scene = Some(scene),
                        Contents::Board(board) => v.pcb = Some(board),
                    }
                    if let Some(quad) = &mut v.quad { quad.reset(); }
                    v.camera = doc.camera;
                    v.saved_base = v.camera.base;
                    v.journal = doc.journal;
                    doc.tools.recent = mem::take(&mut ui.tools.recent);
                    doc.tools.preferences = mem::take(&mut ui.tools.preferences);
                    let prefs = doc.tools.preferences.store.prefs().clone();
                    doc.tools.apply_units(&prefs);
                    v.camera.light_background = if super::theme::hosted(&ui.ctx) {
                        ui.ctx.theme() == egui::Theme::Light
                    } else { prefs.light_background() };
                    ui.tools = doc.tools;
                }
                v.scene_dirty = true;
                v.set_activity(ui::Activity::Idle);
                v.refresh_tabs();
                self.reset_watch();
            }
        }
    }
}
