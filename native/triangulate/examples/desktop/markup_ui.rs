//! Review inspectors and screen-space callouts. Only the number badges own
//! pointer input; the rest of a callout never blocks navigation or picking.
use egui::{pos2, vec2, Color32, FontId, Painter, Pos2, Rect, RichText, Stroke, Ui, Vec2};

use super::super::theme::{palette, Palette};
use super::{
    Action, Callout, Camera, Ink, Markup, Note, SavedView, Scene, View, MAX_NAME, MAX_NOTES,
    MAX_TEXT, MAX_VIEWS,
};

impl Ink {
    // Dark enough to retain white numerals on either canvas theme.
    fn color(self) -> Color32 {
        match self {
            Self::Blue => Color32::from_rgb(0, 107, 164),
            Self::Red => Color32::from_rgb(188, 52, 61),
            Self::Amber => Color32::from_rgb(164, 87, 4),
            Self::Green => Color32::from_rgb(0, 119, 85),
            Self::Violet => Color32::from_rgb(111, 73, 172),
        }
    }
}

impl Markup {
    fn file_buttons(&mut self, ui: &mut Ui) {
        if ui
            .button("Open")
            .on_hover_text("Open a review for this model")
            .clicked()
        {
            self.action = Some(Action::Open);
        }
        if ui
            .add_enabled(
                self.model.is_some() && self.draft.is_none(),
                egui::Button::new("Save as"),
            )
            .on_hover_text("Save notes, saved views and the current review")
            .on_disabled_hover_text("Open a local model and finish any draft before saving")
            .clicked()
        {
            self.action = Some(Action::Save);
        }
    }

    fn feedback(&self, ui: &mut Ui) {
        if !self.message.is_empty() {
            ui.label(RichText::new(&self.message).size(12.));
        } else if self.unsaved() {
            ui.weak("Unsaved review changes");
        }
    }

    pub fn views(&mut self, ui: &mut Ui, scene: &Scene, camera: &Camera) -> Option<View> {
        ui.horizontal(|ui| self.file_buttons(ui));
        self.feedback(ui);
        ui.separator();
        let input = ui.add(
            egui::TextEdit::singleline(&mut self.view_name)
                .hint_text("View name")
                .char_limit(MAX_NAME)
                .desired_width(f32::INFINITY),
        );
        let name = self.view_name.trim();
        let duplicate = self
            .saved_views
            .iter()
            .any(|v| v.name.eq_ignore_ascii_case(name));
        let full = self.saved_views.len() >= MAX_VIEWS;
        let ready = !name.is_empty() && !duplicate && !full;
        let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui
            .add_enabled(ready, egui::Button::new("Capture view"))
            .on_hover_text("Save the camera, section, visible parts and exploded layout")
            .on_disabled_hover_text("Enter a unique view name first")
            .clicked()
            || (ready && enter)
        {
            self.saved_views
                .push(SavedView::capture(name, scene, camera));
            self.view_name.clear();
            self.changed();
        } else if full {
            ui.weak(format!("Limit of {MAX_VIEWS} saved views reached."));
        } else if duplicate {
            ui.weak("Choose another name for this view.");
        }
        let mut restore = None;
        let mut delete = None;
        for (i, saved) in self.saved_views.iter().enumerate() {
            ui.separator();
            ui.strong(&saved.name);
            let mut detail = if saved.view.orthographic {
                "Orthographic"
            } else {
                "Perspective"
            }
            .to_owned();
            if saved.view.section.is_some() {
                detail.push_str(" · Section");
            }
            if saved.view.explode > 0. {
                detail.push_str(&format!(" · {:.0}% exploded", saved.view.explode * 100.));
            }
            if !saved.hidden_parts.is_empty() {
                detail.push_str(&format!(" · {} hidden", saved.hidden_parts.len()));
            }
            ui.weak(detail);
            ui.horizontal(|ui| {
                if ui.button("Restore").clicked() {
                    restore = Some(saved.restore(scene));
                }
                if ui.button("Delete").clicked() {
                    delete = Some(i);
                }
            });
        }
        if let Some(i) = delete {
            self.saved_views.remove(i);
            self.changed();
        }
        restore
    }

