//! The bar along the top, and the small strips that Measure, Section and
//! Explode open over the canvas. Strips leave the side panel to the parts list.
use super::super::{
    camera::Camera,
    capture::Request,
    file_review::Action as FileAction,
    inspect::Probe,
    model::Scene,
    parts::leaf,
    symbols::Icon,
    tabs,
    theme::{palette, Palette},
};
use super::{section_nudge, section_offset, section_slider, Activity, Page, QuadAction, Tools};
use egui::{pos2, vec2, Align, Align2, Button, Color32, Key, Layout, Rect, RichText, Stroke, Ui};

/// Parts found by name, highlighted together in the model.
#[derive(Default)]
pub struct Find {
    pub text: String,
    /// Component, assembled center and size.
    matches: Vec<(usize, [f32; 3], f32)>,
    at: Option<usize>,
    pub focus: bool,
}

/// `m5×10` finds `M5x10`: every word must appear, in any order.
pub fn found(path: &str, words: &[String]) -> bool {
    let path = plain(path);
    words.iter().all(|word| path.contains(word.as_str()))
}

pub fn words(text: &str) -> Vec<String> {
    plain(text).split_whitespace().map(str::to_owned).collect()
}

fn plain(text: &str) -> String {
    text.to_lowercase().replace('×', "x")
}

impl Find {
    fn search(&mut self, scene: &Scene) {
        self.at = None;
        self.matches.clear();
        let words = words(&self.text);
        if let Some(assembly) = scene.explosion.as_ref().filter(|_| !words.is_empty()) {
            let labels = &scene.parts_review.labels;
            let named = |whole: bool| -> Vec<usize> {
                assembly.component_ids().filter(|id| labels.get(id).is_some_and(|path| {
                    found(if whole { path } else { leaf(path) }, &words)
                })).collect()
            };
            // Prefer the part's own name; an assembly name finds its contents.
            let mut ids = named(false);
            if ids.is_empty() {
                ids = named(true);
            }
            self.matches = ids.into_iter().filter_map(|id| {
                let [lo, hi] = assembly.part_bounds(id)?;
                let size = (0..3).map(|i| (hi[i] - lo[i]).powi(2)).sum::<f32>().sqrt();
                Some((id, [0, 1, 2].map(|i| lo[i] * 0.5 + hi[i] * 0.5), size))
            }).collect();
        }
        let ids: Vec<_> = self.matches.iter().map(|m| m.0).collect();
        scene.parts_review.mark(scene, &ids);
    }

    pub fn clear(&mut self, scene: Option<&Scene>) -> bool {
        let had = !self.text.is_empty();
        self.text.clear();
        self.at = None;
        self.matches.clear();
        if let Some(scene) = scene.filter(|_| had) {
            scene.parts_review.mark(scene, &[]);
        }
        had
    }

    fn step(&mut self, back: bool) -> Option<usize> {
        let count = self.matches.len();
        if count == 0 {
            return None;
        }
        self.at = Some(match self.at {
            None => 0,
            Some(at) if back => (at + count - 1) % count,
            Some(at) => (at + 1) % count,
        });
        Some(self.matches[self.at.unwrap()].0)
    }

    fn count(&self) -> String {
        match (self.at, self.matches.len()) {
            (_, 0) => "None".into(),
            (Some(at), count) => format!("{} of {count}", at + 1),
            (None, count) => count.to_string(),
        }
    }

    /// Dots for matches too small on screen to notice by their tint.
    pub fn paint(&self, painter: &egui::Painter, scene: &Scene, camera: &Camera, size: [u32; 2], ppp: f32, colors: &Palette) {
        const MOST: usize = 600;
        let pixel = camera.per_pixel(scene.diameter, size);
        let Some(assembly) = &scene.explosion else { return };
        let state = scene.parts_review.state();
        let current = self.at.map(|at| self.matches[at].0);
        for &(id, center, extent) in self.matches.iter().take(MOST) {
            let small = extent / pixel <= 26. * ppp;
            if !state.visible(id) || !small && current != Some(id) {
                continue;
            }
            let offset = assembly.offset(id, camera.explode, camera.legacy_explode);
            let Some([x, y]) = camera.project([0, 1, 2].map(|i| center[i] + offset[i]), scene, size) else { continue };
            let at = pos2(x / ppp, y / ppp);
            if small {
                painter.circle(at, 5., colors.accent, Stroke::new(1.5, colors.panel));
            }
            if current == Some(id) {
                // Ring the match that Enter stepped to.
                let radius = (extent / pixel / ppp * 0.5 + 8.).clamp(12., 120.);
                painter.circle_stroke(at, radius, Stroke::new(5., colors.panel));
                painter.circle_stroke(at, radius, Stroke::new(2.5, colors.accent));
            }
        }
    }
}

