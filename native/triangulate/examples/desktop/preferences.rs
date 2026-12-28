//! The inspector and the JSON editor both commit through the same validated store.
use super::{
    settings::{Background, Preferences, Store},
    theme,
};
use egui::{RichText, Ui};

#[derive(Default)]
pub struct Panel {
    pub store: Store,
    draft: Option<Draft>,
    reset: bool,
}

struct Draft {
    text: String,
    original: Preferences,
    error: Option<String>,
}

fn heading(ui: &mut Ui, title: &str) {
    ui.add_space(4.);
    ui.label(
        RichText::new(title)
            .strong()
            .color(theme::palette(ui.ctx()).accent),
    );
}

fn optional(ui: &mut Ui, label: &str, value: &mut Option<bool>) {
    ui.horizontal(|ui| {
        let title = ui.label(label);
        egui::ComboBox::from_id_salt(label)
            .width(94.)
            .selected_text(match value {
                Some(true) => "On",
                Some(false) => "Off",
                None => "Default",
            })
            .show_ui(ui, |ui| {
                for (v, name) in [(None, "Default"), (Some(true), "On"), (Some(false), "Off")] {
                    ui.selectable_value(value, v, name);
                }
            })
            .response
            .labelled_by(title.id);
    });
}

impl Panel {
    /// Returns true when the editor occupies the entire inspector.
    pub fn show(&mut self, ui: &mut Ui) -> bool {
        let colors = theme::palette(ui.ctx());
        if let Some(error) = self.store.error() {
            ui.colored_label(
                colors.warning,
                format!("Using last valid settings. {error}"),
            );
        }
        if self.draft.is_some() {
            self.json(ui);
            return true;
        }
        let mut prefs = self.store.prefs().clone();
        ui.horizontal(|ui| {
            if ui.button("Edit settings.json").clicked() {
                self.draft = Some(Draft {
                    text: serde_json::to_string_pretty(&prefs).unwrap_or_default(),
                    original: prefs.clone(),
                    error: None,
                });
                self.reset = false;
            }
            if ui.button("Reset…").clicked() {
                self.reset = true;
            }
        });
        if self.reset {
            ui.label("Restore all default preferences?");
            ui.horizontal(|ui| {
                if ui.button("Restore defaults").clicked() {
                    prefs = Preferences::default();
                    self.reset = false;
                }
                if ui.button("Cancel").clicked() {
                    self.reset = false;
                }
            });
        }
        heading(ui, "Appearance");
        if theme::hosted(ui.ctx()) {
            ui.label("Theme and canvas follow Atto");
        } else {
            ui.checkbox(&mut prefs.dark, "Dark mode");
            ui.horizontal_wrapped(|ui| {
                ui.label("Canvas");
                for (bg, label) in [
                    (Background::Theme, "Auto"),
                    (Background::Light, "Light"),
                    (Background::Dark, "Dark"),
                ] {
                    ui.selectable_value(&mut prefs.background, bg, label);
                }
            });
        }
        egui::ComboBox::from_id_salt("display-default")
            .selected_text(prefs.display_style.label())
            .width(180.)
            .show_ui(ui, |ui| {
                for style in super::camera::DisplayStyle::ALL {
                    ui.selectable_value(&mut prefs.display_style, style, style.label());
                }
            })
            .response
            .on_hover_text("Default display style for new models");
        ui.checkbox(&mut prefs.cube, "Orientation cube");
        ui.checkbox(&mut prefs.z_up, "New models are Z up")
            .on_hover_text("For STEP, STL, 3MF, OBJ, PLY and IGES. Change one model from Views, Orientation.");
        ui.checkbox(&mut prefs.edges, "Edge outlines");
        ui.checkbox(&mut prefs.orthographic, "Orthographic projection");
        heading(ui, "Measurements");
        ui.horizontal(|ui| {
            ui.label("Display units");
            ui.selectable_value(&mut prefs.inches, false, "mm");
            ui.selectable_value(&mut prefs.inches, true, "in");
        });
        ui.checkbox(&mut prefs.snap, "Snap to geometry");
        heading(ui, "Navigation");
        optional(ui, "Reverse wheel", &mut prefs.reverse_wheel);
        optional(ui, "Zoom to center", &mut prefs.zoom_center);
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Orbit speed");
            let id = ui.id().with("orbit-speed");
            let mut speed = ui
                .data(|d| d.get_temp::<f32>(id))
                .or(prefs.rotate_speed)
                .unwrap_or(1.);
            let input = ui
                .add(
                    egui::DragValue::new(&mut speed)
                        .range(0.1..=5.)
                        .speed(0.02)
                        .suffix("×"),
                )
                .labelled_by(label.id);
            if input.changed() && (input.dragged() || input.has_focus()) {
                ui.data_mut(|d| d.insert_temp(id, speed));
            } else if input.changed() || input.drag_stopped() || input.lost_focus() {
                if input.changed() || ui.data(|d| d.get_temp::<f32>(id)).is_some() {
                    prefs.rotate_speed = Some(speed);
                }
                ui.data_mut(|d| d.remove::<f32>(id));
            }
            if ui
                .selectable_label(prefs.rotate_speed.is_none(), "Default")
                .clicked()
            {
                prefs.rotate_speed = None;
            }
        });
        heading(ui, "Files and updates");
        ui.checkbox(&mut prefs.auto_reload, "Reload changed models");
        ui.checkbox(&mut prefs.remember_files, "Remember recent files");
        ui.checkbox(&mut prefs.step_cache, "Cache large STEP models")
            .on_hover_text("Store reusable geometry on this computer. Clear existing entries with vtx --clear-step-cache.");
        ui.checkbox(&mut prefs.auto_check, "Check for updates automatically");
        if prefs != *self.store.prefs() {
            self.store.save(prefs);
        }
        false
    }

    fn json(&mut self, ui: &mut Ui) {
        let path = self.store.path().display().to_string();
        let label = ui
            .horizontal(|ui| {
                let label = ui.strong("settings.json");
                if ui.button("Copy path").on_hover_text(&path).clicked() {
                    ui.ctx().copy_text(path.clone());
                }
                label.id
            })
            .inner;
        ui.add(egui::Label::new(RichText::new(&path).small()).truncate())
            .on_hover_text(path);
        ui.label("Save here or edit the file externally. Changes apply automatically.");
        let draft = self.draft.as_mut().unwrap();
        ui.add(
            egui::TextEdit::multiline(&mut draft.text)
                .font(egui::TextStyle::Monospace)
                .desired_width(ui.available_width())
                .desired_rows(16)
                .char_limit(32_768),
        )
        .labelled_by(label);
        let stale = draft.original != *self.store.prefs();
        if stale {
            ui.colored_label(
                theme::palette(ui.ctx()).warning,
                "Settings changed elsewhere. Reopen the editor to load them.",
            );
        }
        if let Some(error) = &draft.error {
            ui.colored_label(theme::palette(ui.ctx()).warning, error);
        }
        let mut done = false;
        let store = &mut self.store;
        ui.horizontal(|ui| {
            if ui.add_enabled(!stale, egui::Button::new("Save")).clicked() {
                match Preferences::parse(draft.text.as_bytes()) {
                    Ok(prefs) => {
                        draft.error = None;
                        done = store.save(prefs);
                    }
                    Err(e) => draft.error = Some(e.to_string()),
                }
            }
            done |= ui.button("Cancel").clicked();
        });
        if done {
            self.draft = None;
        }
    }
}
