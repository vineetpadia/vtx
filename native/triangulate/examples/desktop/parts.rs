use std::{
    cell::{Ref, RefCell},
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use super::model::{Instances, Scene};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Batch {
    pub start: u32,
    pub end: u32,
    pub highlighted: bool,
}

#[derive(Default)]
pub struct Parts {
    // Paths are only available in formats that provide component names.
    pub labels: BTreeMap<usize, String>,
    state: RefCell<State>,
}

#[derive(Default)]
pub struct State {
    hidden: BTreeSet<usize>,
    selected: Option<usize>,
    visibility_revision: u64,
    batches: Vec<Option<Vec<Batch>>>,
}

impl State {
    pub fn has_hidden(&self) -> bool {
        !self.hidden.is_empty()
    }

    pub fn visible(&self, id: usize) -> bool {
        !self.hidden.contains(&id)
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn batches(&self, part: usize) -> Option<&[Batch]> {
        self.batches.get(part)?.as_deref()
    }

    fn for_instances(&self, instances: &Instances) -> Option<Vec<Batch>> {
        if instances.components.is_empty() {
            return None;
        }
        let batches = visible_batches(
            &instances.components,
            instances.positive_count,
            |id| self.visible(id),
            self.selected,
        );
        // An unfiltered batch keeps the original one or two GPU draws.
        let full = batches.len() == usize::from(instances.mirrored_indices.is_some()) + 1
            && batches.first().is_some_and(|batch| batch.start == 0)
            && batches.last().is_some_and(|batch| batch.end == instances.count)
            && batches.iter().map(|batch| batch.end - batch.start).sum::<u32>() == instances.count
            && batches.iter().all(|batch| !batch.highlighted);
        (!full).then_some(batches)
    }

    fn update_batches(&mut self, scene: &Scene) {
        self.batches.clear();
        if self.hidden.is_empty() && self.selected.is_none() {
            return;
        }
        self.batches = scene
            .parts
            .iter()
            .map(|part| part.instances.as_ref().and_then(|instances| self.for_instances(instances)))
            .collect();
    }
}

impl Parts {
    pub fn state(&self) -> Ref<'_, State> {
        self.state.borrow()
    }

    pub fn visibility_revision(&self) -> u64 {
        self.state.borrow().visibility_revision
    }

    pub fn select(&self, scene: &Scene, selected: Option<usize>) -> bool {
        let mut state = self.state.borrow_mut();
        if selected == state.selected {
            return false;
        }
        state.selected = selected;
        state.update_batches(scene);
        true
    }

    pub fn hidden_ids(&self) -> Vec<usize> {
        self.state.borrow().hidden.iter().copied().collect()
    }

    pub fn restore_hidden(&self, scene: &Scene, hidden: &[usize]) -> bool {
        let valid = |id: &usize| scene.explosion.as_ref().is_some_and(|e| e.contains(*id));
        self.set_hidden(scene, hidden.iter().copied().filter(valid).collect())
    }

    pub fn show(&self, scene: &Scene, ids: &[usize], visible: bool) -> bool {
        let mut hidden = self.state.borrow().hidden.clone();
        if visible {
            for id in ids {
                hidden.remove(id);
            }
        } else {
            hidden.extend(ids);
        }
        self.set_hidden(scene, hidden)
    }

    pub fn isolate(&self, scene: &Scene, selected: usize) -> bool {
        let hidden = scene.explosion.iter()
            .flat_map(|explosion| explosion.component_ids())
            .filter(|&id| id != selected)
            .collect();
        self.set_hidden(scene, hidden)
    }

    fn set_hidden(&self, scene: &Scene, hidden: BTreeSet<usize>) -> bool {
        let mut state = self.state.borrow_mut();
        if state.hidden == hidden {
            return false;
        }
        state.hidden = hidden;
        state.visibility_revision = state.visibility_revision.wrapping_add(1);
        state.update_batches(scene);
        true
    }
}

fn visible_batches(
    components: &[usize],
    positive_count: u32,
    visible: impl Fn(usize) -> bool,
    selected: Option<usize>,
) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    for (index, &id) in components.iter().enumerate() {
        if !visible(id) {
            continue;
        }
        let start = index as u32;
        let highlighted = selected == Some(id);
        if let Some(batch) = batches.last_mut().filter(|batch| {
            batch.end == start && start != positive_count && batch.highlighted == highlighted
        }) {
            batch.end += 1;
        } else {
            batches.push(Batch { start, end: start + 1, highlighted });
        }
    }
    batches
}

