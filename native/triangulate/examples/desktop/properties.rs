//! Measurements of the loaded triangles, not of an underlying CAD solid.
//! Keep the cache in model units: changing display units or density costs no readback.
use super::{
    camera::Camera,
    geometry::{Snapshot, Triangle},
    health::{solid, Solid},
    model::Scene,
    parts,
    theme::palette,
    vec3::{add, cross, length, mul, sub, P},
};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

type Selection = Option<usize>;
type Outcome = Result<Report, String>;

#[derive(Debug)]
struct Report {
    area: f64,
    solid: Result<Solid, &'static str>,
}

fn measure(bodies: impl Iterator<Item = Vec<Triangle>>, stop: &AtomicBool) -> Outcome {
    let (mut area, mut volume) = (0., 0.);
    let mut moment = [0.; 3];
    let mut invalid = None;
    for faces in bodies {
        if stop.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        for &[a, b, c] in &faces {
            let twice = length(cross(sub(b, a), sub(c, a)));
            if !twice.is_finite() {
                return Err("Invalid mesh coordinates".into());
            }
            if twice == 0. {
                invalid = Some("Degenerate triangles.");
            }
            area += twice * 0.5;
        }
        if invalid.is_none() {
            match solid(&faces, stop) {
                Ok(s) => {
                    volume += s.volume;
                    moment = add(moment, mul(s.centroid, s.volume));
                }
                Err(reason) => invalid = Some(reason),
            }
        }
    }
    if stop.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    if !area.is_finite() || !volume.is_finite() {
        return Err("Mesh exceeds numeric range".into());
    }
    let solid = match invalid {
        Some(reason) => Err(reason),
        None if volume > 0. => Ok(Solid {
            volume,
            centroid: mul(moment, 1. / volume),
        }),
        None => Err("No enclosed volume."),
    };
    Ok(Report { area, solid })
}

