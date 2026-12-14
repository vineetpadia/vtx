//! Presentation only. A Display belongs to one immutable, assembled study result.
use super::{
    analysis::Output,
    analysis_csv as csv,
    camera::Camera,
    clearance, health,
    heatmap::Marker,
    model::Scene,
    sampling::{self, Direction, Sample},
    theme,
    vec3::P,
};
use egui::{pos2, vec2, Button, Color32, DragValue, Rect, RichText, Stroke, Ui};

#[derive(Default)]
pub struct Display {
    category: usize,
    example: usize,
    flagged: bool,
    pair: usize,
    hide_map: bool,
    hide_forward: bool,
    hide_reverse: bool,
    limit: Option<f64>, // world units, even if the sidebar changes units
    violations: usize,
    export: Option<Result<String, String>>,
}

fn number(x: f64) -> String {
    if x == 0. {
        return "0".into();
    }
    if !(0.001..1e6).contains(&x.abs()) {
        return format!("{x:.2e}");
    }
    format!("{x:.4}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn note(ui: &mut Ui, text: impl Into<String>) {
    let muted = theme::palette(ui.ctx()).muted;
    ui.label(RichText::new(text).small().color(muted));
}

fn browse(ui: &mut Ui, label: &str, index: &mut usize, count: usize) -> bool {
    if count == 0 {
        return false;
    }
    let old = *index;
    let mut n = (old + 1).min(count);
    ui.horizontal(|ui| {
        ui.label(label);
        if ui.add_enabled(n > 1, Button::new("<")).clicked() {
            n -= 1;
        }
        ui.add_enabled(count > 1, DragValue::new(&mut n).range(1..=count));
        ui.label(format!("/ {count}"));
        if ui.add_enabled(n < count, Button::new(">")).clicked() {
            n += 1;
        }
    });
    *index = n - 1;
    old != *index
}

fn zoom(ui: &mut Ui, scene: &Scene, camera: &mut Camera, line: [P; 2], enabled: bool) -> bool {
    if !ui
        .add_enabled(enabled, Button::new("Zoom to location"))
        .clicked()
    {
        return false;
    }
    let [a, b] = line.map(|p| p.map(|v| v as f32));
    let pad = scene.diameter * 0.025;
    let screen = ui.ctx().screen_rect();
    camera.fit_bounds(
        scene,
        [
            [0, 1, 2].map(|i| a[i].min(b[i]) - pad),
            [0, 1, 2].map(|i| a[i].max(b[i]) + pad),
        ],
        screen.width() / screen.height(),
    );
    true
}

// Reverse samples originate on the reference, which isn't drawn in this view.
fn active(s: &Sample) -> (P, Option<usize>) {
    if s.direction == Direction::FromReference {
        (s.other, s.other_component)
    } else {
        (s.point, s.component)
    }
}

fn violation(s: &Sample, limit: f64) -> bool {
    if s.direction == Direction::Thickness {
        s.value < limit
    } else {
        s.value > limit
    }
}

const COOL: [u8; 3] = [35, 144, 223];
const HOT: [u8; 3] = [235, 72, 45];

fn ramp(t: f64) -> [u8; 3] {
    let mid = [252, 203, 72];
    let (a, b, k) = if t < 0.5 {
        (COOL, mid, 2. * t)
    } else {
        (mid, HOT, 2. * t - 1.)
    };
    [0, 1, 2].map(|i| (a[i] as f64 * (1. - k) + b[i] as f64 * k).round() as u8)
}

#[derive(Clone, Copy)]
struct Range {
    min: f64,
    max: f64,
    thickness: bool,
}

impl Range {
    fn from_report(r: &sampling::Report) -> Option<Self> {
        let first = r.stats.first()?;
        Some(Self {
            min: r.stats.iter().map(|s| s.min).fold(first.min, f64::min),
            max: r.stats.iter().map(|s| s.max).fold(first.max, f64::max),
            thickness: first.direction == Direction::Thickness,
        })
    }

    fn color(self, value: f64) -> [u8; 3] {
        if self.max == self.min {
            return COOL;
        }
        let t = ((value - self.min) / (self.max - self.min)).clamp(0., 1.);
        ramp(if self.thickness { 1. - t } else { t })
    }

    fn legend(self, ui: &mut Ui, scale: f64, unit: &str, limit: bool) {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.), egui::Sense::hover());
        for i in 0..48 {
            let left = bar.left() + bar.width() * i as f32 / 48.;
            let [r, g, b] = if limit {
                if i < 24 {
                    COOL
                } else {
                    HOT
                }
            } else {
                self.color(self.min + (self.max - self.min) * i as f64 / 47.)
            };
            ui.painter().rect_filled(
                Rect::from_min_size(
                    pos2(left, bar.top()),
                    vec2(bar.width() / 48. + 0.5, bar.height()),
                ),
                0.,
                Color32::from_rgb(r, g, b),
            );
        }
        let (low, high) = if limit {
            (
                "Meets limit".into(),
                if self.thickness {
                    "Below minimum"
                } else {
                    "Above maximum"
                }
                .into(),
            )
        } else {
            (
                number(self.min * scale),
                format!("{} {unit}", number(self.max * scale)),
            )
        };
        ui.horizontal(|ui| {
            note(ui, low);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                note(ui, high)
            });
        });
    }
}