pub fn pick_ranges(batches: Option<&[Batch]>, count: u32) -> impl Iterator<Item = Range<u32>> + '_ {
    batches.map_or(&[][..], |batches| batches)
        .iter()
        .map(|batch| batch.start..batch.end)
        .chain(batches.is_none().then_some(0..count))
}

#[derive(Default)]
pub struct Panel {
    rows: Vec<Row>,
    collapsed: BTreeSet<usize>,
    shown: Vec<usize>,
    path_order: Vec<usize>,
    visibility_revision: Option<u64>,
    hidden_prefix: Vec<usize>,
    needs_layout: bool,
}

struct Row {
    label: String,
    depth: usize,
    descendants: Range<usize>,
    group_end: usize,
    component: Option<usize>,
}

enum PanelAction {
    Select(Option<usize>),
    Visibility(usize, bool),
    Isolate(usize),
    Reset,
    Group(usize),
}

impl Panel {
    fn load(&mut self, scene: &Scene) {
        self.load_rows(scene.explosion.as_ref().unwrap().component_ids(), &scene.parts_review.labels);
    }

    fn load_rows(&mut self, ids: impl Iterator<Item = usize>, labels: &BTreeMap<usize, String>) {
        let mut order: Vec<_> = ids.collect();
        let path = |id| labels.get(&id).map(String::as_str).unwrap_or("");
        if !labels.is_empty() {
            order.sort_unstable_by(|&a, &b| path(a).split('/').cmp(path(b).split('/')).then_with(|| a.cmp(&b)));
        }
        let mut groups: Vec<(String, usize)> = Vec::new();
        for (position, &id) in order.iter().enumerate() {
            let mut segments = path(id).split('/').filter(|segment| !segment.is_empty()).peekable();
            if segments.peek().is_none() {
                self.end_groups(&mut groups, 0, position);
                self.leaf(id, format!("Part {}", id + 1), 0, position);
                continue;
            }
            let mut depth = 0;
            while let Some(segment) = segments.next() {
                if segments.peek().is_none() {
                    self.end_groups(&mut groups, depth, position);
                    self.leaf(id, segment.to_owned(), depth, position);
                    break;
                }
                if !groups.get(depth).is_some_and(|(name, _)| name == segment) {
                    self.end_groups(&mut groups, depth, position);
                    groups.push((segment.to_owned(), self.rows.len()));
                    self.rows.push(Row {
                        label: segment.to_owned(),
                        depth,
                        descendants: position..position,
                        group_end: 0,
                        component: None,
                    });
                }
                depth += 1;
            }
        }
        self.end_groups(&mut groups, 0, order.len());
        self.path_order = order;
        self.needs_layout = true;
    }

    fn end_groups(&mut self, groups: &mut Vec<(String, usize)>, depth: usize, position: usize) {
        for (_, index) in groups.drain(depth..) {
            self.rows[index].group_end = self.rows.len();
            self.rows[index].descendants.end = position;
        }
    }

    fn leaf(&mut self, id: usize, label: String, depth: usize, position: usize) {
        self.rows.push(Row {
            label,
            depth,
            descendants: position..position + 1,
            group_end: 0,
            component: Some(id),
        });
    }

    fn layout(&mut self) {
        self.shown.clear();
        let mut index = 0;
        while index < self.rows.len() {
            self.shown.push(index);
            index = if self.collapsed.contains(&index) {
                self.rows[index].group_end
            } else {
                index + 1
            };
        }
        self.needs_layout = false;
    }

