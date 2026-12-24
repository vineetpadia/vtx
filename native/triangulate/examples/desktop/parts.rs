use std::{
    cell::{Ref, RefCell},
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use super::{model::{Instances, Scene}, symbols::Icon};

/// The last level of a slash-separated component path.
pub fn leaf(path: &str) -> &str {
    path.rsplit('/').find(|s| !s.trim().is_empty()).unwrap_or(path)
}

/// A leaf name without the "(2)" that CAD programs add to copies.
pub fn base_name(leaf: &str) -> String {
    let strip = |mut s: &str| {
        while let Some((head, tail)) = s.trim_end().rsplit_once(" (") {
            let number = tail.strip_suffix(')').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            if !number || head.trim().is_empty() { break; }
            s = head;
        }
        s.trim_end().to_owned()
    };
    // The copy number belongs to the product, ahead of any body label.
    match leaf.split_once(" · ") {
        Some((product, body)) => format!("{} · {body}", strip(product)),
        None => strip(leaf),
    }
}

/// A part's assembled size, and how many parts share its name and size.
pub fn copies(scene: &Scene, id: usize) -> Option<([f64; 3], usize)> {
    let mut sizes: BTreeMap<usize, [[f32; 3]; 2]> = BTreeMap::new();
    for instances in scene.parts.iter().filter_map(|part| part.instances.as_ref()) {
        for (&component, [low, high]) in instances.components.iter().zip(&instances.bounds) {
            let bounds = sizes.entry(component).or_insert([*low, *high]);
            for axis in 0..3 {
                bounds[0][axis] = bounds[0][axis].min(low[axis]);
                bounds[1][axis] = bounds[1][axis].max(high[axis]);
            }
        }
    }
    let size = |[lo, hi]: [[f32; 3]; 2]| [0, 1, 2].map(|i| f64::from(hi[i]) - f64::from(lo[i]));
    // Rotated copies have the same extents in another order, up to rounding.
    let sorted = |mut v: [f64; 3]| {
        v.sort_by(f64::total_cmp);
        v
    };
    let labels = &scene.parts_review.labels;
    let name = |id| labels.get(&id).map(|path| base_name(leaf(path)));
    let own = size(*sizes.get(&id)?);
    let (shape, label) = (sorted(own), name(id));
    let near = f64::from(scene.diameter) * 1e-4;
    let count = sizes.iter().filter(|&(&other, &bounds)| {
        other == id || label.is_some() && sorted(size(bounds)).iter().zip(&shape).all(|(a, b)| (a - b).abs() <= near)
            && name(other) == label
    }).count();
    Some((own, count))
}

/// Union all material regions, then move the box with the requested camera
/// (the GPU's applied explosion may still be one frame behind).
pub fn component_bounds(scene: &Scene, id: usize, camera: &super::camera::Camera) -> Option<[[f32; 3]; 2]> {
    let explosion = scene.explosion.as_ref().filter(|e| e.contains(id))?;
    let mut bounds = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
    for instances in scene.parts.iter().filter_map(|part| part.instances.as_ref()) {
        for (&component, [low, high]) in instances.components.iter().zip(&instances.bounds) {
            if component == id {
                for axis in 0..3 {
                    bounds[0][axis] = bounds[0][axis].min(low[axis]);
                    bounds[1][axis] = bounds[1][axis].max(high[axis]);
                }
            }
        }
    }
    if !bounds[0][0].is_finite() {
        return None;
    }
    for axis in 0..3 {
        let mut direction = [0.; 3];
        direction[axis] = 1.;
        let shift = explosion.displacement(id, direction, camera.explode, camera.legacy_explode);
        bounds[0][axis] += shift;
        bounds[1][axis] += shift;
    }
    Some(bounds)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Batch {
    pub start: u32,
    pub end: u32,
    pub highlighted: bool,
    pub transparent: bool,
}

#[derive(Default)]
pub struct Parts {
    // Paths are only available in formats that provide component names.
    pub labels: BTreeMap<usize, String>,
    // Immutable placement colors, allocated only for the selected display styles.
    pub(super) paint: [std::cell::OnceCell<wgpu::Buffer>; 2],
    state: RefCell<State>,
}

/// Document-local snapshot; excludes selection and derived draw batches.
#[derive(PartialEq)]
pub(super) struct Visibility {
    hidden: Vec<usize>,
    transparent: Vec<usize>,
}

#[derive(Default)]
pub struct State {
    hidden: BTreeSet<usize>,
    transparent: BTreeSet<usize>,
    visible_transparency: bool,
    selected: Option<usize>,
    /// Components emphasized with the selection, such as command-line matches.
    marked: BTreeSet<usize>,
    visibility_revision: u64,
    transparency_revision: u64,
    batches: Vec<Option<Vec<Batch>>>,
}

impl State {
    pub fn has_hidden(&self) -> bool {
        !self.hidden.is_empty()
    }

    pub fn visible(&self, id: usize) -> bool {
        !self.hidden.contains(&id)
    }

    pub fn transparent(&self, id: usize) -> bool {
        self.transparent.contains(&id)
    }

    pub fn has_transparency(&self) -> bool {
        !self.transparent.is_empty()
    }

    pub fn visible_transparency(&self) -> bool {
        self.visible_transparency
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn highlighted(&self, id: usize) -> bool {
        self.selected == Some(id) || self.marked.contains(&id)
    }

    pub fn has_highlight(&self) -> bool {
        self.selected.is_some() || !self.marked.is_empty()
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
            self,
        );
        // An unfiltered batch keeps the original one or two GPU draws.
        let full = batches.len() == usize::from(instances.mirrored_indices.is_some()) + 1
            && batches.first().is_some_and(|batch| batch.start == 0)
            && batches.last().is_some_and(|batch| batch.end == instances.count)
            && batches.iter().map(|batch| batch.end - batch.start).sum::<u32>() == instances.count
            && batches.iter().all(|batch| !batch.highlighted && !batch.transparent);
        (!full).then_some(batches)
    }

    fn update_batches(&mut self, scene: &Scene) {
        self.batches.clear();
        self.visible_transparency = self.transparent.iter().any(|&id| self.visible(id));
        if !self.has_hidden() && !self.has_transparency() && !self.has_highlight() {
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

    pub(super) fn review_revision(&self) -> (u64, u64) {
        let state = self.state.borrow();
        (state.visibility_revision, state.transparency_revision)
    }

    pub(super) fn visibility(&self) -> Visibility {
        let state = self.state.borrow();
        Visibility {
            hidden: state.hidden.iter().copied().collect(),
            transparent: state.transparent.iter().copied().collect(),
        }
    }

    pub(super) fn restore_visibility(&self, scene: &Scene, snapshot: &Visibility) {
        let mut state = self.state.borrow_mut();
        if !state.hidden.iter().eq(&snapshot.hidden) {
            state.hidden = snapshot.hidden.iter().copied().collect();
            state.visibility_revision = state.visibility_revision.wrapping_add(1);
        }
        if !state.transparent.iter().eq(&snapshot.transparent) {
            state.transparent = snapshot.transparent.iter().copied().collect();
            state.transparency_revision = state.transparency_revision.wrapping_add(1);
        }
        state.update_batches(scene);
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

    pub fn mark(&self, scene: &Scene, ids: &[usize]) {
        let mut state = self.state.borrow_mut();
        state.marked = ids.iter().copied().collect();
        state.update_batches(scene);
    }

    pub fn toggle_transparent(&self, scene: &Scene, id: usize) -> bool {
        if !scene.explosion.as_ref().is_some_and(|e| e.contains(id)) {
            return false;
        }
        let mut state = self.state.borrow_mut();
        if !state.transparent.remove(&id) {
            state.transparent.insert(id);
        }
        state.transparency_revision = state.transparency_revision.wrapping_add(1);
        state.update_batches(scene);
        true
    }

    pub fn show_all(&self, scene: &Scene) -> bool {
        let mut state = self.state.borrow_mut();
        if !state.has_hidden() && !state.has_transparency() {
            return false;
        }
        if state.has_hidden() {
            state.hidden.clear();
            state.visibility_revision = state.visibility_revision.wrapping_add(1);
        }
        if state.has_transparency() {
            state.transparent.clear();
            state.transparency_revision = state.transparency_revision.wrapping_add(1);
        }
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
    state: &State,
) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    for (index, &id) in components.iter().enumerate() {
        if !state.visible(id) {
            continue;
        }
        let start = index as u32;
        let highlighted = state.highlighted(id);
        let transparent = state.transparent(id);
        if let Some(batch) = batches.last_mut().filter(|batch| {
            batch.end == start && start != positive_count
                && batch.highlighted == highlighted && batch.transparent == transparent
        }) {
            batch.end += 1;
        } else {
            batches.push(Batch { start, end: start + 1, highlighted, transparent });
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
    search: String,
    last_selected: Option<usize>,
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
    Transparent(usize),
    Reset,
    Group(usize),
}

const OUTLINE_ROWS: usize = 80;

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
        // A long tree opens as an outline of its top-level assemblies.
        if self.rows.len() > OUTLINE_ROWS {
            self.collapsed = (0..self.rows.len()).filter(|&i| self.rows[i].component.is_none()).collect();
        }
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
        let query = self.search.trim().to_lowercase();
        if !query.is_empty() {
            // Hold back unmatched groups until their first match. A matching
            // group shows its entire subtree, without changing collapse state.
            let mut pending: Vec<usize> = Vec::new();
            let mut matched_end = 0;
            for (index, row) in self.rows.iter().enumerate() {
                while pending.last().is_some_and(|&i| self.rows[i].group_end <= index) {
                    pending.pop();
                }
                if index < matched_end || row.label.to_lowercase().contains(&query) {
                    self.shown.append(&mut pending);
                    self.shown.push(index);
                    matched_end = matched_end.max(row.group_end);
                } else if row.component.is_none() {
                    pending.push(index);
                }
            }
            self.needs_layout = false;
            return;
        }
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

    fn reveal_selection(&mut self, selected: Option<usize>) -> Option<usize> {
        if self.last_selected == selected {
            return None;
        }
        self.last_selected = selected;
        let id = selected?;
        let index = self.rows.iter().position(|row| row.component == Some(id))?;
        if let Ok(position) = self.shown.binary_search(&index) {
            return Some(position);
        }
        self.search.clear();
        let rows = &self.rows;
        self.collapsed.retain(|&group| !(group < index && index < rows[group].group_end));
        self.layout();
        self.shown.binary_search(&index).ok()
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

    pub fn show(&mut self, ui: &mut egui::Ui, scene: &Scene) -> bool {
        if self.rows.is_empty() {
            self.load(scene);
        }
        let state = scene.parts_review.state();
        self.update_visibility(&state);
        let selected = state.selected();
        if self.needs_layout {
            self.layout();
        }
        let reveal = self.reveal_selection(selected);
        let mut action = None;
        ui.scope(|ui| {
                let mut edited = false;
                ui.horizontal(|ui| {
                    edited = ui.add(egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search parts").desired_width(ui.available_width() - 36.)).changed();
                    if !self.search.is_empty() && ui.button("×").on_hover_text("Clear search").clicked() {
                        self.search.clear();
                        edited = true;
                    }
                });
                if edited {
                    self.layout();
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.;
                    if ui.add_enabled(selected.is_some(), egui::Button::new("Isolate")).clicked() {
                        action = selected.map(PanelAction::Isolate);
                    }
                    let transparent = selected.is_some_and(|id| state.transparent(id));
                    if ui.add_enabled(selected.is_some(), egui::Button::selectable(transparent, "Transparent"))
                        .on_hover_text("Toggle transparency for the selected part").clicked() {
                        action = selected.map(PanelAction::Transparent);
                    }
                    if ui.add_enabled(state.has_hidden() || state.has_transparency(), egui::Button::new("Show all")).clicked() {
                        action = Some(PanelAction::Reset);
                    }
                });
                let height = ui.available_height().max(58.);
                if self.shown.is_empty() {
                    ui.weak("No matching parts");
                    return;
                }
                let mut scroll = egui::ScrollArea::vertical().max_height(height).auto_shrink([false, true]);
                if let Some(position) = reveal {
                    let stride = 25. + ui.spacing().item_spacing.y;
                    scroll = scroll.vertical_scroll_offset(((position as f32 + 0.5) * stride - height * 0.5).max(0.));
                } else if edited {
                    scroll = scroll.vertical_scroll_offset(0.);
                }
                let searching = !self.search.trim().is_empty();
                scroll
                    .show_rows(ui, 25., self.shown.len(), |ui, visible_rows| {
                        for &index in &self.shown[visible_rows] {
                            let row = &self.rows[index];
                            ui.push_id(index, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add_space(row.depth.min(8) as f32 * 11.);
                                    if row.component.is_none() && !searching {
                                        let icon = if self.collapsed.contains(&index) { Icon::Closed } else { Icon::Options };
                                        if icon.button(ui, "Toggle subassembly") {
                                            action = Some(PanelAction::Group(index));
                                        }
                                    } else {
                                        ui.add_space(24.);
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
                                            None if !searching => Some(PanelAction::Group(index)),
                                            None => None,
                                        };
                                    }
                                });
                            });
                        }
                    });
            });
        drop(state);
        let review = &scene.parts_review;
        match action {
            Some(PanelAction::Select(id)) => {
                // A row clicked here is already in view.
                self.last_selected = id;
                review.select(scene, id)
            }
            Some(PanelAction::Visibility(row, visible)) => {
                review.show(scene, &self.path_order[self.rows[row].descendants.clone()], visible)
            }
            Some(PanelAction::Isolate(id)) => review.isolate(scene, id),
            Some(PanelAction::Transparent(id)) => review.toggle_transparent(scene, id),
            Some(PanelAction::Reset) => review.show_all(scene),
            Some(PanelAction::Group(row)) => {
                if !self.collapsed.remove(&row) {
                    self.collapsed.insert(row);
                }
                self.needs_layout = true;
                ui.ctx().request_repaint();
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
            visible_batches(&[2, 4, 7, 7, 7, 8, 9], 3, &State {
                hidden: BTreeSet::from([4]),
                selected: Some(7),
                transparent: BTreeSet::from([7, 9]),
                ..Default::default()
            }),
            vec![
                Batch { start: 0, end: 1, highlighted: false, transparent: false },
                Batch { start: 2, end: 3, highlighted: true, transparent: true },
                Batch { start: 3, end: 5, highlighted: true, transparent: true },
                Batch { start: 5, end: 6, highlighted: false, transparent: false },
                Batch { start: 6, end: 7, highlighted: false, transparent: true },
            ],
        );
        assert_eq!(pick_ranges(Some(&[]), 4).count(), 0);
        assert_eq!(pick_ranges(None, 4).collect::<Vec<_>>(), vec![0..4]);
    }

    #[test]
    fn search_keeps_ancestors_and_reveals_external_selection_once() {
        let mut panel = Panel::default();
        panel.load_rows(0..3, &BTreeMap::from([
            (0, "A/B/Bolt".into()), (1, "A/B/Nut".into()), (2, "A/C/Cap".into()),
        ]));
        panel.collapsed.extend([0, 1, 4]);
        panel.search = " bOLt ".into();
        panel.layout();
        assert_eq!(panel.shown, [0, 1, 2]);
        assert_eq!(panel.reveal_selection(Some(0)), Some(2));
        assert_eq!(panel.reveal_selection(Some(0)), None);
        assert_eq!(panel.collapsed.len(), 3);
        assert_eq!(panel.reveal_selection(Some(2)), Some(3));
        assert!(panel.search.is_empty());
        assert_eq!(panel.shown, [0, 1, 4, 5]);
    }

    #[test]
    fn copy_numbers_are_dropped_but_real_names_are_kept() {
        for (name, base) in [
            ("M3x8 SHCS (164)", "M3x8 SHCS"), ("Clip (1) (12)", "Clip"), ("Pulley (2) · Body1", "Pulley · Body1"),
            ("Foam Tape (3mm)", "Foam Tape (3mm)"), ("(2)", "(2)"), ("Plate", "Plate"),
        ] {
            assert_eq!(base_name(name), base);
        }
        assert_eq!(leaf("Gantry/B Drive/Shim"), "Shim");
        assert_eq!(leaf("Shim/"), "Shim");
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
