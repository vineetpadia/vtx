//! Analysis is explicitly requested, bounded, and outside the frame loop.
//! Keep only the active scope's assembled snapshot and acceleration structures.
use super::{
    analysis_view::Display,
    camera::Camera,
    clearance,
    geometry::{Body, Snapshot, Worker},
    health,
    model::Scene,
    render::Renderer,
    sampling,
    spatial::Bvh,
    tabs::Bar,
    theme,
    vec3::P,
};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, OnceLock,
};

pub struct Study {
    pub bodies: Vec<Body>,
    pub trees: Vec<Bvh>,
    pub(super) health: health::Cache,
    pub(super) sampling: sampling::Cache,
}
impl Study {
    pub fn build(bodies: Vec<Body>, stop: &AtomicBool) -> Result<Self, String> {
        if bodies.is_empty() {
            return Err("No mesh geometry.".into());
        }
        let trees = bodies
            .iter()
            .map(|b| Bvh::build(&b.triangles, stop))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            bodies,
            trees,
            health: Default::default(),
            sampling: Default::default(),
        })
    }
}

pub enum Output {
    Health(health::Report),
    Clearance(clearance::Report),
    Samples(sampling::Report),
    Local(sampling::Sample),
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Mode {
    #[default]
    Health,
    Thickness,
    Clearance,
    Deviation,
}
impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Health => "Geometry health",
            Self::Thickness => "Wall thickness",
            Self::Clearance => "Clearance & interference",
            Self::Deviation => "Surface deviation",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Request {
    mode: Mode,
    selected: Option<usize>,
    second: Option<usize>,
    threshold: f64,
    local: Option<P>,
    align: bool,
}
impl Request {
    fn scope(self) -> [Option<usize>; 2] {
        match self.mode {
            Mode::Health | Mode::Thickness => [self.selected, None],
            Mode::Clearance if self.second.is_some() => [self.selected, self.second],
            _ => [None, None],
        }
    }
}

struct Reference {
    snapshot: Snapshot,
    factor: f64,
    translation: P,
}
impl Reference {
    fn new(
        a: &Scene,
        b: &Scene,
        a_units: Option<f64>,
        b_units: Option<f64>,
        align: bool,
    ) -> Result<Self, String> {
        let factor = match (a_units, b_units) {
            (Some(x), Some(y)) if x > 0. && y > 0. => y / x,
            (None, None) => 1.,
            _ => return Err("Set source units for both models in Properties first.".into()),
        };
        let translation = if align {
            [0, 1, 2].map(|i| f64::from(a.center[i]) - f64::from(b.center[i]) * factor)
        } else {
            [0.; 3]
        };
        Ok(Self {
            snapshot: Snapshot::capture(b, None)?,
            factor,
            translation,
        })
    }
    fn read(
        self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        stop: &AtomicBool,
    ) -> Result<Study, String> {
        let mut bodies = self.snapshot.read(device, queue, stop)?;
        if self.factor == 1. && self.translation == [0.; 3] {
            return Study::build(bodies, stop);
        }
        for b in &mut bodies {
            for (pos, point) in b.triangles.iter_mut().flatten().enumerate() {
                if pos % 8192 == 0 && stop.load(Ordering::Relaxed) {
                    return Err("Cancelled".into());
                }
                for i in 0..3 {
                    point[i] = point[i] * self.factor + self.translation[i];
                }
            }
        }
        Study::build(bodies, stop)
    }
}

fn evaluate(
    request: Request,
    study: &Study,
    reference: Option<&Study>,
    stop: &AtomicBool,
) -> Result<Output, String> {
    match request.mode {
        Mode::Health => {
            let mut report = study.health.report(&study.bodies, stop)?.clone();
            health::check_crossings(&mut report, &study.bodies, &study.trees, stop)?;
            Ok(Output::Health(report))
        }
        Mode::Thickness => match request.local {
            Some(p) => sampling::local_thickness_until(study, p, stop).map(Output::Local),
            None => sampling::thickness(study, stop).map(Output::Samples),
        },
        Mode::Clearance => match request.selected {
            Some(id) => {
                clearance::inspect_selected(study, id, request.second, request.threshold, stop)
            }
            None => clearance::inspect(study, request.threshold, stop),
        }
        .map(Output::Clearance),
        Mode::Deviation => {
            sampling::deviation(study, reference.ok_or("Choose another open model.")?, stop)
                .map(Output::Samples)
        }
    }
}

type Reply = Result<Output, String>;
struct Job {
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Reply>,
    request: Request,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(PartialEq)]
struct DeviationSource {
    tab: Option<usize>,
    model: u64,
    units: [Option<f64>; 2],
}

#[derive(Default)]
pub struct Panel {
    mode: Mode,
    selected_only: bool,
    selected: Option<usize>,
    second: Option<usize>,
    reference: Option<usize>,
    align: bool,
    clearance: Option<f64>,
    pub picking: bool,
    request: Option<Request>,
    job: Option<Job>,
    model: Option<wgpu::Buffer>,
    cache: Option<([Option<usize>; 2], Arc<OnceLock<Study>>)>,
    deviation_source: Option<DeviationSource>,
    reports: Vec<(Request, Arc<Output>)>,
    output: Option<Arc<Output>>,
    display: Display,
    message: String,
    refresh: bool,
    mapped: bool,
    focused: bool,
    visibility: u64,
}

impl Panel {
    pub fn set_focus(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            self.refresh = true;
        }
    }
    pub fn reference(&self) -> Option<usize> {
        self.reference
    }
    pub fn busy(&self) -> bool {
        self.job.is_some() || self.request.is_some()
    }
    fn reset_result(&mut self) {
        self.job = None;
        self.request = None;
        self.output = None;
        self.display = Display::default();
        self.picking = false;
        self.message.clear();
        self.refresh = true;
    }
    fn bind_model(&mut self, scene: &Scene) {
        let model = scene.parts.first().map(|part| &part.positions);
        if self.model.as_ref() != model {
            if self.model.is_some() {
                self.reset_result();
                self.cache = None;
                self.reports.clear();
                self.second = None;
            }
            self.model = model.cloned();
        }
    }
    // One compact report per tool plus the last probe, never the BVHs or
    // assembled triangles. Display changes don't alter model-space results.
    fn remember(&mut self, request: Request, output: Output) {
        self.reports.retain(|(r, _)| {
            r.mode != request.mode || r.local.is_some() != request.local.is_some()
        });
        let output = Arc::new(output);
        self.reports.push((request, output.clone()));
        self.output = Some(output);
    }
    pub fn suspend(&mut self, renderer: &Renderer) {
        self.cache = None;
        self.job = None;
        self.request = None;
        self.picking = false;
        if self.mapped {
            renderer.set_markers(&[]);
            self.mapped = false;
        }
        self.refresh = true;
    }
    pub fn tabs_changed(&mut self) {
        self.reference = None;
        self.deviation_source = None;
        self.reports.retain(|(r, _)| r.mode != Mode::Deviation);
        if self.mode == Mode::Deviation {
            self.reset_result();
        }
    }
    fn request(&mut self, local: Option<P>) {
        self.reset_result();
        self.request = Some(Request {
            mode: self.mode,
            selected: self.selected,
            second: if self.mode == Mode::Clearance {
                self.second
            } else {
                None
            },
            threshold: if self.mode == Mode::Clearance {
                self.clearance.unwrap_or(0.)
            } else {
                0.
            },
            local,
            align: self.mode == Mode::Deviation && self.align,
        });
    }
    pub fn pick(&mut self, hit: Option<super::picking::Hit>) {
        self.picking = false;
        if self.mode == Mode::Clearance {
            if let Some(id) = hit
                .and_then(|h| h.component)
                .filter(|&id| Some(id) != self.selected)
            {
                self.second = Some(id);
                self.reset_result();
            } else {
                self.message = "Pick a different component.".into();
            }
            return;
        }
        if let Some(h) = hit.filter(|h| {
            h.normal.is_some() && (self.selected.is_none() || h.component == self.selected)
        }) {
            self.request(Some(h.point.map(f64::from)));
        } else {
            self.message = "Pick inside a visible face of the analysis target.".into();
        }
    }
    fn start(
        &mut self,
        request: Request,
        scene: &Scene,
        other: Option<(&Scene, Option<f64>)>,
        units: Option<f64>,
        renderer: &Renderer,
        worker: Worker,
    ) -> Result<Job, String> {
        let scope = request.scope();
        let cached = self
            .cache
            .as_ref()
            .filter(|(s, _)| *s == scope || (request.mode == Mode::Clearance && *s == [None; 2]))
            .map(|(_, cell)| cell.clone());
        let (cell, source) = match cached {
            Some(cell) if cell.get().is_some() => (cell, None),
            _ => {
                // A return to Assemble may have happened in this same frame,
                // before the renderer applies the new instance transforms.
                if let Some(explosion) = &scene.explosion {
                    explosion.apply(&renderer.uploader.queue, 0., false);
                }
                let source = Snapshot::capture_scope(scene, scope)?;
                let cell = Arc::new(OnceLock::new());
                self.cache = Some((scope, cell.clone()));
                (cell, Some(source))
            }
        };
        let reference = if request.mode == Mode::Deviation {
            let (b, b_units) = other.ok_or("Open a second model first.")?;
            Some(Reference::new(scene, b, units, b_units, request.align)?)
        } else {
            None
        };
        let device = renderer.uploader.device.clone();
        let queue = renderer.uploader.queue.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        std::thread::Builder::new()
            .name("VTX geometry analysis".into())
            .spawn(move || {
                let _worker = worker;
                let work = || -> Reply {
                    if let Some(snapshot) = source {
                        let bodies = snapshot.read(&device, &queue, &cancel)?;
                        let study = Study::build(bodies, &cancel)?;
                        // Reuse a finished build even when the query itself is cancelled.
                        cell.get_or_init(|| study);
                    }
                    let study = cell.get().ok_or("No snapshot")?;
                    let other = reference
                        .map(|r| r.read(&device, &queue, &cancel))
                        .transpose()?;
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Cancelled".into());
                    }
                    evaluate(request, study, other.as_ref(), &cancel)
                };
                let _ = tx.send(work());
            })
            .map_err(|e| e.to_string())?;
        Ok(Job { stop, rx, request })
    }

    /// Called before drawing. A dirty map requires a real scene pass, not the cached frame.
    pub fn tick(
        &mut self,
        active: bool,
        scene: &Scene,
        other: Option<(&Scene, Option<f64>)>,
        units: Option<f64>,
        renderer: &Renderer,
        ctx: &egui::Context,
    ) -> bool {
        if !active {
            let dirty = self.mapped;
            if dirty || self.busy() || self.picking || self.cache.is_some() {
                self.suspend(renderer);
            }
            return dirty;
        }
        self.bind_model(scene);
        if self.mode == Mode::Deviation {
            let source = other.map(|(scene, b_units)| {
                // Include the actual reference, not just its tab slot. Avoid
                // keeping another document's GPU buffers alive while parked.
                let mut id = DefaultHasher::new();
                scene.parts.first().map(|p| &p.positions).hash(&mut id);
                DeviationSource {
                    tab: self.reference,
                    model: id.finish(),
                    units: [units, b_units],
                }
            });
            if source != self.deviation_source {
                self.deviation_source = source;
                self.reports.retain(|(r, _)| r.mode != Mode::Deviation);
                if self.job.is_some() || self.output.is_some() {
                    self.reset_result();
                    ctx.request_repaint();
                }
            }
        }
        if let Some(request) = self.request {
            if let Some((_, report)) = self.reports.iter().find(|(key, _)| *key == request) {
                self.output = Some(report.clone());
                self.request = None;
                self.refresh = true;
                ctx.request_repaint();
            } else if let Some(worker) = Worker::acquire() {
                self.request = None;
                match self.start(request, scene, other, units, renderer, worker) {
                    Ok(job) => self.job = Some(job),
                    Err(e) => {
                        self.message = e;
                        ctx.request_repaint();
                    }
                }
            }
        }
        if let Some(job) = &self.job {
            let result = match job.rx.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Analysis worker stopped.".into())),
            };
            if let Some(result) = result {
                let request = job.request;
                self.job = None;
                match result {
                    Ok(out) => self.remember(request, out),
                    Err(e) => self.message = e,
                }
                self.refresh = true;
                ctx.request_repaint();
            }
        }
        let rev = scene.parts_review.visibility_revision();
        if self.refresh || rev != self.visibility {
            self.visibility = rev;
            self.refresh = false;
            let markers = self
                .output
                .as_ref()
                .filter(|_| !self.focused)
                .map(|r| self.display.markers(r, scene))
                .unwrap_or_default();
            let dirty = self.mapped || !markers.is_empty();
            self.mapped = !markers.is_empty();
            if dirty {
                renderer.set_markers(&markers);
            }
            return dirty;
        }
        false
    }

    pub fn show_health(&mut self) {
        if self.mode != Mode::Health {
            self.mode = Mode::Health;
            self.reset_result();
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        scene: &Scene,
        camera: &mut Camera,
        bar: &Bar,
        scale: f64,
        unit: &str,
    ) -> bool {
        self.bind_model(scene);
        let before = (self.mode, self.selected, self.reference, self.align);
        egui::ComboBox::from_id_salt("study")
            .width(ui.available_width() - 8.)
            .selected_text(self.mode.label())
            .show_ui(ui, |ui| {
                for m in [
                    Mode::Health,
                    Mode::Thickness,
                    Mode::Clearance,
                    Mode::Deviation,
                ] {
                    ui.selectable_value(&mut self.mode, m, m.label());
                }
            });
        if self.mode != before.0 {
            self.reset_result();
        }
        if camera.explode != 0. {
            ui.weak("Return to Assemble before analysis. Measurements use assembled coordinates.");
            return false;
        }
        if self.mode == Mode::Deviation {
            self.selected = None;
            if bar.names.len() < 2 {
                ui.weak("Open another revision in a second tab to measure surface changes.");
                return false;
            }
            if self
                .reference
                .is_none_or(|i| i >= bar.names.len() || i == bar.active)
            {
                self.reference = (0..bar.names.len()).find(|&i| i != bar.active);
            }
            ui.label("Reference");
            let name = self
                .reference
                .and_then(|i| bar.names.get(i))
                .map_or("Choose model", String::as_str);
            egui::ComboBox::from_id_salt("reference")
                .width(ui.available_width() - 8.)
                .selected_text(name)
                .show_ui(ui, |ui| {
                    for (i, n) in bar.names.iter().enumerate() {
                        if i != bar.active {
                            ui.selectable_value(&mut self.reference, Some(i), n);
                        }
                    }
                });
            ui.checkbox(&mut self.align, "Align bounding-box centers");
            ui.weak("Unsigned, sampled in both directions. No rotation registration. Both unitless files use the same scale.");
        } else {
            let id = scene.parts_review.state().selected();
            if id.is_none() {
                self.selected_only = false;
            }
            if let Some(id) = id {
                let target = if self.mode == Mode::Clearance {
                    format!("Start from part {}", id + 1)
                } else {
                    format!("Only part {}", id + 1)
                };
                ui.checkbox(&mut self.selected_only, target);
            }
            self.selected = id.filter(|_| self.selected_only);
        }
        if before != (self.mode, self.selected, self.reference, self.align) {
            self.second = None;
            self.reset_result();
        }
        if self.mode == Mode::Clearance {
            if scene.explosion.is_none() {
                ui.weak("Open an assembly with separate components.");
                return false;
            }
            if self.selected.is_some() {
                ui.horizontal(|ui| {
                    if let Some(id) = self.second {
                        ui.label(format!("Against part {}", id + 1));
                        if ui.button("Use all").clicked() {
                            self.second = None;
                            self.reset_result();
                        }
                    } else if ui
                        .selectable_label(self.picking, "Pick second part")
                        .clicked()
                    {
                        self.picking = !self.picking;
                    }
                });
                if self.second.is_none() {
                    ui.weak("Without a second pick, checks all other parts.");
                }
            } else {
                ui.weak("Click a part to scope the check, or run on the whole assembly.");
            }
            let original = self.clearance;
            let limit = self.clearance.get_or_insert(1. / scale);
            let mut value = *limit * scale;
            ui.horizontal(|ui| {
                ui.label("Clearance");
                if ui
                    .add(
                        egui::DragValue::new(&mut value)
                            .range(0.0..=1e10)
                            .speed(0.01)
                            .suffix(format!(" {unit}")),
                    )
                    .changed()
                {
                    *limit = value / scale;
                }
            });
            if original.is_some() && original != self.clearance {
                self.reset_result();
            }
            ui.weak("Surface distance and potential interference, not penetration depth.");
        }
        if self.mode == Mode::Health {
            if scene.issues > 0 {
                ui.label(format!("{} import warnings", scene.issues));
            }
            if !scene.diagnostics.is_empty() {
                egui::CollapsingHeader::new("Import details")
                    .default_open(scene.issues > 0)
                    .show(ui, |ui| {
                        for msg in scene.diagnostics.iter().take(12) {
                            ui.label(msg);
                        }
                    });
            }
        }
        if self.mode == Mode::Thickness {
            ui.weak("Samples inward rays on closed shells. Not a guaranteed minimum.");
        }
        ui.weak("Includes hidden geometry. Section cuts are visual only.");
        if self.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Analyzing…");
                if ui.button("Cancel").clicked() {
                    self.reset_result();
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Run analysis").clicked() {
                    self.request(None);
                }
                if self.mode == Mode::Thickness
                    && ui.selectable_label(self.picking, "Pick wall").clicked()
                {
                    self.picking = !self.picking;
                }
                if self.output.is_some() && ui.button("Clear").clicked() {
                    self.cache = None;
                    self.reports.clear();
                    self.reset_result();
                }
            });
        }
        if self.picking {
            ui.label(if self.mode == Mode::Clearance {
                "Click the other part on the model."
            } else {
                "Click inside a surface to measure its normal chord."
            });
        }
        if !self.message.is_empty() {
            ui.colored_label(theme::palette(ui.ctx()).warning, &self.message);
        }
        if let Some(out) = self.output.as_deref() {
            let changed = self.display.show(ui, scene, camera, out, scale, unit);
            self.refresh |= changed;
            return changed;
        }
        false
    }
    /// Offscreen checks use the same snapshots, worker, cache and marker upload as the inspector.
    #[cfg(any(test, not(feature = "packaged-desktop")))]
    pub fn check(
        &mut self,
        scene: &Scene,
        other: Option<&Scene>,
        renderer: &Renderer,
        ctx: &egui::Context,
        mode: &str,
        output: &std::path::Path,
    ) -> super::Result<()> {
        self.bind_model(scene);
        self.mode = match mode {
            "health" => Mode::Health,
            "thickness" | "local-thickness" => Mode::Thickness,
            "clearance" => Mode::Clearance,
            "deviation" => Mode::Deviation,
            _ => return Err("Unknown analysis mode".into()),
        };
        self.reference = other.map(|_| 1);
        let scale = scene.meters_per_unit.map_or(1., |m| m * 1000.);
        let unit = if scene.meters_per_unit.is_some() {
            "mm"
        } else {
            "units"
        };
        self.clearance = Some(1. / scale);
        let probe = (mode == "local-thickness")
            .then(|| [scene.bounds[1][0], scene.center[1], scene.center[2]].map(f64::from));
        self.request(probe);
        let start = std::time::Instant::now();
        while self.busy() {
            self.tick(
                true,
                scene,
                other.map(|b| (b, b.meters_per_unit)),
                scene.meters_per_unit,
                renderer,
                ctx,
            );
            if start.elapsed().as_secs() > 90 {
                return Err("Analysis exceeded timeout".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        let csv = match self.output.as_deref().ok_or_else(|| self.message.clone())? {
            Output::Health(r) => super::analysis_csv::health(r, scale, unit),
            Output::Clearance(r) => super::analysis_csv::clearance(r, scale, unit),
            Output::Samples(r) => super::analysis_csv::samples(r, scale, unit),
            Output::Local(s) => format!("thickness,{unit}\nvalue,{}\n", s.value * scale),
        };
        println!(
            "analysis_ms={:.2} {}",
            start.elapsed().as_secs_f64() * 1000.,
            csv.lines().take(3).collect::<Vec<_>>().join(" | ")
        );
        std::fs::write(output.with_extension("csv"), csv)?;
        Ok(())
    }
    pub fn overlay(
        &self,
        ctx: &egui::Context,
        scene: &Scene,
        camera: &Camera,
        size: [u32; 2],
        scale: f64,
        unit: &str,
    ) {
        if let Some(out) = &self.output {
            self.display
                .overlay(ctx, scene, camera, size, out, scale, unit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_request_cancels_old_job_and_survives_busy_worker() {
        let mut panel = Panel::default();
        panel.request(None);
        let (tx, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        panel.job = Some(Job {
            stop: stop.clone(),
            rx,
            request: panel.request.take().unwrap(),
        });
        let worker = Worker::acquire().unwrap();
        panel.mode = Mode::Thickness;
        panel.request(Some([1.; 3]));
        assert!(stop.load(Ordering::Relaxed));
        assert!(tx.send(Err("obsolete".into())).is_err());
        assert!(Worker::acquire().is_none());
        assert!(panel.busy());
        drop(worker);
        assert!(Worker::acquire().is_some());
        assert_eq!(panel.request.unwrap().local, Some([1.; 3]));
    }

    #[test]
    fn compact_results_are_bounded_and_reference_changes_are_scoped() {
        let mut panel = Panel::default();
        for mode in [Mode::Thickness, Mode::Deviation] {
            panel.mode = mode;
            for id in 0..20 {
                panel.selected = Some(id);
                panel.request(None);
                let key = panel.request.take().unwrap();
                panel.remember(key, Output::Samples(Default::default()));
            }
        }
        assert_eq!(panel.reports.len(), 2);
        panel.tabs_changed();
        assert!(panel.output.is_none());
        assert_eq!(panel.reports.len(), 1);
        assert_eq!(panel.reports[0].0.mode, Mode::Thickness);
        assert_eq!(panel.reports[0].0.selected, Some(19));
    }
}