    pub fn show(&mut self, ui: &mut Ui, scene: &Scene, camera: &Camera) -> Option<View> {
        if std::mem::take(&mut self.reveal_note) {
            ui.scroll_to_cursor(Some(egui::Align::Min));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.draft.is_none() && self.notes.len() < MAX_NOTES,
                    egui::Button::new(if self.placing { "Cancel" } else { "Add note" })
                        .selected(self.placing),
                )
                .clicked()
            {
                self.placing = !self.placing;
                self.message.clear();
            }
            self.file_buttons(ui);
        });
        self.feedback(ui);
        if self.placing {
            if self.message.is_empty() {
                ui.label("Click a visible surface to place the pin.");
            }
        } else if let Some(draft) = &mut self.draft {
            ui.separator();
            let editing = self.selected.is_some();
            let label = ui.strong(if editing { "Edit note" } else { "New note" });
            let entered = editor(ui, draft, label.id, std::mem::take(&mut self.focus_text));
            let mut cancel = false;
            let apply = ui
                .horizontal(|ui| {
                    let apply = ui
                        .add_enabled(
                            draft.valid_text(),
                            egui::Button::new(if editing { "Apply" } else { "Add" }),
                        )
                        .clicked();
                    cancel = ui.button("Cancel").clicked();
                    apply
                })
                .inner;
            if apply || entered {
                let _ = self.add_draft();
            } else if cancel {
                self.draft = None;
            }
        } else if self.notes.is_empty() {
            ui.weak("Add a note to mark a surface with a numbered pin.");
        } else if self.notes.len() >= MAX_NOTES {
            ui.weak(format!("Limit of {MAX_NOTES} notes reached."));
        }

        let mut restore = None;
        if self.draft.is_none() && !self.placing {
            if let Some(index) = self.selected {
                ui.separator();
                let note = &mut self.notes[index];
                ui.strong(format!("#{}  ·  {}", index + 1, note.status()));
                ui.label(&note.text);
                let mut change = false;
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Restore view").clicked() {
                        restore = Some(note.view);
                    }
                    if ui
                        .add_enabled(note.active(camera), egui::Button::new("Update view"))
                        .on_hover_text("Use the current camera and section for this note")
                        .on_disabled_hover_text(
                            "Restore the pin's layout and keep its anchor visible first",
                        )
                        .clicked()
                    {
                        let view = View::capture(camera, scene);
                        if note.view != view {
                            note.view = view;
                            change = true;
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Edit").clicked() {
                        self.draft = Some(self.notes[index].clone());
                    }
                    let resolved = &mut self.notes[index].resolved;
                    if ui
                        .button(if *resolved { "Reopen" } else { "Resolve" })
                        .clicked()
                    {
                        *resolved = !*resolved;
                        change = true;
                    }
                    if ui.button("Delete").clicked() {
                        self.notes.remove(index);
                        self.selected = None;
                        change = true;
                    }
                });
                if change {
                    self.changed();
                }
            }
        }
        if !self.notes.is_empty() {
            ui.separator();
            let resolved = self.notes.iter().filter(|n| n.resolved).count();
            ui.weak(format!(
                "{} open  ·  {resolved} resolved",
                self.notes.len() - resolved
            ));
            let selected = self.selected;
            let mut clicked = None;
            ui.add_enabled_ui(self.draft.is_none(), |ui| {
                for (i, note) in self.notes.iter().enumerate() {
                    let line = note.text.trim().lines().next().unwrap_or_default();
                    let label = format!("#{}  {}  ·  {line}", i + 1, note.status());
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::splat(10.), egui::Sense::hover());
                        ui.painter()
                            .circle_filled(rect.center(), 4.5, note.ink.color());
                        if ui
                            .add(egui::Button::selectable(selected == Some(i), label).truncate())
                            .on_hover_text(&note.text)
                            .clicked()
                        {
                            clicked = Some(i);
                        }
                    });
                }
            });
            if let Some(i) = clicked {
                self.selected = Some(i);
                self.placing = false;
                self.reveal_note = true;
                ui.ctx().request_repaint();
            }
        }
        restore
    }
}

