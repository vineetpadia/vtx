use super::*;
use egui::{Button, ScrollArea, SidePanel, Slider};

// Keep paste, mask, fabrication and courtyard artwork out of the initial
// composite. They remain individually addressable, in the file's stack order.
pub(super) fn initial(board: &Board) -> (Vec<bool>, usize) {
    let mut visible: Vec<_> = board
        .layers
        .iter()
        .map(|name| {
            name.ends_with(".Cu")
                || matches!(name.as_str(), "Edge.Cuts" | "F.SilkS" | "F.Silkscreen")
        })
        .collect();
    if !board
        .objects
        .iter()
        .any(|o| o.layers.iter().any(|&l| visible[l]))
    {
        visible.fill(true);
    }
    let active = board
        .layers
        .iter()
        .position(|name| name == "F.Cu")
        .or_else(|| visible.iter().position(|&v| v))
        .unwrap_or(0);
    (visible, active)
}

impl View {
    fn activate(&mut self, layer: usize) {
        if self.before_solo.is_some() {
            self.display.visible.fill(false);
        }
        self.display.active = layer;
        self.display.visible[layer] = true;
    }

    fn ensure_active(&mut self) {
        let d = &mut self.display;
        if d.visible.get(d.active) != Some(&true) {
            if let Some(next) = d.visible.iter().position(|&v| v) {
                d.active = next;
            }
        }
    }

    pub(super) fn step_layer(&mut self, step: isize) {
        let n = self.display.visible.len() as isize;
        if n > 0 {
            self.activate((self.display.active as isize + step).rem_euclid(n) as usize);
        }
    }

    fn solo(&mut self, layer: usize) {
        if let Some(saved) = self.before_solo.take() {
            if self.display.active == layer {
                self.display.visible = saved;
                self.ensure_active();
                return;
            }
            self.before_solo = Some(saved);
        } else {
            self.before_solo = Some(self.display.visible.clone());
        }
        self.activate(layer);
    }

    fn preset(&mut self, board: &Board, side: Option<&str>) {
        self.before_solo = None;
        for (id, name) in board.layers.iter().enumerate() {
            self.display.visible[id] = if let Some(side) = side {
                match name.strip_prefix(side) {
                    Some("Cu") => {
                        self.display.active = id;
                        true
                    }
                    Some("SilkS" | "Silkscreen") => true,
                    _ => name == "Edge.Cuts",
                }
            } else {
                name.ends_with(".Cu")
            };
        }
        self.ensure_active();
    }

    pub(super) fn layers(&mut self, ctx: &Context, scene: &Scene, active_before: usize) {
        let colors = palette(ctx);
        let max = (ctx.available_rect().width() - 120.).clamp(200., 340.);
        SidePanel::left("pcb.layers")
            .default_width(224.)
            .width_range(200.0..=max)
            .resizable(true)
            .frame(Frame::new().fill(colors.panel).inner_margin(9))
            .show(ctx, |ui| {
                compact(ui);
                self.layer_controls(ui, &scene.board);
                ui.separator();
                let height = ui.available_height().max(0.);
                let details = if self.has_selection() {
                    (height * 0.52).min(230.)
                } else {
                    0.
                };
                let height = (height - details).max(1.);
                ui.spacing_mut().item_spacing.y = 1.;
                let mut stack = ScrollArea::vertical()
                    .id_salt("stack")
                    .auto_shrink([false, false])
                    .max_height(height)
                    .min_scrolled_height(1.);
                if self.display.active != active_before {
                    let offset = self.display.active as f32 * 21. - (height - 20.) * 0.5;
                    stack = stack.vertical_scroll_offset(offset.max(0.));
                }
                stack.show_rows(ui, 20., scene.board.layers.len(), |ui, range| {
                    ui.spacing_mut().button_padding.y = 1.;
                    for id in range {
                        let name = &scene.board.layers[id];
                        ui.horizontal(|ui| {
                            if ui
                                .checkbox(&mut self.display.visible[id], "")
                                .on_hover_text(format!("Toggle {name}"))
                                .changed()
                            {
                                self.before_solo = None;
                                self.ensure_active();
                            }
                            swatch(ui, name);
                            let active = self.display.active == id;
                            let ink = if !self.display.visible[id] {
                                colors.muted
                            } else if active {
                                colors.accent
                            } else {
                                colors.ink
                            };
                            let button = Button::selectable(active, RichText::new(name).color(ink))
                                .right_text(if active { "Active" } else { "" })
                                .min_size(vec2(ui.available_width(), 20.))
                                .truncate();
                            let r = ui.add(button).on_hover_text(format!(
                                "{name} · Click to activate · Alt+click to solo"
                            ));
                            if r.clicked() {
                                if ui.input(|i| i.modifiers.alt) {
                                    self.solo(id);
                                } else {
                                    self.activate(id);
                                }
                            }
                        });
                    }
                });
                if self.has_selection() {
                    ui.separator();
                    self.inspector(ui, scene);
                }
            });
    }

    fn layer_controls(&mut self, ui: &mut Ui, board: &Board) {
        ui.horizontal(|ui| {
            ui.strong("Layers")
                .on_hover_text("Change active layer · PgUp / PgDn");
            let n = self.display.visible.iter().filter(|&&v| v).count();
            ui.weak(format!("{n} / {}", board.layers.len()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("Presets", |ui| {
                    for (label, side) in [
                        ("Front", Some("F.")),
                        ("Back", Some("B.")),
                        ("Copper only", None),
                    ] {
                        if ui.button(label).clicked() {
                            self.preset(board, side);
                            ui.close();
                        }
                    }
                    if ui.button("Reset layers").clicked() {
                        self.before_solo = None;
                        (self.display.visible, self.display.active) = initial(board);
                        self.display.dim = false;
                        self.display.opacity = 1.;
                        ui.close();
                    }
                });
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding.x = 5.;
            for (label, on) in [("All", true), ("None", false)] {
                if ui.button(label).clicked() {
                    self.before_solo = None;
                    self.display.visible.fill(on);
                }
            }
            let solo = Button::selectable(self.before_solo.is_some(), "Solo");
            if ui
                .add_enabled(!board.layers.is_empty(), solo)
                .on_hover_text("Isolate active layer / restore visibility")
                .clicked()
            {
                self.solo(self.display.active);
            }
            ui.toggle_value(&mut self.display.dim, "Dim")
                .on_hover_text("Dim inactive layers");
        });
        ui.horizontal(|ui| {
            ui.label("Opacity");
            ui.spacing_mut().slider_width = (ui.available_width() - 50.).max(42.);
            let mut percent = self.display.opacity * 100.;
            if ui
                .add(Slider::new(&mut percent, 0.0..=100.).suffix("%").integer())
                .changed()
            {
                self.display.opacity = percent / 100.;
            }
        });
    }
}