    fn update_visibility(&mut self, state: &State) {
        if self.visibility_revision == Some(state.visibility_revision) {
            return;
        }
        self.visibility_revision = Some(state.visibility_revision);
        self.hidden_prefix.clear();
        if state.has_hidden() {
            self.hidden_prefix.push(0);
            let mut count = 0;
            for &id in &self.path_order {
                count += usize::from(!state.visible(id));
                self.hidden_prefix.push(count);
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, scene: &Scene, open: &mut bool, frame: egui::Frame, dock: &mut f32) -> bool {
        if self.rows.is_empty() {
            self.load(scene);
        }
        if self.needs_layout {
            self.layout();
        }
        let state = scene.parts_review.state();
        self.update_visibility(&state);
        let selected = state.selected();
        let mut action = None;
        let top = *dock;
        let panel = egui::Window::new("Parts")
            .id(egui::Id::new("parts-panel"))
            .title_bar(false)
            .frame(frame)
            .anchor(egui::Align2::LEFT_TOP, [super::ui::DOCK_MARGIN, top])
            .min_width(super::ui::DOCK_WIDTH)
            .max_width(super::ui::DOCK_WIDTH)
            .fade_in(false)
            .fade_out(false)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                if super::ui::panel_header(ui, "Parts", "Close parts") {
                    *open = false;
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(selected.is_some(), egui::Button::new("Isolate")).clicked() {
                        action = selected.map(PanelAction::Isolate);
                    }
                    if ui.add_enabled(state.has_hidden(), egui::Button::new("Show all")).clicked() {
                        action = Some(PanelAction::Reset);
                    }
                });
                // The list takes what is left between this panel's top and the
                // status bar, after its header, buttons, and frame.
                let height = (ctx.screen_rect().height() - top - 160.).clamp(82., 390.);
                egui::ScrollArea::vertical().max_height(height).auto_shrink([false, true])
                    .show_rows(ui, 25., self.shown.len(), |ui, visible_rows| {
                        for &index in &self.shown[visible_rows] {
                            let row = &self.rows[index];
                            ui.push_id(index, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add_space(row.depth.min(8) as f32 * 11.);
                                    if row.component.is_none() {
                                        let icon = if self.collapsed.contains(&index) { "▸" } else { "▾" };
                                        let toggle = egui::Button::new(icon).frame(false).min_size(egui::vec2(18., 18.));
                                        if ui.add(toggle).on_hover_text("Toggle subassembly").clicked() {
                                            action = Some(PanelAction::Group(index));
                                        }
                                    } else {
                                        ui.add_space(18.);
                                    }
                                    let mut visible = self.hidden_prefix.is_empty()
                                        || self.hidden_prefix[row.descendants.end] == self.hidden_prefix[row.descendants.start];
                                    if ui.checkbox(&mut visible, "").on_hover_text("Show or hide").changed() {
                                        action = Some(PanelAction::Visibility(index, visible));
                                    }
                                    let label = egui::Button::selectable(
                                        row.component.is_some() && row.component == selected,
                                        &row.label,
                                    ).truncate();
                                    if ui.add(label).on_hover_text(&row.label).clicked() {
                                        action = match row.component {
                                            Some(id) => Some(PanelAction::Select((Some(id) != selected).then_some(id))),
                                            None => Some(PanelAction::Group(index)),
                                        };
                                    }
                                });
                            });
                        }
                    });
            });
        super::ui::dock_below(dock, panel.map(|panel| panel.response.rect));
        drop(state);
        let review = &scene.parts_review;
        if !*open {
            return review.select(scene, None);
        }
        match action {
            Some(PanelAction::Select(id)) => review.select(scene, id),
            Some(PanelAction::Visibility(row, visible)) => {
                review.show(scene, &self.path_order[self.rows[row].descendants.clone()], visible)
            }
            Some(PanelAction::Isolate(id)) => review.isolate(scene, id),
            Some(PanelAction::Reset) => review.restore_hidden(scene, &[]),
            Some(PanelAction::Group(row)) => {
                if !self.collapsed.remove(&row) {
                    self.collapsed.insert(row);
                }
                self.needs_layout = true;
                ctx.request_repaint();
                false
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_instances_keep_winding_boundaries_and_selected_runs() {
        assert_eq!(
            visible_batches(&[2, 4, 7, 7, 7, 8], 3, |id| id != 4, Some(7)),
            vec![
                Batch { start: 0, end: 1, highlighted: false },
                Batch { start: 2, end: 3, highlighted: true },
                Batch { start: 3, end: 5, highlighted: true },
                Batch { start: 5, end: 6, highlighted: false },
            ],
        );
        assert_eq!(pick_ranges(Some(&[]), 4).count(), 0);
        assert_eq!(pick_ranges(None, 4).collect::<Vec<_>>(), vec![0..4]);
    }

    #[test]
    fn a_subassembly_contains_only_its_descendants_and_collapses_together() {
        let labels = BTreeMap::from([
            (1, "Gearbox/Carrier/Bearing".into()),
            (2, "Gearbox/Carrier/Shaft".into()),
            (3, "Gearbox/Cover".into()),
            (4, "Motor".into()),
        ]);
        let mut panel = Panel::default();
        panel.load_rows(0..5, &labels);
        let gearbox = &panel.rows[1];
        let carrier = &panel.rows[2];
        assert_eq!(&panel.path_order[gearbox.descendants.clone()], &[1, 2, 3]);
        assert_eq!(&panel.path_order[carrier.descendants.clone()], &[1, 2]);
        panel.collapsed.insert(2);
        panel.layout();
        assert_eq!(panel.shown, vec![0, 1, 2, 5, 6]);
    }
}