pub fn floating(colors: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(colors.panel)
        .stroke(Stroke::new(1., colors.border))
        .corner_radius(10)
        .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 18, spread: 0, color: Color32::from_black_alpha(28) })
}

impl Tools {
    pub(super) fn toolbar(
        &mut self,
        ui: &mut Ui,
        scene: Option<&Scene>,
        camera: &mut Camera,
        size: [u32; 2],
        name: &str,
        activity: &Activity,
    ) -> bool {
        let mut changed = false;
        let colors = palette(ui.ctx());
        // One visual language: quiet text at rest, a tint on hover, accent when on.
        let widgets = &mut ui.style_mut().visuals.widgets;
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        widgets.inactive.bg_fill = Color32::TRANSPARENT;
        let full = ui.max_rect();
        let width = full.width();
        if width < 560. {
            ui.spacing_mut().button_padding.x = 6.;
            ui.spacing_mut().item_spacing.x = 2.;
        } else {
            ui.spacing_mut().item_spacing.x = 4.;
        }
        let model = scene.filter(|s| s.raster_size.is_none());
        let mut left = full.left();
        ui.scope_builder(egui::UiBuilder::new().max_rect(full).layout(Layout::left_to_right(Align::Center)), |ui| {
            if self.assembly && Icon::Sidebar.control(ui, "Parts", self.page == Some(Page::Parts), 30.) {
                self.toggle_page(Page::Parts);
            }
            if scene.is_none() {
                if ui.button("Open").on_hover_text("Open model · Ctrl+O").clicked() {
                    self.open = true;
                }
                if let Some(path) = self.recent.menu(ui) {
                    self.recent_open = Some(path);
                }
            } else {
                // Tabs already name the files when several are open.
                let title = if self.bar.names.len() > 1 { "File" } else { name };
                let short = if width < 700. { 14 } else { 30 };
                let title = if title.chars().count() > short {
                    title.chars().take(short - 1).chain("…".chars()).collect()
                } else {
                    title.to_owned()
                };
                // Trailing space leaves room for the arrow that marks a menu.
                let menu = ui.menu_button(RichText::new(format!("{title}     ")).strong(), |ui| self.file_menu(ui)).response;
                Icon::Options.mark(ui.painter(), pos2(menu.rect.right() - 13., menu.rect.center().y), colors.muted);
                menu.on_hover_text(name);
            }
            left = ui.min_rect().right();
        });
        let mut right = full.right();
        ui.scope_builder(egui::UiBuilder::new().max_rect(full).layout(Layout::right_to_left(Align::Center)), |ui| {
            let more = Icon::More.response(ui, "More", false, 30.).on_hover_text("More");
            egui::Popup::menu(&more).show(|ui| changed |= self.more_menu(ui, scene, camera, size));
            if let Some(scene) = scene {
                if width < 520. {
                    ui.menu_button("Tools", |ui| {
                        if let Some(model) = model {
                            changed |= self.tool_buttons(ui, model, camera, size, false);
                        }
                        ui.separator();
                        self.share_items(ui, scene);
                    });
                } else {
                    ui.menu_button("Share", |ui| self.share_items(ui, scene));
                    if let Some(model) = model {
                        changed |= self.tool_buttons(ui, model, camera, size, true);
                    }
                }
            }
            right = ui.min_rect().left();
        });
        // File problems and progress replace the search field while they last.
        let opening = activity.opening_shown(ui.ctx());
        let status = match activity {
            Activity::Opening { .. } if scene.is_some() => opening.map(|file| (format!("Opening {file}…"), colors.muted, None)),
            Activity::Failed { name, message } if scene.is_some() => {
                Some((format!("Couldn’t open {name}"), colors.warning, Some(message.clone())))
            }
            _ => None,
        };
        let gap = Rect::from_x_y_ranges(left + 12.0..=right - 12., full.y_range());
        if let Some((text, color, detail)) = status {
            if gap.width() > 60. {
                let label = egui::Label::new(RichText::new(text).color(color)).truncate();
                let response = ui.put(gap, label);
                if let Some(detail) = detail {
                    response.on_hover_text(detail);
                }
            }
        } else if let Some(model) = model.filter(|_| self.assembly) {
            let wide = gap.width().min(300.);
            if wide >= 110. {
                // Center on the window when there is room, else between the groups.
                let x = full.center().x.clamp(gap.left() + wide * 0.5, gap.right() - wide * 0.5);
                changed |= self.find_field(ui, Rect::from_center_size(pos2(x, full.center().y), vec2(wide, 30.)), model, camera, size);
            }
        }
        changed
    }