struct Job {
    key: Selection,
    receive: mpsc::Receiver<Outcome>,
    stop: Arc<AtomicBool>,
    offsets: BTreeMap<usize, [f32; 3]>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Job {
    fn start(
        scene: &Scene,
        key: Selection,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, String> {
        let snapshot = Snapshot::capture(scene, key)?;
        let offsets = snapshot.offsets();
        let (device, queue) = (device.clone(), queue.clone());
        let (send, receive) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        std::thread::Builder::new()
            .name("VTX properties".into())
            .spawn(move || {
                let result = snapshot.read(&device, &queue, &cancel).and_then(|bodies| {
                    measure(bodies.into_iter().map(|body| body.triangles), &cancel)
                });
                let _ = send.send(result);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            key,
            receive,
            stop,
            offsets,
        })
    }
}

#[derive(Default)]
pub struct Properties {
    model: Option<wgpu::Buffer>,
    requested: Option<Selection>,
    job: Option<Job>,
    cache: BTreeMap<Selection, Outcome>,
    draw_bounds: bool,
    material: usize,
    custom: Option<f64>,
}

const MATERIALS: &[(&str, f64)] = &[
    ("Steel", 7.85),
    ("Aluminum", 2.70),
    ("Copper", 8.96),
    ("PLA", 1.24),
];

fn number(x: f64) -> String {
    if !x.is_finite() {
        "—".into()
    } else if x == 0. {
        "0".into()
    } else if !(0.001..100_000.).contains(&x.abs()) {
        format!("{x:.3e}")
    } else {
        let digits = (4. - x.abs().log10().floor()) as usize;
        let text = format!("{x:.digits$}");
        if digits == 0 {
            text
        } else {
            text.trim_end_matches('0').trim_end_matches('.').into()
        }
    }
}

fn grams(volume: f64, meters_per_unit: f64, density: f64) -> f64 {
    volume * (100. * meters_per_unit).powi(3) * density
}

fn target(key: Selection) -> String {
    key.map_or_else(|| "Whole model".into(), |id| format!("Part {}", id + 1))
}

impl Properties {
    /// Called after drawing the UI. Completion requests exactly one more frame
    /// so that the panel can show the result; idle frames never schedule work.
    pub fn tick(&mut self, scene: &Scene, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        if self.model.is_none() {
            return false;
        }
        if self.model.as_ref() != scene.parts.first().map(|p| &p.positions) {
            self.model = None;
            self.cache.clear();
            self.job = None;
            self.requested = None;
            return false;
        }
        if let Some(key) = self.requested.take() {
            match Job::start(scene, key, device, queue) {
                Ok(job) => self.job = Some(job),
                Err(e) => {
                    self.cache.insert(key, Err(e));
                }
            }
            return true;
        }
        let Some(job) = &self.job else { return false };
        // Instance buffers are live. Discard a read spanning a change of layout.
        let moved = scene.explosion.as_ref().is_some_and(|e| {
            job.offsets
                .iter()
                .any(|(&id, &shift)| e.applied_offset(id) != shift)
        });
        let result = if moved {
            Err("Explode changed. Calculate again when stationary.".into())
        } else {
            match job.receive.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(_) => Err("Properties worker stopped.".into()),
            }
        };
        self.cache.insert(job.key, result);
        self.job = None;
        true
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        scene: &Scene,
        camera: &Camera,
        units: Option<f64>,
        inches: bool,
    ) {
        let model = scene.parts.first().map(|p| &p.positions);
        if self.model.as_ref() != model {
            self.model = model.cloned();
            self.cache.clear();
            self.job = None;
            self.requested = None;
        }
        if scene.raster_size.is_some() {
            ui.weak("Saved images have no model geometry.");
            return;
        }
        let key = scene.parts_review.state().selected();
        let colors = palette(ui.ctx());
        let meters = scene
            .meters_per_unit
            .or(units)
            .filter(|m| m.is_finite() && *m > 0.);
        let (scale, unit) = match meters {
            Some(m) if inches => (m / 0.0254, "in"),
            Some(m) => (m * 1000., "mm"),
            None => (1., "u"),
        };
        let values = |p: P| p.map(|v| number(v * scale)).join(" × ");
        ui.strong(target(key));
        if let Some(label) = key.and_then(|id| scene.parts_review.labels.get(&id)) {
            ui.add(egui::Label::new(label).truncate())
                .on_hover_text(label);
        }
        let assembled = match key {
            Some(id) => parts::component_bounds(
                scene,
                id,
                &Camera {
                    explode: 0.,
                    ..camera.clone()
                },
            ),
            None => Some(scene.bounds),
        };
        if let Some([lo, hi]) = assembled {
            ui.label(format!("Dimensions · X × Y × Z ({unit})"));
            ui.strong(values(sub(hi.map(f64::from), lo.map(f64::from))));
            ui.checkbox(&mut self.draw_bounds, "Show bounding box");
        }
        if camera.explode != 0. {
            ui.weak("Values use assembled coordinates. The box follows the exploded view.");
        }
        if meters.is_none() {
            ui.colored_label(
                colors.warning,
                "Unknown units (u). Choose source units above to enable mass.",
            );
        }
        ui.separator();
        if scene.triangles == 0 {
            ui.weak("No triangle mesh to measure.");
            return;
        }
        if key.is_none() && scene.explosion.is_some() {
            ui.weak("Sum of all parts, including hidden. Overlaps count twice; no union.");
        }
        if scene.issues != 0 {
            ui.colored_label(
                colors.warning,
                "Import reported issues; geometry may be incomplete.",
            );
        }
        if let Some(job) = &self.job {
            ui.label(format!("Calculating · {}…", target(job.key)));
        } else if ui.button("Calculate").clicked() {
            self.requested = Some(key);
        }
        ui.weak("Mesh estimates only. Self-intersections are not tested.");
        let report = match self.cache.get(&key) {
            Some(Ok(report)) => report,
            Some(Err(error)) => {
                ui.colored_label(colors.warning, error);
                return;
            }
            None => return,
        };
        ui.label(format!(
            "Surface area   {} {unit}²",
            number(report.area * scale.powi(2))
        ));
        let solid = match &report.solid {
            Ok(s) => s,
            Err(reason) => {
                ui.colored_label(colors.warning, *reason);
                ui.weak("Volume, centroid and mass unavailable.");
                return;
            }
        };
        ui.label(format!(
            "Volume   {} {unit}³",
            number(solid.volume * scale.powi(3))
        ));
        ui.label(format!("Centroid · X, Y, Z ({unit})"));
        ui.label(solid.centroid.map(|v| number(v * scale)).join(", "));
        let Some(meters) = meters else { return };
        ui.separator();
        let volume = solid.volume;
        ui.label("Uniform density · g/cm³");
        let mut density = 0.;
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("properties-material")
                .selected_text(MATERIALS.get(self.material).map_or("Custom", |m| m.0))
                .show_ui(ui, |ui| {
                    for (i, &(name, _)) in MATERIALS.iter().enumerate() {
                        ui.selectable_value(&mut self.material, i, name);
                    }
                    ui.selectable_value(&mut self.material, MATERIALS.len(), "Custom");
                });
            if let Some(&(_, preset)) = MATERIALS.get(self.material) {
                density = preset;
                ui.label(format!("{preset:.2}"));
            } else {
                let custom = self.custom.get_or_insert(1.);
                ui.add(
                    egui::DragValue::new(custom)
                        .speed(0.01)
                        .range(0.000001..=1000.)
                        .max_decimals(6),
                );
                density = *custom;
            }
        });
        let mass = grams(volume, meters, density);
        let (mass, suffix) = if mass >= 1000. {
            (mass / 1000., "kg")
        } else {
            (mass, "g")
        };
        ui.strong(format!("Estimated mass   {} {suffix}", number(mass)));
    }

    pub fn overlay(&self, ctx: &egui::Context, scene: &Scene, camera: &Camera, size: [u32; 2]) {
        if !self.draw_bounds || scene.raster_size.is_some() || size.contains(&0) {
            return;
        }
        let bounds = match scene.parts_review.state().selected() {
            Some(id) => match parts::component_bounds(scene, id, camera) {
                Some(b) => b,
                None => return,
            },
            None => scene.exploded_bounds(camera.explode, camera.legacy_explode),
        };
        let scale = ctx.pixels_per_point();
        let corners: [_; 8] = std::array::from_fn(|i| {
            let point = [0, 1, 2].map(|a| bounds[(i >> a) & 1][a]);
            camera
                .project(point, scene, size)
                .map(|[x, y]| egui::pos2(x / scale, y / scale))
        });
        let painter = ctx
            .layer_painter(egui::LayerId::background())
            .with_clip_rect(ctx.available_rect());
        let colors = palette(ctx);
        for i in 0..8 {
            for bit in [1, 2, 4] {
                if i & bit == 0 {
                    if let (Some(a), Some(b)) = (corners[i], corners[i | bit]) {
                        painter.line_segment([a, b], egui::Stroke::new(3., colors.panel));
                        painter.line_segment([a, b], egui::Stroke::new(1.5, colors.accent));
                    }
                }
            }
        }
    }
}