/// Returns whether Enter finished the note; Shift+Enter starts a new line.
fn editor(ui: &mut Ui, draft: &mut Note, label: egui::Id, focus: bool) -> bool {
    let text = ui.add(
        egui::TextEdit::multiline(&mut draft.text)
            // Lines appear above while typing; a position-based identity would drop focus.
            .id(egui::Id::new("note-text"))
            .hint_text("Write a note, then press Enter")
            .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter))
            .desired_rows(3)
            .desired_width(f32::INFINITY)
            .char_limit(MAX_TEXT),
    )
    .labelled_by(label);
    if focus {
        text.request_focus();
    }
    let entered = text.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift) && draft.valid_text();
    if draft.text.trim().len() > MAX_TEXT {
        ui.colored_label(
            palette(ui.ctx()).warning,
            "Shorten the note to 2,048 bytes.",
        );
    }
    ui.horizontal(|ui| {
        ui.label("Color");
        for (ink, name) in [
            (Ink::Blue, "Blue"),
            (Ink::Red, "Red"),
            (Ink::Amber, "Amber"),
            (Ink::Green, "Green"),
            (Ink::Violet, "Violet"),
        ] {
            let (rect, response) = ui.allocate_exact_size(Vec2::splat(24.), egui::Sense::click());
            let response = response
                .on_hover_text(name)
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.clicked() {
                draft.ink = ink;
            }
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::Button,
                    ui.is_enabled(),
                    draft.ink == ink,
                    name,
                )
            });
            ui.painter().circle_filled(rect.center(), 8., ink.color());
            if draft.ink == ink || response.hovered() || response.has_focus() {
                ui.painter().circle_stroke(
                    rect.center(),
                    11.,
                    Stroke::new(
                        if draft.ink == ink { 2. } else { 1. },
                        palette(ui.ctx()).ink,
                    ),
                );
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut draft.callout, Callout::Pin, "Pin");
        ui.selectable_value(&mut draft.callout, Callout::Circle, "Circle");
        ui.selectable_value(&mut draft.callout, Callout::Arrow, "Arrow");
    });
    entered
}

const RADIUS: f32 = 12.;
struct Badge<'a> {
    index: usize,
    note: &'a Note,
    anchor: Pos2,
    center: Pos2,
}