    fn tool_buttons(&mut self, ui: &mut Ui, scene: &Scene, camera: &mut Camera, size: [u32; 2], reversed: bool) -> bool {
        let mut changed = false;
        let solid = !scene.plan_view && scene.triangles > 0;
        let mut items = vec![(Page::Measure, "Measure · M", self.measure)];
        if solid {
            // Lit while the model is cut or apart, even with another tool open.
            items.push((Page::Section, "Cut through the model · S", self.section));
        }
        if self.assembly {
            items.push((Page::Explode, "Take the assembly apart", camera.explode > 0. || self.strip == Some(Page::Explode)));
        }
        if reversed {
            items.reverse();
        }
        for (page, hint, on) in items {
            if ui.selectable_label(on, page.title()).on_hover_text(hint).clicked() {
                changed = true;
                self.press(page, scene, camera, size);
                ui.close();
            }
        }
        changed
    }

    /// A toolbar button: open the tool in a useful state, or put it away.
    pub fn press(&mut self, page: Page, scene: &Scene, camera: &mut Camera, size: [u32; 2]) {
        let open = self.strip != Some(page);
        self.toggle_page(page);
        match page {
            Page::Section if open => self.aim_section(scene, camera),
            Page::Explode => {
                let steps = scene.explosion.as_ref().map_or(1, |e| e.steps().len());
                let amount = if !open { 0. } else if camera.explode > 0. { camera.explode } else { 1. / steps as f32 };
                if camera.explode != amount {
                    camera.explode = amount;
                    camera.legacy_explode = false;
                    self.frame(scene, camera, size);
                }
            }
            _ => (),
        }
    }

    /// Start the cut at what was clicked: through a hole's axis, or across a face.
    fn aim_section(&mut self, scene: &Scene, camera: &Camera) {
        let toward = camera.to_world(nalgebra_glm::vec3(0., 0., 1.));
        let Some((axis, point)) = self.inspect.cut_through(toward.into()) else { return };
        self.axis = axis;
        self.section_normal = None;
        let [min, max] = super::super::section::projection_bounds(scene, camera, self.section_direction());
        if max > min {
            self.position = ((point[axis] as f32 - min) / (max - min)).clamp(0., 1.);
            self.flip = toward[axis] < 0.;
        }
    }