impl Display {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        scene: &Scene,
        camera: &mut Camera,
        output: &Output,
        scale: f64,
        unit: &str,
    ) -> bool {
        ui.separator();
        let changed = match output {
            Output::Health(r) => self.health(ui, scene, camera, r),
            Output::Clearance(r) => self.clearance(ui, scene, camera, r, scale, unit),
            Output::Samples(r) => self.samples(ui, r, scale, unit),
            Output::Local(s) => {
                ui.strong(format!(
                    "Local thickness   {} {unit}",
                    number(s.value * scale)
                ));
                let [x, y, z] = s.point.map(|v| number(v * scale));
                ui.label(format!("At  ({x}, {y}, {z}) {unit}"));
                note(
                    ui,
                    format!(
                        "Body {} · Face {} · Normal chord, not a minimum.",
                        s.body + 1,
                        s.triangle + 1
                    ),
                );
                let visible = s
                    .component
                    .is_none_or(|id| scene.parts_review.state().visible(id));
                if !visible {
                    note(ui, "The measured part is hidden.");
                }
                zoom(ui, scene, camera, [s.point, s.other], visible)
            }
        };
        ui.separator();
        if ui.button("Export CSV…").clicked() {
            let (name, text) = match output {
                Output::Health(r) => ("mesh-health.csv", csv::health(r, scale, unit)),
                Output::Clearance(r) => ("clearance.csv", csv::clearance(r, scale, unit)),
                Output::Samples(r) => ("samples.csv", csv::samples(r, scale, unit)),
                Output::Local(s) => (
                    "local-thickness.csv",
                    csv::samples(
                        &sampling::Report {
                            samples: vec![*s],
                            ..Default::default()
                        },
                        scale,
                        unit,
                    ),
                ),
            };
            self.export = Some(csv::save(name, text));
        }
        match &self.export {
            Some(Ok(msg)) => note(ui, msg.as_str()),
            Some(Err(msg)) => {
                ui.colored_label(theme::palette(ui.ctx()).warning, msg.as_str());
            }
            None => {}
        }
        changed
    }

    fn health(
        &mut self,
        ui: &mut Ui,
        scene: &Scene,
        camera: &mut Camera,
        r: &health::Report,
    ) -> bool {
        let c = r.counts;
        ui.strong(format!("{} bodies · {} shells", c.bodies, c.shells));
        note(
            ui,
            format!(
                "{} triangles · Exact mesh topology. No solid or manifold certification.",
                c.triangles
            ),
        );
        if let Some(complete) = r.crossings_complete {
            note(
                ui,
                "Self-crossings: a subset of transverse intersections within each body. \
                 Skips pairs with shared vertices, mere contact and coplanar overlaps.",
            );
            if !complete {
                ui.colored_label(
                    theme::palette(ui.ctx()).warning,
                    "Self-crossing search incomplete (work limit). Crossing count is a lower bound.",
                );
            }
        } else {
            note(ui, "Self-crossings not checked.");
        }
        if !r.isolation_complete {
            ui.colored_label(
                theme::palette(ui.ctx()).warning,
                "Bounds isolation check incomplete.",
            );
        }
        if r.issues.is_empty() {
            ui.label("No mesh issues found in completed checks.");
            return false;
        }
        let mut changed = false;
        for (i, issue) in r.issues.iter().enumerate() {
            let row = Button::selectable(
                self.category == i,
                format!("{}   {}", issue.count, issue.name),
            )
            .wrap();
            if ui.add(row).clicked() && self.category != i {
                self.category = i;
                self.example = 0;
                changed = true;
            }
        }
        let issue = &r.issues[self.category];
        changed |= browse(ui, "Example", &mut self.example, issue.lines.len());
        if let Some(&line) = issue.lines.get(self.example) {
            changed |= zoom(ui, scene, camera, line, true);
        }
        note(ui,"Up to 32 locations per category. Guides show through geometry, including hidden parts.");
        changed
    }

    fn selected(&self, r: &clearance::Report) -> clearance::Pair {
        if self.flagged {
            r.pairs.get(self.pair).copied().unwrap_or(r.nearest)
        } else {
            r.nearest
        }
    }

    fn clearance(
        &mut self,
        ui: &mut Ui,
        scene: &Scene,
        camera: &mut Camera,
        r: &clearance::Report,
        scale: f64,
        unit: &str,
    ) -> bool {
        ui.strong(format!(
            "Nearest gap   {} {unit}",
            number(r.nearest.distance * scale)
        ));
        ui.label(format!("{} flagged · {} pairs tested", r.flagged, r.tested));
        ui.label(format!(
            "{} at or below {} {unit}",
            r.within,
            number(r.threshold * scale)
        ));
        note(
            ui,
            format!(
                "{} contacts · {} crossings\n{} possible enclosures",
                r.contacts, r.crossings, r.possible_enclosures
            ),
        );
        let mut changed = false;
        ui.horizontal(|ui| {
            changed |= ui
                .selectable_value(&mut self.flagged, false, "Nearest")
                .changed();
            ui.add_enabled_ui(!r.pairs.is_empty(), |ui| {
                changed |= ui
                    .selectable_value(&mut self.flagged, true, "Flagged")
                    .changed();
            });
        });
        if r.truncated {
            note(
                ui,
                format!("Only the closest {} flagged pairs retained.", r.pairs.len()),
            );
        }
        if self.flagged {
            changed |= browse(ui, "Pair", &mut self.pair, r.pairs.len());
        }
        let p = self.selected(r);
        let review = &scene.parts_review;
        for id in [p.a, p.b] {
            let name = review.labels.get(&id).map(String::as_str).unwrap_or("Part");
            let text = format!("#{}  {name}", id + 1);
            ui.add(egui::Label::new(&text).truncate())
                .on_hover_text(text);
        }
        ui.strong(format!(
            "{} {unit} · {}",
            number(p.distance * scale),
            p.status.label()
        ));
        let visible = review.state().visible(p.a) && review.state().visible(p.b);
        if !visible {
            note(ui, "Show both parts to see the witness.");
        }
        let can_isolate = scene
            .explosion
            .as_ref()
            .is_some_and(|e| e.contains(p.a) && e.contains(p.b));
        let hidden = review.state().has_hidden();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can_isolate, Button::new("Isolate pair"))
                .clicked()
            {
                let hide: Vec<_> = scene
                    .explosion
                    .iter()
                    .flat_map(|e| e.component_ids())
                    .filter(|&id| id != p.a && id != p.b)
                    .collect();
                changed |= review.restore_hidden(scene, &hide);
            }
            if ui.add_enabled(hidden, Button::new("Show all")).clicked() {
                changed |= review.restore_hidden(scene, &[]);
            }
        });
        changed |= zoom(ui, scene, camera, [p.p, p.q], visible);
        note(ui,"Surface gap, not penetration depth. Enclosure is approximate. Witnesses show through geometry.");
        changed
    }

    fn samples(&mut self, ui: &mut Ui, r: &sampling::Report, scale: f64, unit: &str) -> bool {
        let Some(range) = Range::from_report(r) else {
            note(ui, "No samples.");
            return false;
        };
        for s in &r.stats {
            let n = |v: f64| number(v * scale);
            ui.strong(s.direction.label());
            ui.label(format!("Min {} · Max {} {unit}", n(s.min), n(s.max)));
            ui.label(format!(
                "Mean {} · RMS {} · P95 {}",
                n(s.mean),
                n(s.rms),
                n(s.p95)
            ));
            note(
                ui,
                format!(
                    "{} samples · {} skipped · {} bodies omitted",
                    s.count, s.skipped, s.omitted_bodies
                ),
            );
        }
        if r.rejected_bodies > 0 {
            ui.colored_label(
                theme::palette(ui.ctx()).warning,
                format!("{} bodies failed shell checks.", r.rejected_bodies),
            );
        }
        note(
            ui,
            if range.thickness {
                "Normal chords only. Thin regions may be missed."
            } else {
                "Unsigned surface distances. Sampling can miss local peaks."
            },
        );
        ui.separator();
        let old = self.limit;
        let mut enabled = old.is_some();
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut enabled,
                if range.thickness {
                    "Minimum"
                } else {
                    "Maximum"
                },
            );
            let mut value = old.unwrap_or(range.min * 0.5 + range.max * 0.5) * scale;
            let speed = ((range.max * scale) * 0.005).max(1e-8);
            let edit = ui.add_enabled(
                enabled,
                DragValue::new(&mut value)
                    .speed(speed)
                    .range(0.0..=f64::MAX)
                    .max_decimals(10)
                    .suffix(format!(" {unit}")),
            );
            if !enabled {
                self.limit = None;
            } else if old.is_none() || edit.changed() {
                let world = value / scale;
                if world.is_finite() {
                    self.limit = Some(world);
                }
            }
        });
        if let Some(limit) = self.limit {
            if old != self.limit {
                self.violations = r.samples.iter().filter(|s| violation(s, limit)).count();
            }
            note(
                ui,
                format!(
                    "{} of {} samples outside limit",
                    self.violations,
                    r.samples.len()
                ),
            );
        }
        let mut changed = old != self.limit;
        changed |= toggle(ui, &mut self.hide_map, "Show sample map");
        if !range.thickness {
            ui.add_enabled_ui(!self.hide_map, |ui| {
                changed |= toggle(ui, &mut self.hide_forward, "Current to reference");
                changed |= toggle(ui, &mut self.hide_reverse, "Reference to current");
            });
        }
        if !self.hide_map && self.hide_forward && self.hide_reverse {
            note(ui, "Select a direction to show samples.");
        } else if !self.hide_map {
            range.legend(ui, scale, unit, self.limit.is_some());
            if !range.thickness && !self.hide_reverse {
                note(
                    ui,
                    "Reference dots mark nearest points on the current mesh.",
                );
            }
        }
        note(ui,"Statistics and CSV include all samples, regardless of map filters. Limits affect colors only.");
        changed
    }

    pub fn markers(&self, output: &Output, scene: &Scene) -> Vec<Marker> {
        let Output::Samples(r) = output else {
            return Vec::new();
        };
        if self.hide_map {
            return Vec::new();
        }
        let Some(range) = Range::from_report(r) else {
            return Vec::new();
        };
        let state = scene.parts_review.state();
        r.samples
            .iter()
            .filter_map(|s| {
                if (self.hide_forward && s.direction == Direction::ToReference)
                    || (self.hide_reverse && s.direction == Direction::FromReference)
                {
                    return None;
                }
                let (point, component) = active(s);
                if component.is_some_and(|id| !state.visible(id)) {
                    return None;
                }
                let color = match self.limit {
                    Some(limit) if violation(s, limit) => HOT,
                    Some(_) => COOL,
                    None => range.color(s.value),
                };
                Some(Marker {
                    point: point.map(|v| v as f32),
                    color,
                })
            })
            .take(4096)
            .collect()
    }

    pub fn overlay(
        &self,
        ctx: &egui::Context,
        scene: &Scene,
        camera: &Camera,
        size: [u32; 2],
        output: &Output,
        scale: f64,
        unit: &str,
    ) {
        if size.contains(&0) || camera.explode != 0. {
            return;
        }
        let state = scene.parts_review.state();
        let (line, value) = match output {
            Output::Health(r) => {
                let Some(&line) = r
                    .issues
                    .get(self.category)
                    .and_then(|i| i.lines.get(self.example))
                else {
                    return;
                };
                (line, None)
            }
            Output::Clearance(r) => {
                let p = self.selected(r);
                if !state.visible(p.a) || !state.visible(p.b) {
                    return;
                }
                ([p.p, p.q], Some(p.distance))
            }
            Output::Local(s) => {
                if s.component.is_some_and(|id| !state.visible(id)) {
                    return;
                }
                ([s.point, s.other], Some(s.value))
            }
            Output::Samples(_) => return,
        };
        if line.iter().any(|&p| camera.clipped(p)) {
            return;
        }
        let ppp = ctx.pixels_per_point();
        let [Some(a), Some(b)] = line.map(|p| {
            camera
                .project(p.map(|v| v as f32), scene, size)
                .map(|[x, y]| pos2(x / ppp, y / ppp))
        }) else {
            return;
        };
        if !a.is_finite() || !b.is_finite() {
            return;
        }
        let view = ctx.available_rect().shrink(4.);
        let painter = ctx
            .layer_painter(egui::LayerId::background())
            .with_clip_rect(view);
        let colors = theme::palette(ctx);
        let color = if value.is_some() {
            colors.accent
        } else {
            colors.warning
        };
        for stroke in [Stroke::new(5., colors.panel), Stroke::new(2., color)] {
            painter.line_segment([a, b], stroke);
            painter.circle_stroke(a, 5., stroke);
            if a.distance(b) > 10. {
                painter.circle_stroke(b, 4., stroke);
            }
        }
        painter.circle_filled(a, 2., color);
        if let Some(v) = value {
            let text = painter.layout_no_wrap(
                format!("{} {unit}", number(v * scale)),
                egui::FontId::proportional(12.),
                colors.ink,
            );
            let mid = a.lerp(b, 0.5);
            let normal = if a.distance(b) > 1. {
                (b - a).normalized().rot90()
            } else {
                vec2(0., -1.)
            };
            let extent = text.size() + vec2(12., 6.);
            let offset = normal * (12. + normal.abs().dot(extent) * 0.5);
            for center in [mid + offset, mid - offset] {
                let rect = Rect::from_center_size(center, extent);
                if view.contains_rect(rect) {
                    painter.rect_filled(rect, 3., colors.panel);
                    painter.rect_stroke(rect, 3., Stroke::new(1., color), egui::StrokeKind::Inside);
                    painter.galley(rect.min + vec2(6., 3.), text, colors.ink);
                    break;
                }
            }
        }
    }
}