// Keep coincident picks selectable. Move only the badge, never the anchor.
fn badge_center(anchor: Pos2, callout: Callout, bounds: Rect, placed: &[Badge<'_>]) -> Pos2 {
    let clear = |p: Pos2| placed.iter().all(|b| b.center.distance_sq(p) >= 28. * 28.);
    let start = bounds.clamp(anchor);
    if callout == Callout::Pin && clear(start) {
        return start;
    }
    for ring in 1..=13 {
        let radius = if callout == Callout::Pin { 30. } else { 44. } + (ring - 1) as f32 * 30.;
        for step in 0..(6 * ring) {
            let angle = step as f32 / ring as f32 * std::f32::consts::FRAC_PI_3;
            let offset = Vec2::angled(angle - std::f32::consts::FRAC_PI_4);
            let p = anchor + offset * radius;
            if bounds.contains(p) && clear(p) {
                return p;
            }
        }
    }
    start
}

impl Markup {
    pub fn overlay(&mut self, ctx: &egui::Context, scene: &Scene, camera: &Camera, size: [u32; 2]) {
        if !self.open || size.contains(&0) {
            return;
        }
        let mut viewport = ctx.available_rect().shrink(4.);
        viewport.max.y -= 26.; // bottom status bar is laid out after the overlay
        let bounds = viewport.shrink(RADIUS + 3.);
        if !bounds.is_positive() {
            return;
        }
        let scale = ctx.pixels_per_point();
        let mut badges = Vec::new();
        let editing = self.selected.unwrap_or(self.notes.len());
        let new_note = self.draft.as_ref().filter(|_| self.selected.is_none());
        for (index, note) in self.notes.iter().chain(new_note).enumerate() {
            let note = if index == editing {
                self.draft.as_ref().unwrap_or(note)
            } else {
                note
            };
            if !note.active(camera) {
                continue;
            }
            let Some([x, y]) = camera.project(note.anchor, scene, size) else {
                continue;
            };
            let anchor = pos2(x / scale, y / scale);
            if !viewport.contains(anchor) {
                continue;
            }
            let center = badge_center(anchor, note.callout, bounds, &badges);
            badges.push(Badge {
                index,
                note,
                anchor,
                center,
            });
        }
        let colors = palette(ctx);
        let painter = ctx
            .layer_painter(egui::LayerId::background())
            .with_clip_rect(viewport);
        for b in &badges {
            let stroke = Stroke::new(2., b.note.ink.color());
            match b.note.callout {
                Callout::Arrow => painter.arrow(b.center, b.anchor - b.center, stroke),
                Callout::Circle => {
                    painter.circle_stroke(b.anchor, 26., stroke);
                    let delta = b.center - b.anchor;
                    if delta.length() > 26. {
                        painter
                            .line_segment([b.anchor + delta.normalized() * 26., b.center], stroke);
                    }
                }
                Callout::Pin if b.center.distance(b.anchor) > RADIUS => {
                    painter.line_segment([b.center, b.anchor], stroke);
                }
                Callout::Pin => (),
            }
        }
        for b in &badges {
            let mut hovered = false;
            if !self.placing && self.draft.is_none() {
                // A small egui area keeps clicks from also selecting the part underneath.
                let hit = Vec2::splat(2. * RADIUS + 2.);
                let response = egui::Area::new(egui::Id::new(("review_pin", b.index)))
                    .fixed_pos(b.center - hit * 0.5)
                    .default_size(hit)
                    .movable(false)
                    .fade_in(false)
                    .show(ctx, |ui| ui.set_min_size(hit))
                    .response
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                hovered = response.hovered() || response.has_focus();
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Button,
                        true,
                        self.selected == Some(b.index),
                        format!("Note {}: {}", b.index + 1, b.note.text),
                    )
                });
                if response.clicked() {
                    self.selected = Some(b.index);
                    self.reveal_note = true;
                    ctx.request_repaint();
                }
            }
            let selected =
                self.selected == Some(b.index) || (self.draft.is_some() && b.index == editing);
            if selected || hovered {
                painter.circle_stroke(b.center, RADIUS + 2., Stroke::new(2., colors.ink));
            }
            painter.circle(
                b.center,
                RADIUS,
                b.note.ink.color(),
                Stroke::new(1.5, Color32::WHITE),
            );
            let font = FontId::proportional(if b.index < 99 { 12. } else { 10. });
            painter.text(
                b.center,
                egui::Align2::CENTER_CENTER,
                b.index + 1,
                font,
                Color32::WHITE,
            );
            if b.note.resolved {
                let chip = b.center + vec2(9., 8.);
                painter.circle_filled(chip, 5., Color32::WHITE);
                let stroke = Stroke::new(1.7, Ink::Green.color());
                painter.line_segment([chip - vec2(2.8, 0.), chip + vec2(-0.8, 2.)], stroke);
                painter.line_segment([chip + vec2(-0.8, 2.), chip + vec2(2.8, -2.)], stroke);
            }
        }
        let active = if self.draft.is_some() {
            Some(editing)
        } else {
            self.selected
        };
        if let Some(b) = badges.iter().find(|b| Some(b.index) == active) {
            caption(&painter, viewport, colors, b, &badges);
        }
    }
}

fn caption(
    painter: &Painter,
    viewport: Rect,
    colors: Palette,
    b: &Badge<'_>,
    badges: &[Badge<'_>],
) {
    let mut label: String = b
        .note
        .text
        .trim()
        .chars()
        .take(160)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    if label.is_empty() {
        label.push_str("New note");
    }
    if b.note.text.trim().chars().count() > 160 {
        label.push('…');
    }
    let text = painter.layout(label, FontId::proportional(13.), colors.ink, 210.);
    let size = text.size() + vec2(16., 10.);
    let area = viewport.shrink2(size * 0.5);
    if !area.is_positive() {
        return;
    }
    for direction in [Vec2::RIGHT, Vec2::LEFT, Vec2::UP, Vec2::DOWN] {
        let center = area.clamp(b.center + direction * (size * 0.5 + Vec2::splat(22.)));
        let rect = Rect::from_center_size(center, size);
        if rect
            .expand(if b.note.callout == Callout::Circle {
                26.
            } else {
                8.
            })
            .contains(b.anchor)
            || badges
                .iter()
                .any(|other| rect.expand(RADIUS + 3.).contains(other.center))
        {
            continue;
        }
        painter.rect_filled(rect, 3., colors.panel);
        painter.rect_stroke(
            rect,
            3.,
            Stroke::new(1., b.note.ink.color()),
            egui::StrokeKind::Inside,
        );
        painter.galley(rect.min + vec2(8., 5.), text, colors.ink);
        break;
    }
}
