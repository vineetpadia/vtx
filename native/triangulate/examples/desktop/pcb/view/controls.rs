use super::*;
use egui::{
    Align, Align2, Button, FontId, Layout, Margin, Painter, PopupCloseBehavior, TopBottomPanel,
};

impl View {
    pub(super) fn toolbar(&mut self, ctx: &Context, scene: &Scene) {
        let colors = palette(ctx);
        TopBottomPanel::top("pcb.tools")
            .exact_height(40.)
            .frame(
                Frame::new()
                    .fill(colors.panel)
                    .inner_margin(Margin::symmetric(10, 5)),
            )
            .show(ctx, |ui| {
                compact(ui);
                let width = ui.available_width();
                if width < 360. {
                    ui.spacing_mut().item_spacing.x = 2.;
                    ui.spacing_mut().button_padding = vec2(if width < 210. { 1. } else { 3. }, 4.);
                } else {
                    ui.spacing_mut().button_padding = vec2(8., 5.);
                }
                ui.horizontal_centered(|ui| {
                    if width >= 650. {
                        ui.label(RichText::new("VTX").size(14.).strong());
                        ui.label(RichText::new("PCB").color(colors.muted));
                        ui.add_space(8.);
                    }
                    if width >= 580.
                        && ui
                            .button("Open")
                            .on_hover_text("Open file · Ctrl+O")
                            .clicked()
                    {
                        self.open = true;
                    }
                    let open = self.layers_shown(ctx);
                    if ui
                        .selectable_label(open, "Layers")
                        .on_hover_text("Toggle layer panel · L")
                        .clicked()
                    {
                        self.layers_open = Some(!open);
                    }
                    if let Some(hit) = self.search.show(ui, scene) {
                        self.jump(scene, hit);
                    }
                    if ui
                        .selectable_label(
                            self.review_open,
                            if width >= 430. { "Inspect" } else { "I" },
                        )
                        .on_hover_text(
                            "Inspect by mm or UUID, load external islands, compare copper · I",
                        )
                        .clicked()
                    {
                        self.review_open = !self.review_open;
                    }
                    if ui
                        .selectable_label(false, "Fit")
                        .on_hover_text("Fit board · F / Home")
                        .clicked()
                    {
                        self.framed = Some(scene.index.bounds());
                    }
                    if ui
                        .selectable_label(self.display.flip, "Flip")
                        .on_hover_text("Mirror the board horizontally · B")
                        .clicked()
                    {
                        self.display.flip = !self.display.flip;
                    }
                    if width >= 360. {
                        ui.separator();
                    }
                    self.grid(ui, width);
                    self.filters(ui, width);
                    if ui.available_width() > 180. {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let b = &scene.board;
                            let text = format!(
                                "{} parts  ·  {} nets",
                                b.components.len(),
                                b.nets.len().saturating_sub(1)
                            );
                            ui.add(
                                egui::Label::new(RichText::new(text).size(12.).color(colors.muted))
                                    .truncate(),
                            )
                            .on_hover_text(format!(
                                "{} objects · {} layers · KiCad {}",
                                b.objects.len(),
                                b.layers.len(),
                                b.version
                            ));
                        });
                    }
                });
            });
    }

    pub(super) fn toggle_grid(&mut self) {
        self.display.grid = if self.display.grid > 0. {
            0.
        } else {
            self.grid_mm
        };
    }

    fn grid(&mut self, ui: &mut Ui, width: f32) {
        let mut on = self.display.grid > 0.;
        let step = self.grid_mm / self.unit_mm();
        let text = if width < 480. || !on {
            "Grid".to_owned()
        } else {
            format!("Grid  {} {}", number(step), self.unit())
        };
        let r = ui
            .selectable_label(on, text)
            .on_hover_text("Grid spacing · G toggles the grid");
        Popup::from_toggle_button_response(&r)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                compact(ui);
                ui.checkbox(&mut on, "Show grid");
                ui.separator();
                let mut value = step;
                let unit = self.unit_mm();
                ui.horizontal(|ui| {
                    ui.label("Spacing");
                    let editor = egui::DragValue::new(&mut value)
                        .speed(if self.mils { 1. } else { 0.01 })
                        .range(0.001 / unit..=100. / unit)
                        .max_decimals(4)
                        .suffix(format!(" {}", self.unit()));
                    if ui.add(editor).changed() {
                        self.grid_mm = value * unit;
                        on = true;
                    }
                });
                let steps = if self.mils {
                    [1., 5., 10., 25., 50., 100.]
                } else {
                    [0.05, 0.1, 0.25, 0.5, 1., 2.5]
                };
                for row in steps.chunks(3) {
                    ui.horizontal(|ui| {
                        for &n in row {
                            if ui
                                .add_sized(
                                    [48., 22.],
                                    Button::selectable((step - n).abs() < 1e-6, n.to_string()),
                                )
                                .clicked()
                            {
                                self.grid_mm = n * unit;
                                on = true;
                            }
                        }
                    });
                }
                ui.weak("Fine dots hide as you zoom out.");
                self.display.grid = if on { self.grid_mm } else { 0. };
            });
    }

    fn filters(&mut self, ui: &mut Ui, width: f32) {
        let enabled = &mut self.display.kinds;
        let filtered = enabled.contains(&false);
        let title = if filtered && width >= 480. {
            format!(
                "Filters  {}/{}",
                enabled.iter().filter(|&&v| v).count(),
                enabled.len()
            )
        } else {
            "Filters".into()
        };
        let r = ui
            .selectable_label(filtered, title)
            .on_hover_text("Show or hide object types");
        Popup::from_toggle_button_response(&r)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                compact(ui);
                ui.horizontal(|ui| {
                    ui.strong("Objects");
                    if ui.button("All").clicked() {
                        enabled.fill(true);
                    }
                    if ui.button("None").clicked() {
                        enabled.fill(false);
                    }
                });
                ui.separator();
                for (kind, title) in [
                    (Kind::Track, "Tracks & arcs"),
                    (Kind::Via, "Vias"),
                    (Kind::Pad, "Pads"),
                    (Kind::Zone, "Zones"),
                    (Kind::Footprint, "Footprint graphics"),
                    (Kind::Text, "Text"),
                    (Kind::Graphic, "Board graphics"),
                ] {
                    ui.checkbox(&mut enabled[kind as usize], title);
                }
            });
    }

    // Reserve the full-width footer before the layer panel. Paint the live
    // coordinates later, after this frame's camera and pick are known.
    pub(super) fn footer(&mut self, ctx: &Context, scene: &Scene) -> Painter {
        let p = palette(ctx);
        TopBottomPanel::bottom("pcb.status")
            .exact_height(28.)
            .frame(
                Frame::new()
                    .fill(p.panel)
                    .inner_margin(Margin::symmetric(10, 3)),
            )
            .show(ctx, |ui| {
                compact(ui);
                ui.spacing_mut().button_padding = vec2(5., 1.);
                ui.horizontal_centered(|ui| {
                    if ui
                        .button(self.unit())
                        .on_hover_text("Switch between millimeters and mils")
                        .clicked()
                    {
                        self.mils = !self.mils;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        warnings(ui, scene);
                        if ui.available_width() > 430. {
                            if let Some(name) = scene.board.layers.get(self.display.active) {
                                let w = (name.chars().count() as f32 * 7.5).min(100.);
                                ui.add_sized(
                                    [w, 18.],
                                    egui::Label::new(RichText::new(name).size(12.)).truncate(),
                                )
                                .on_hover_text("Active layer · PgUp / PgDn");
                                swatch(ui, name);
                                ui.separator();
                            }
                        }
                        ui.painter_at(ui.available_rect_before_wrap())
                    })
                    .inner
                })
                .inner
            })
            .inner
    }

    pub(super) fn readout(
        &self,
        p: &Painter,
        scene: &Scene,
        cursor: Option<[f64; 2]>,
        hover: Option<&str>,
    ) {
        let colors = palette(p.ctx());
        let mut clip = p.clip_rect().shrink2(vec2(5., 0.));
        if !clip.is_positive() {
            return;
        }
        let precision = if self.mils { 2 } else { 4 };
        let coords = match cursor {
            Some(point) => {
                let [x, y] = point.map(|v| v / self.unit_mm());
                format!("X {x:.precision$}  Y {y:.precision$}")
            }
            None => "X —  Y —".to_owned(),
        };
        let bounds = p.text(
            clip.left_center(),
            Align2::LEFT_CENTER,
            coords,
            FontId::monospace(12.),
            colors.ink,
        );
        clip.min.x = bounds.right() + 14.;
        if clip.width() > 320. {
            let zoom = format!("{:.2} px/mm", self.display.scale);
            let bounds = p.text(
                clip.right_center(),
                Align2::RIGHT_CENTER,
                zoom,
                FontId::proportional(12.),
                colors.muted,
            );
            clip.max.x = bounds.left() - 12.;
        }
        if clip.width() > 60. {
            let (text, color) = if let Some(text) = hover {
                (text.to_owned(), colors.accent)
            } else if self.display.opacity == 0.
                || !self.display.visible.contains(&true)
                || !self.display.kinds.contains(&true)
            {
                (
                    "Board hidden · Check layers, opacity and filters".to_owned(),
                    colors.warning,
                )
            } else {
                let [l, t, r, b] = scene.index.bounds();
                let k = MM * self.unit_mm();
                let width = (r - l) as f64 / k;
                let height = (b - t) as f64 / k;
                let unit = self.unit();
                let hints = "Drag to pan   ·   Ctrl+click net   ·   Double-click part";
                (
                    format!("Bounds  {width:.2} × {height:.2} {unit}    ·    {hints}"),
                    colors.muted,
                )
            };
            let mut job =
                egui::text::LayoutJob::simple_singleline(text, FontId::proportional(12.), color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(clip.width());
            let galley = p.layout_job(job);
            let origin = clip.left_center() - vec2(0., galley.size().y * 0.5);
            p.galley(origin, galley, color);
        }
    }
}

