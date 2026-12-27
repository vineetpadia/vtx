//! Per-tab inspection overlay. Only a comparison needs a second scene: it
//! contains the old copper as well as the loaded revision. Drop the receiver
//! on close/reload so no stale result can ever replace a different document.
use super::super::review;
use super::{prepare, Prepared, Scene, View};
use egui::{Color32, Context, RichText, ScrollArea, TextEdit, Ui};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};

#[derive(Default)]
pub(super) struct Panel {
    xy: String,
    radius: String,
    uuid: String,
    net: String,
    message: String,
    results: Option<Results>,
    job: Option<Job>,
}
struct Job {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<Results, String>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
enum Results {
    Rows(Vec<(usize, Option<f64>)>),
    Groups(review::Islands),
    Diff {
        data: Arc<Prepared>,
        changes: Vec<review::Change>,
        marks: review::Marks,
        counts: [usize; 3],
    },
}
fn load(
    path: PathBuf,
    data: &Prepared,
    compare: bool,
    cancel: &AtomicBool,
) -> Result<Results, String> {
    if !compare {
        return review::islands(&data.scene.board, &data.scene.index, &path, None, None)
            .map(Results::Groups);
    }
    let comparison = review::compare(&data.scene.board, &path, cancel)?;
    let counts = comparison.counts();
    let review::Comparison {
        board,
        changes,
        marks,
        ..
    } = comparison;
    let (index, mut geometry) = prepare(&board, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    let gpu = data.gpu.comparison(&board, &geometry)?;
    geometry.release_staging();
    let data = Arc::new(Prepared {
        scene: Scene {
            board,
            index,
            geometry,
        },
        gpu,
        key: None,
    });
    Ok(Results::Diff {
        data,
        changes,
        marks,
        counts,
    })
}

fn switch(view: &mut View, from: &Prepared, to: &Prepared) {
    let mut next = View::new(&to.scene);
    next.restore_navigation(view, from.scene.board.layers == to.scene.board.layers);
    next.review_open = view.review_open;
    *view = next;
}

impl Panel {
    pub(super) fn active<'a>(&'a self, base: &'a Prepared) -> &'a Prepared {
        match &self.results {
            Some(Results::Diff { data, .. }) => data,
            _ => base,
        }
    }
    fn clear(&mut self, base: &Prepared, view: &mut View) {
        self.job = None;
        if let Some(Results::Diff { data, .. }) = &self.results {
            switch(view, data, base);
        }
        self.results = None;
        self.message.clear();
        self.net.clear();
        view.circle = None;
        view.display.marks = None;
        view.clear();
    }
    pub(super) fn poll(&mut self, ctx: &Context, base: &Prepared, view: &mut View) {
        let Some(job) = &self.job else { return };
        let result = match job.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err("PCB inspection worker stopped".into()),
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
                return;
            }
        };
        self.job = None;
        match result {
            Ok(results) => {
                if let Results::Diff { data, .. } = &results {
                    switch(view, base, data);
                }
                view.clear();
                view.display.marks = match &results {
                    Results::Groups(sets) => Some(sets.marks.clone()),
                    Results::Diff { marks, .. } => Some(marks.clone()),
                    _ => None,
                };
                self.results = Some(results);
            }
            Err(e) => self.message = e,
        }
    }
    fn start(&mut self, ctx: &Context, base: &Arc<Prepared>, view: &mut View, compare: bool) {
        let dialog = rfd::FileDialog::new();
        let dialog = if compare {
            dialog
                .set_title("Compare to earlier board")
                .add_filter("KiCad board", &["kicad_pcb"])
        } else {
            dialog
                .set_title("Load external island membership")
                .add_filter("Islands", &["json"])
        };
        let Some(path) = dialog.pick_file() else {
            return;
        };
        self.clear(base, view);
        self.message = path.display().to_string();
        let data = base.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let token = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("vtx pcb review".into())
            .spawn(move || {
                let _ = tx.send(load(path, &data, compare, &token));
                wake.request_repaint();
            }) {
            Ok(_) => self.job = Some(Job { cancel, rx }),
            Err(e) => self.message = e.to_string(),
        }
    }
    fn query(&mut self, base: &Prepared, view: &mut View, by_uuid: bool) -> Result<(), String> {
        self.clear(base, view);
        let scene = &base.scene;
        let (b, index) = (&scene.board, &scene.index);
        let rows: Vec<_> = if by_uuid {
            let found = review::locate(b, index, &self.uuid)?;
            view.review_focus(found.bounds, found.ids.first().copied(), b);
            view.display.marks = Some(review::focus(b, found.ids.iter().copied()));
            if let Some(part) = found.component {
                self.message = b.components[part].reference.clone();
            }
            found.ids.into_iter().map(|i| (i, None)).collect()
        } else {
            let circle = review::Circle::parse(&self.xy, &self.radius)?;
            view.review_focus(circle.bounds(), None, b);
            view.circle = Some(circle);
            index
                .near(b, circle.at, circle.radius, None, None)
                .into_iter()
                .map(|(i, d)| (i, Some(d)))
                .collect()
        };
        self.results = Some(Results::Rows(rows));
        Ok(())
    }
    pub(super) fn show(&mut self, ctx: &Context, base: &Arc<Prepared>, view: &mut View) {
        let mut open = view.review_open;
        if open {
            egui::Window::new("Inspect PCB")
                .open(&mut open)
                .default_width(335.)
                .default_pos(egui::pos2(16., 100.))
                .show(ctx, |ui| {
                    if self.xy.is_empty() && self.radius.is_empty() {
                        let [x, y] = view.canvas_center();
                        self.xy = format!("{x:.4},{y:.4}");
                        self.radius = "1".into();
                    }
                    ui.horizontal(|ui| {
                        ui.label("mm");
                        let xy = ui.add(
                            TextEdit::singleline(&mut self.xy)
                                .hint_text("X,Y")
                                .desired_width(130.),
                        );
                        ui.label("Radius").on_hover_text("Search radius in mm");
                        let r = ui.add(
                            TextEdit::singleline(&mut self.radius)
                                .hint_text("Radius")
                                .desired_width(50.),
                        );
                        if ui.button("Near").clicked()
                            || (xy.lost_focus() || r.lost_focus())
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            if let Err(e) = self.query(base, view, false) {
                                self.message = e;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        let id = ui.add(
                            TextEdit::singleline(&mut self.uuid)
                                .hint_text("Paste a KiCad DRC UUID")
                                .desired_width(245.),
                        );
                        if ui.button("Locate").clicked()
                            || id.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            if let Err(e) = self.query(base, view, true) {
                                self.message = e;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui
                            .button("Islands…")
                            .on_hover_text("Load externally computed groups from JSON")
                            .clicked()
                        {
                            self.start(ctx, base, view, false);
                        }
                        if ui
                            .button("Compare…")
                            .on_hover_text("Choose the before board; open tab is after")
                            .clicked()
                        {
                            self.start(ctx, base, view, true);
                        }
                        if ui
                            .button(if self.job.is_some() {
                                "Cancel"
                            } else {
                                "Clear"
                            })
                            .clicked()
                        {
                            self.clear(base, view);
                        }
                        if self.job.is_some() {
                            ui.spinner();
                        }
                    });
                    if !self.message.is_empty() {
                        ui.add(egui::Label::new(&self.message).truncate())
                            .on_hover_text(&self.message);
                    }
                    if let Some(results) = &self.results {
                        ui.separator();
                        results.list(ui, &base.scene, view, &mut self.net);
                    }
                });
        }
        view.review_open = open;
        if !open && (self.results.is_some() || self.job.is_some() || !self.message.is_empty()) {
            self.clear(base, view);
        }
    }
}

fn colored(text: impl Into<String>, color: u32) -> RichText {
    let [r, g, b] = review::rgb(color);
    RichText::new(text).color(Color32::from_rgb(r, g, b))
}
fn rows(ui: &mut Ui, count: usize, mut draw: impl FnMut(&mut Ui, usize)) {
    let height = ui.spacing().interact_size.y;
    ScrollArea::vertical()
        .max_height(225.)
        .show_rows(ui, height, count, |ui, range| {
            for i in range {
                draw(ui, i);
            }
        });
}
fn link(ui: &mut Ui, text: RichText) -> bool {
    ui.add(
        egui::Label::new(text.clone())
            .truncate()
            .sense(egui::Sense::click()),
    )
    .on_hover_text(text)
    .clicked()
}
impl Results {
    fn list(&self, ui: &mut Ui, scene: &Scene, view: &mut View, net: &mut String) {
        let (b, index) = (&scene.board, &scene.index);
        match self {
            Self::Rows(hits) => {
                ui.weak(format!(
                    "{} · all layers",
                    if hits.len() == 1 {
                        "1 object".into()
                    } else {
                        format!("{} objects", hits.len())
                    }
                ));
                rows(ui, hits.len(), |ui, i| {
                    let (id, d) = hits[i];
                    let prefix = d.map_or_else(String::new, |d| format!("{d:.4} mm  "));
                    if link(
                        ui,
                        RichText::new(format!("{prefix}{}", index.describe(b, id))),
                    ) {
                        view.review_focus(index.object_bounds(id), Some(id), b);
                    }
                });
            }
            Self::Groups(sets) => {
                ui.weak("External members only · select an island to isolate");
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(net)
                            .hint_text("Filter by net")
                            .desired_width(170.),
                    );
                    if ui.button("All islands").clicked() {
                        view.clear();
                        view.display.marks = Some(sets.marks.clone());
                    }
                });
                let groups: Vec<_> = sets
                    .groups
                    .iter()
                    .filter(|g| b.nets[g.net].contains(net.as_str()))
                    .collect();
                rows(ui, groups.len(), |ui, i| {
                    let g = groups[i];
                    if link(
                        ui,
                        colored(
                            format!(
                                "{}  ·  island {}  ·  {} objects",
                                b.nets[g.net],
                                g.number,
                                g.objects.len()
                            ),
                            g.color,
                        ),
                    ) {
                        if let Some(bounds) = review::bounds(index, g.objects.iter().copied()) {
                            view.review_focus(bounds, None, b);
                        }
                        let mut marks = vec![0; b.objects.len()];
                        for &id in &g.objects {
                            marks[id] = g.color;
                        }
                        view.display.marks = Some(Arc::new(marks));
                    }
                });
            }
            Self::Diff {
                data,
                changes,
                marks,
                counts,
            } => {
                let (b, index) = (&data.scene.board, &data.scene.index);
                ui.horizontal_wrapped(|ui| {
                    for (i, (label, color)) in [
                        ("added", review::ADDED),
                        ("removed", review::REMOVED),
                        ("changed", review::CHANGED),
                    ]
                    .iter()
                    .enumerate()
                    {
                        ui.label(colored(format!("{} {label}", counts[i]), *color));
                    }
                    ui.label(colored("prior shape", review::PREVIOUS));
                });
                rows(ui, changes.len(), |ui, i| {
                    let c = changes[i];
                    let id = c.after.or(c.before).unwrap();
                    if link(
                        ui,
                        colored(
                            format!("{}  ·  {}", c.status(), index.describe(b, id)),
                            marks[id],
                        ),
                    ) {
                        let bounds =
                            review::bounds(index, c.after.into_iter().chain(c.before)).unwrap();
                        view.review_focus(bounds, Some(id), b);
                    }
                });
            }
        }
    }
}