fn toggle(ui: &mut Ui, hidden: &mut bool, label: &str) -> bool {
    let mut shown = !*hidden;
    let changed = ui.checkbox(&mut shown, label).changed();
    *hidden = !shown;
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_samples_use_active_witness_and_inclusive_limit() {
        let mut s = Sample {
            direction: Direction::FromReference,
            point: [0.; 3],
            other: [1.; 3],
            value: 1.,
            body: 0,
            component: Some(7),
            triangle: 0,
            other_body: 0,
            other_component: Some(3),
            other_triangle: 0,
        };
        assert_eq!(active(&s), (s.other, Some(3)));
        assert!(!violation(&s, 1.));
        assert!(violation(&s, 0.5));
        s.direction = Direction::Thickness;
        assert_eq!(active(&s), (s.point, Some(7)));
        assert!(!violation(&s, 1.));
        assert!(violation(&s, 2.));
    }

    #[test]
    fn heat_is_inverted_for_thickness_and_constant_ranges_are_stable() {
        let mut range = Range {
            min: 1.,
            max: 3.,
            thickness: false,
        };
        assert_eq!(range.color(3.), HOT);
        range.thickness = true;
        assert_eq!(range.color(1.), HOT);
        assert_eq!(range.color(3.), COOL);
        range.max = range.min;
        assert_eq!(range.color(1.), COOL);
    }
}