fn number(value: f64) -> String {
    format!("{value:.4}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn warnings(ui: &mut Ui, scene: &Scene) {
    let import = &scene.board.warnings;
    let drawing = scene.geometry.warnings();
    let n = import.len() + drawing.len();
    if n == 0 {
        return;
    }
    let color = palette(ui.ctx()).warning;
    let text = if ui.available_width() < 460. {
        format!("⚠ {n}")
    } else {
        format!("⚠ {n} warning{}", if n == 1 { "" } else { "s" })
    };
    let r = ui
        .add(Button::new(RichText::new(text).color(color).size(12.)).frame(false))
        .on_hover_text("Some geometry may be missing. Click for details.");
    Popup::from_toggle_button_response(&r)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let screen = ui.ctx().screen_rect();
            ui.set_width((screen.width() - 36.).clamp(80., 360.));
            egui::ScrollArea::vertical()
                .max_height(screen.height() * 0.6)
                .show(ui, |ui| {
                    for (title, messages) in [("Rendering", drawing), ("Import", import.as_slice())]
                    {
                        if messages.is_empty() {
                            continue;
                        }
                        ui.colored_label(color, RichText::new(title).strong());
                        for message in messages {
                            ui.add(egui::Label::new(message).wrap());
                        }
                    }
                });
        });
}