    fn find_field(&mut self, ui: &mut Ui, rect: Rect, scene: &Scene, camera: &mut Camera, size: [u32; 2]) -> bool {
        let colors = palette(ui.ctx());
        let id = ui.id().with("find-part");
        if std::mem::take(&mut self.find.focus) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let focused = ui.memory(|m| m.has_focus(id));
        let active = focused || !self.find.text.is_empty();
        ui.painter().rect(rect, 7., if active { colors.panel } else { ui.visuals().widgets.inactive.bg_fill.gamma_multiply(0.) },
            Stroke::new(if focused { 1.5 } else { 1. }, if focused { colors.accent } else { colors.border }), egui::StrokeKind::Inside);
        let mut changed = false;
        let mut clear = focused && ui.input(|i| i.key_pressed(Key::Escape));
        let mut step = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(8., 0.))).layout(Layout::left_to_right(Align::Center)), |ui| {
            Icon::Search.badge(ui, "Find a part", colors.muted);
            let room = if self.find.text.is_empty() { 48. } else { 88. };
            let hint = if ui.available_width() > 190. { "Find a part" } else { "Find" };
            let field = ui.add_sized([(ui.available_width() - room).max(20.), 24.], egui::TextEdit::singleline(&mut self.find.text)
                .id(id).frame(false).hint_text(hint).vertical_align(Align::Center));
            if field.changed() {
                self.find.search(scene);
                changed = true;
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                step = Some(ui.input(|i| i.modifiers.shift));
                field.request_focus();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.find.text.is_empty() {
                    ui.label(RichText::new("Ctrl F").size(12.).color(colors.muted));
                } else {
                    clear |= Icon::Remove.control(ui, "Clear · Esc", false, 22.);
                    ui.label(RichText::new(self.find.count()).size(12.).color(colors.muted));
                }
            });
        });
        if clear {
            changed |= self.find.clear(Some(scene));
            ui.memory_mut(|m| m.surrender_focus(id));
        } else if let Some(part) = step.and_then(|back| self.find.step(back)) {
            self.selection.pick_part(scene, part);
            if let Some([lo, hi]) = super::super::parts::component_bounds(scene, part, camera) {
                // Leave enough around a small part to see where it sits.
                let around = scene.diameter * 0.06;
                camera.fit_bounds(scene, [lo.map(|v| v - around), hi.map(|v| v + around)], super::super::camera::aspect(size));
            }
            changed = true;
        }
        changed
    }

    fn file_menu(&mut self, ui: &mut Ui) {
        let item = |ui: &mut Ui, label: &str, key: &str| ui.add(Button::new(label).shortcut_text(key)).clicked();
        if item(ui, "Open…", "Ctrl+O") {
            self.open = true;
            ui.close();
        }
        if let Some(path) = self.recent.menu(ui) {
            self.recent_open = Some(path);
            ui.close();
        }
        ui.separator();
        for (label, key, action) in [
            ("Reload", "Ctrl+R", FileAction::Reload),
            ("Previous in folder", "Alt+Left", FileAction::Previous),
            ("Next in folder", "Alt+Right", FileAction::Next),
        ] {
            if item(ui, label, key) {
                self.file_action = Some(action);
                ui.close();
            }
        }
        ui.separator();
        if item(ui, "File details", "") {
            self.show_page(Page::Info);
            ui.close();
        }
    }

    fn share_items(&mut self, ui: &mut Ui, scene: &Scene) {
        let item = |ui: &mut Ui, label: &str, key: &str| ui.add(Button::new(label).shortcut_text(key)).clicked();
        if item(ui, "Copy image", "Ctrl+Shift+C") {
            self.capture = Some(Request::Copy);
            ui.close();
        }
        if item(ui, "Save image…", "Ctrl+Shift+S") {
            self.capture = Some(Request::Save);
            ui.close();
        }
        ui.separator();
        if item(ui, "Notes", "") {
            self.show_page(Page::Notes);
            ui.close();
        }
        if item(ui, "Report with notes, PDF…", "") {
            self.report = Some(true);
            ui.close();
        }
        if item(ui, "Report with notes, image…", "") {
            self.report = Some(false);
            ui.close();
        }
        if self.assembly {
            ui.separator();
            super::super::bom::show(ui, scene);
        }
    }

    fn more_menu(&mut self, ui: &mut Ui, scene: Option<&Scene>, camera: &mut Camera, size: [u32; 2]) -> bool {
        let mut changed = false;
        if let Some(scene) = scene.filter(|s| s.raster_size.is_none()) {
            for (label, key, redo, enabled) in [
                ("Undo", "Ctrl+Z", false, self.bar.undo),
                ("Redo", "Ctrl+Y", true, self.bar.redo),
            ] {
                if ui.add_enabled(enabled, Button::new(label).shortcut_text(key)).clicked() {
                    self.bar.action = Some(tabs::Action::Undo(redo));
                    ui.close();
                }
            }
            ui.separator();
            let mut reframe = false;
            ui.menu_button("Look from", |ui| {
                for (label, _, _) in super::super::camera::VIEWS {
                    if ui.button(label).clicked() {
                        camera.rotation = camera.view(label).unwrap();
                        reframe = true;
                        ui.close();
                    }
                }
            });
            if !scene.plan_view {
                ui.menu_button("Orientation", |ui| {
                    if let Some(change) = super::super::orientation::menu(ui, camera) {
                        self.selection.orient = Some(change);
                    }
                });
                if ui.add(Button::new("Four views").shortcut_text("4").selected(self.quad)).clicked() {
                    self.quad_action = Some(QuadAction::Toggle);
                    ui.close();
                }
            }
            if ui.add(Button::new("Fit").shortcut_text("F")).clicked() {
                reframe = true;
                ui.close();
            }
            if ui.button("Saved views").clicked() {
                self.show_page(Page::Views);
                ui.close();
            }
            ui.menu_button("Display", |ui| {
                reframe |= ui.checkbox(&mut camera.orthographic, "No perspective").changed();
                changed |= ui.checkbox(&mut camera.edges, "Edges").changed();
                changed |= camera.style_controls(ui);
            });
            if reframe {
                self.frame(scene, camera, size);
                changed = true;
            }
            self.focus_button(ui);
            ui.separator();
            if scene.triangles > 0 && ui.button("Check the model").on_hover_text("Mesh health, wall thickness, clearance and changes").clicked() {
                self.show_page(Page::Analyze);
                ui.close();
            }
            if ui.button("Properties").clicked() {
                self.show_page(Page::Properties);
                ui.close();
            }
            ui.separator();
        }
        for (label, page) in [("Settings", Page::Settings), ("Controls", Page::Controls)] {
            if ui.button(label).clicked() {
                self.show_page(page);
                ui.close();
            }
        }
        changed
    }

    /// The open tool's controls, centered at the bottom of the canvas.
    pub(super) fn strip(&mut self, ctx: &egui::Context, scene: &Scene, camera: &mut Camera, size: [u32; 2]) -> bool {
        let Some(page) = self.strip else { return false };
        let colors = palette(ctx);
        let mut changed = false;
        // Sit beside the card while there is room for both.
        let card = if self.inspect.items().is_empty() && self.inspect.relation().is_none() { 0. } else { 292. };
        let free = self.canvas.width() - card - 32.;
        let beside = free > 430.;
        let middle = if beside { self.canvas.left() + card + (self.canvas.width() - card) * 0.5 } else { self.canvas.center().x };
        let middle = if beside && self.canvas.center().x - 260. > self.canvas.left() + card { self.canvas.center().x } else { middle };
        let lift = if beside || card == 0. { 16. } else { self.card_height + 28. };
        egui::Area::new(egui::Id::new("tool-strip"))
            .fixed_pos(pos2(middle, self.canvas.bottom() - lift))
            .pivot(Align2::CENTER_BOTTOM)
            .movable(false)
            .fade_in(false)
            .show(ctx, |ui| {
                floating(&colors).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.;
                    let widgets = &mut ui.style_mut().visuals.widgets;
                    widgets.inactive.bg_stroke = Stroke::NONE;
                    widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                    ui.horizontal(|ui| match page {
                        Page::Measure => self.measure_strip(ui, scene),
                        Page::Section => changed |= self.section_strip(ui, scene, camera),
                        _ => changed |= self.explode_strip(ui, scene, camera, size),
                    });
                });
            });
        changed
    }

    fn close_strip(&mut self, ui: &mut Ui, page: Page, hint: &str) {
        if Icon::Remove.control(ui, hint, false, 24.) {
            self.toggle_page(page);
        }
    }

    fn measure_strip(&mut self, ui: &mut Ui, scene: &Scene) {
        let muted = palette(ui.ctx()).muted;
        for (probe, label, hint) in [
            (Probe::Auto, "Auto", "Holes, edges and faces"),
            (Probe::Points, "Points", "Distance between two points, snapping to corners and centers"),
            (Probe::Angle, "Angle", "Angle between three points; the second is the corner"),
        ] {
            if ui.selectable_label(self.inspect.probe == probe, label).on_hover_text(hint).clicked() && self.inspect.probe != probe {
                self.inspect.start(probe);
            }
        }
        ui.separator();
        ui.label(RichText::new(self.inspect.prompt()).color(muted));
        ui.separator();
        if scene.meters_per_unit.or(self.source_units).is_some() {
            ui.selectable_value(&mut self.inches, false, "mm");
            ui.selectable_value(&mut self.inches, true, "in");
        }
        if !self.history.is_empty() {
            let (scale, suffix) = self.scale(scene);
            let saved = Icon::Pin.response(ui, "Saved measurements", false, 24.).on_hover_text("Saved measurements");
            let mut edited = false;
            egui::Popup::menu(&saved).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_width(250.);
                edited = self.history.show(ui, scale, suffix);
            });
            if edited {
                self.save_pins();
            }
        }
        self.close_strip(ui, Page::Measure, "Done · Esc");
    }

    fn section_strip(&mut self, ui: &mut Ui, scene: &Scene, camera: &mut Camera) -> bool {
        let mut changed = false;
        for (i, label) in ["X", "Y", "Z"].iter().enumerate() {
            let active = self.section_normal.is_none() && self.axis == i;
            if ui.selectable_label(active, *label).clicked() {
                self.axis = i;
                self.section_normal = None;
                self.section_pick = false;
                self.cancel_pending();
                changed = true;
            }
        }
        let face = self.section_pick || self.section_normal.is_some();
        if ui.selectable_label(face, "Face").on_hover_text("Cut in line with a face you click").clicked() {
            self.cancel_pending();
            self.section_pick = !self.section_pick;
            self.message.clear();
            self.edge_discovery = false;
            self.hovered = None;
            self.markup.placing = false;
            changed = true;
        }
        ui.separator();
        if self.section_pick {
            let muted = palette(ui.ctx()).muted;
            ui.label(RichText::new(if self.message.is_empty() { "Click a face" } else { &self.message }).color(muted));
        } else {
            ui.spacing_mut().slider_width = (self.canvas.width() - 480.).clamp(70., 190.);
            changed |= section_slider(ui, &mut self.position).changed();
            let [min, max] = super::super::section::projection_bounds(scene, camera, self.section_direction());
            let span = max - min;
            let (unit, suffix) = self.scale(scene);
            let mut offset = f64::from(min + self.position * span) * unit;
            if section_offset(ui, &mut offset, suffix).on_hover_text("Drag, or click to type").changed() && span > 0. {
                self.position = ((offset / unit - f64::from(min)) / f64::from(span)).clamp(0., 1.) as f32;
                changed = true;
            }
            changed |= ui.toggle_value(&mut self.flip, "Flip").on_hover_text("Keep the other side").changed();
            let more = Icon::Options.response(ui, "More", false, 24.).on_hover_text("More");
            egui::Popup::menu(&more).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_width(270.);
                if ui.button("Look straight at the cut").clicked() {
                    camera.look_at_plane(self.section_direction(), self.flip);
                    changed = true;
                    ui.close();
                }
                ui.horizontal(|ui| {
                    ui.label("Nudge");
                    // Always lay out both buttons, including the frame in which minus clicks.
                    let (_, back) = section_nudge(ui, "−");
                    let (_, forward) = section_nudge(ui, "+");
                    let delta = forward - back;
                    if delta != 0. && span > 0. {
                        self.position = (self.position + (delta / unit) as f32 / span).clamp(0., 1.);
                        changed = true;
                    }
                });
                changed |= camera.section_controls(ui, scene);
            });
        }
        self.close_strip(ui, Page::Section, "Remove the cut · Esc");
        changed
    }

    fn explode_strip(&mut self, ui: &mut Ui, scene: &Scene, camera: &mut Camera, size: [u32; 2]) -> bool {
        let Some(explosion) = &scene.explosion else { return false };
        let mut changed = false;
        let mut percent = camera.explode * 100.;
        ui.spacing_mut().slider_width = (self.canvas.width() - 460.).clamp(70., 190.);
        let slider = ui.add(egui::Slider::new(&mut percent, 0.0..=100.).show_value(false))
            .on_hover_text("Drag to take it apart. F fits the view.");
        self.dragging_explode = slider.dragged();
        // A passive percent round-trip must not refit or clear a selection.
        if slider.changed() {
            camera.explode = percent / 100.;
            camera.legacy_explode = false;
        }
        let steps = explosion.steps();
        if steps.len() > 1 {
            for (i, name) in steps.iter().enumerate() {
                let step = (i + 1) as f32 / steps.len() as f32;
                if ui.selectable_label((camera.explode - step).abs() < 1e-4, *name).clicked() {
                    camera.explode = step;
                    camera.legacy_explode = false;
                    self.frame(scene, camera, size);
                    changed = true;
                }
            }
        }
        if Icon::Remove.control(ui, "Put it back together", false, 24.) {
            self.press(Page::Explode, scene, camera, size);
            changed = true;
        }
        changed
    }

    /// Size, warnings and messages sit in the corners instead of on a bar.
    pub(super) fn corners(&mut self, ctx: &egui::Context, scene: &Scene) {
        let colors = palette(ctx);
        let (scale, suffix) = self.scale(scene);
        self.notice = self.notice.take().filter(|(_, until)| *until > std::time::Instant::now());
        if let Some((notice, until)) = &self.notice {
            ctx.request_repaint_after((*until - std::time::Instant::now()).min(std::time::Duration::from_secs(1)));
            egui::Area::new(egui::Id::new("notice"))
                .fixed_pos(pos2(self.canvas.center().x, self.canvas.top() + 14.))
                .pivot(Align2::CENTER_TOP).interactable(false).movable(false).fade_in(false)
                .show(ctx, |ui| {
                    floating(&colors).inner_margin(egui::Margin::symmetric(14, 8)).show(ui, |ui| ui.label(notice));
                });
        }
        if self.inspect.items().is_empty() && self.inspect.relation().is_none() && self.canvas.width() > 260. {
            let text = if let Some([w, h]) = scene.raster_size {
                format!("Saved image · {w} × {h} px")
            } else {
                let [x, y, z] = [0, 1, 2].map(|i| f64::from(scene.bounds[1][i] - scene.bounds[0][i]) * scale);
                format!("{x:.2} × {y:.2} × {z:.2} {suffix}")
            };
            ctx.layer_painter(egui::LayerId::background())
                .text(self.canvas.left_bottom() + vec2(16., -14.), Align2::LEFT_BOTTOM, text, egui::FontId::proportional(12.5), colors.muted);
        }
        if scene.issues > 0 {
            egui::Area::new(egui::Id::new("import-warnings"))
                .fixed_pos(self.canvas.right_bottom() + vec2(-12., if self.strip.is_some() && self.canvas.width() < 900. { -56. } else { -8. }))
                .pivot(Align2::RIGHT_BOTTOM).movable(false).fade_in(false)
                .show(ctx, |ui| {
                    let text = RichText::new(format!("⚠ {}", scene.issues)).size(12.5).color(colors.warning);
                    let hint = if scene.issues == 1 { "1 import warning" } else { "Import warnings" };
                    if ui.add(Button::new(text).frame(false)).on_hover_text(format!("{hint}: some geometry may be missing. Click for details.")).clicked() {
                        self.show_warnings(scene.triangles > 0);
                        ctx.request_repaint();
                    }
                });
        }
    }

    #[cfg(test)]
    pub fn find_names(&self, scene: &Scene) -> Vec<String> {
        self.find.matches.iter().filter_map(|m| scene.parts_review.labels.get(&m.0)).map(|l| super::super::parts::base_name(leaf(l))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_ignores_case_word_order_and_the_multiplication_sign() {
        assert!(found("M5x10 BHCS (3)", &words("m5×10")));
        assert!(found("M5x10 BHCS", &words("bhcs m5")));
        assert!(!found("M5x16 BHCS", &words("m5x10")));
    }

    #[test]
    fn find_prefers_part_names_then_assemblies_and_steps_around() {
        let labels = [(0, "Gantry/M5x10 BHCS"), (1, "Gantry/Rail"), (2, "Bed/M5x10 BHCS (2)"), (3, "Bed/Gantry Shim")];
        let labels: std::collections::BTreeMap<usize, String> = labels.iter().map(|&(i, s)| (i, s.to_owned())).collect();
        let mut scene = super::super::tests::sample_scene(Some(0.001));
        let cube = |x: f32| Some([[x, 0., 0.], [x + 1., 1., 1.]]);
        scene.explosion = super::super::super::explode::Explosion::new(
            vec![cube(0.), cube(2.), cube(4.), cube(6.)], Vec::new(), [3.5, 0.5, 0.5], 8., &labels);
        scene.parts_review.labels = labels;
        let mut tools = Tools::default();
        let find = |tools: &mut Tools, text: &str| {
            tools.find.text = text.into();
            tools.find.search(&scene);
            tools.find_names(&scene)
        };
        assert_eq!(find(&mut tools, "m5x10"), ["M5x10 BHCS", "M5x10 BHCS"]);
        assert_eq!(find(&mut tools, "gantry"), ["Gantry Shim"], "a part's own name wins");
        assert_eq!(find(&mut tools, "bed"), ["M5x10 BHCS", "Gantry Shim"], "an assembly finds its parts");
        assert!(scene.parts_review.state().highlighted(2) && !scene.parts_review.state().highlighted(1));
        assert_eq!([(); 3].map(|_| tools.find.step(false)), [Some(2), Some(3), Some(2)]);
        assert_eq!(tools.find.step(true), Some(3));
        assert_eq!(tools.find.count(), "2 of 2");
        assert!(tools.find.clear(Some(&scene)));
        assert!(!scene.parts_review.state().has_highlight());
        assert_eq!(find(&mut tools, "nothing"), Vec::<String>::new());
    }
}