/// Headless only: exercise the same snapshot, GPU decoding and validation as Calculate.
pub fn check(
    panel: &mut Properties,
    scene: &Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> super::Result<()> {
    let key = scene.parts_review.state().selected();
    panel.model = scene.parts.first().map(|part| part.positions.clone());
    panel.requested = Some(key);
    panel.draw_bounds = true;
    let start = std::time::Instant::now();
    while panel.tick(scene, device, queue) {
        if start.elapsed().as_secs() > 30 {
            return Err("Properties timed out".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    let report = panel
        .cache
        .get(&key)
        .ok_or("No properties result")?
        .as_ref()
        .map_err(|s| s.clone())?;
    let bounds = key
        .and_then(|id| parts::component_bounds(scene, id, &Camera::default()))
        .unwrap_or(scene.bounds);
    let dimensions = sub(bounds[1].map(f64::from), bounds[0].map(f64::from));
    println!(
        "Properties: {} dimensions={dimensions:?} area={} meters_per_unit={:?}",
        target(key),
        report.area,
        scene.meters_per_unit
    );
    match &report.solid {
        Ok(s) => {
            println!(
                "volume={} centroid={:?} (model units)",
                s.volume, s.centroid
            );
            if let Some(meters) = scene.meters_per_unit {
                println!("mass_g={} at 1 g/cm³", grams(s.volume, meters, 1.));
            }
        }
        Err(reason) => println!("volume/centroid/mass unavailable: {reason}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tetra() -> Vec<Triangle> {
        let (a, b, c, d) = ([0.; 3], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]);
        vec![[a, c, b], [a, b, d], [a, d, c], [b, c, d]]
    }

    fn report(parts: Vec<Vec<Triangle>>) -> Report {
        measure(parts.into_iter(), &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn tetrahedron_and_reversed_translated_component_are_additive() {
        let mut other = tetra();
        for t in &mut other {
            t.swap(1, 2);
            *t = t.map(|p| add(p, [1e9, 2., 4.]));
        }
        let r = report(vec![tetra(), other]);
        let s = r.solid.unwrap();
        assert!((r.area - (3. + 3_f64.sqrt())).abs() < 1e-12);
        assert!((s.volume - 1. / 3.).abs() < 1e-12);
        assert!(length(sub(s.centroid, [500000000.25, 1.25, 2.25])) < 1e-6);
        assert_eq!(
            report(vec![tetra(), tetra()]).solid.unwrap().volume,
            s.volume
        );
    }

    #[test]
    fn mass_uses_cubic_model_units() {
        assert!((grams(1000., 0.001, 7.85) - 7.85).abs() < 1e-12);
        assert!((grams(1., 0.0254, 1.) - 16.387064).abs() < 1e-12);
    }

    #[test]
    fn openings_even_with_nonzero_signed_volume_suppress_solid_properties() {
        let mut open = tetra();
        open.remove(0);
        let r = report(vec![tetra(), open]);
        assert!(r.area > 0. && r.solid.is_err());
        let mut crack = tetra();
        crack[0][0][0] = 1e-12;
        assert!(report(vec![crack]).solid.is_err());
    }

    #[test]
    fn reject_bad_winding_duplicates_pinches_and_degenerate_faces() {
        let mut flipped = tetra();
        flipped[0].swap(0, 1);
        let mut duplicate = tetra();
        duplicate.push(duplicate[0]);
        let mut pinch = tetra();
        pinch.extend(
            tetra()
                .into_iter()
                .map(|[a, b, c]| [a, c, b].map(|p| mul(p, -1.))),
        );
        let mut degenerate = tetra();
        degenerate.push([[0.; 3]; 3]);
        let mut flat = tetra();
        for p in flat.iter_mut().flatten() {
            if p[2] == 1. {
                *p = [1., 1., 0.];
            }
        }
        for bad in [flipped, duplicate, pinch, degenerate, flat] {
            assert!(report(vec![bad]).solid.is_err());
        }
    }
}
