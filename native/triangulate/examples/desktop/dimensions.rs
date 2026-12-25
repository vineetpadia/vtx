//! Newest first. Only pinned rows travel with the review.
use super::{camera::Camera, model::Scene, symbols::Icon, theme};
use egui::{pos2, vec2, Rect, Stroke};
use serde::{Deserialize, Serialize};

const MAX_ROWS: usize = 32;
const MAX_PINS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Length(f64),
    Angle(f64),
}

impl Value {
    pub fn display(self, scale: f64, suffix: &str) -> String {
        match self {
            Self::Length(v) => format!("{:.3} {suffix}", v * scale).trim_end().to_owned(),
            Self::Angle(v) => format!("{v:.2}°"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pin {
    label: String,
    value: Value,
    endpoints: Option<[[f32; 3]; 2]>,
    explode: f32,
    legacy_explode: bool,
}

impl Pin {
    fn valid(&self) -> bool {
        let valid_value = match self.value {
            Value::Length(v) => (0.0..=f64::from(f32::MAX)).contains(&v),
            Value::Angle(v) => (0.0..=360.0).contains(&v),
        };
        valid_value
            && (0.0..=1.0).contains(&self.explode)
            && self.label.len() <= 96
            && !self.label.trim().is_empty()
            && !self.label.chars().any(char::is_control)
            && self
                .endpoints
                .iter()
                .flatten()
                .flatten()
                .all(|x| x.is_finite())
    }

    // Anchors have no component IDs. Don't imply a different assembly layout
    // or a partially sectioned span still represents the original measurement.
    fn visible(&self, camera: &Camera) -> Option<[[f32; 3]; 2]> {
        let ends = self.endpoints?;
        ((self.explode - camera.explode).abs() < 1e-5
            && (self.explode == 0. || self.legacy_explode == camera.legacy_explode)
            && !ends.iter().any(|p| camera.clipped(p.map(f64::from))))
        .then_some(ends)
    }
}

struct Row {
    pin: Pin,
    pinned: bool,
}

#[derive(Default)]
pub struct History {
    rows: Vec<Row>,
    current: bool, // the first row, if still active
}

impl History {
    pub fn record(
        &mut self,
        label: &str,
        value: Value,
        endpoints: Option<[[f32; 3]; 2]>,
        camera: &Camera,
    ) {
        self.clear_current();
        let pin = Pin {
            label: label.trim().into(),
            value,
            endpoints,
            explode: camera.explode,
            legacy_explode: camera.explode != 0. && camera.legacy_explode,
        };
        if !pin.valid() {
            return;
        }
        let pinned = if let Some(i) = self.rows.iter().position(|r| r.pin == pin) {
            self.rows.remove(i).pinned
        } else {
            false
        };
        self.rows.insert(0, Row { pin, pinned });
        if self.rows.len() > MAX_ROWS {
            // MAX_PINS < MAX_ROWS, so there's always an unpinned victim.
            let oldest = self.rows.iter().rposition(|r| !r.pinned).unwrap();
            self.rows.remove(oldest);
        }
        self.current = true;
    }

    pub fn clear_current(&mut self) {
        self.current = false;
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Keep the measurement just recorded on the model. False at the limit.
    pub fn pin_latest(&mut self) -> bool {
        if self.rows.iter().filter(|row| row.pinned).count() >= MAX_PINS {
            return false;
        }
        self.rows.first_mut().is_some_and(|row| {
            row.pinned = true;
            true
        })
    }

    pub fn has_pins(&self) -> bool {
        self.rows.iter().any(|row| row.pinned)
    }

    pub fn pins(&self) -> Vec<Pin> {
        self.rows
            .iter()
            .filter(|r| r.pinned)
            .map(|r| r.pin.clone())
            .collect()
    }

    pub fn report_pins(
        &self,
        camera: &Camera,
        scale: f64,
        suffix: &str,
    ) -> Vec<(String, Option<[[f32; 3]; 2]>)> {
        self.rows
            .iter()
            .filter(|row| row.pinned)
            .map(|row| {
                let pin = &row.pin;
                (
                    format!("{}: {}", pin.label, pin.value.display(scale, suffix)),
                    pin.visible(camera),
                )
            })
            .collect()
    }

    pub fn pins_match(&self, pins: &[Pin]) -> bool {
        let mut pinned = self.rows.iter().filter(|r| r.pinned);
        pinned.clone().count() == pins.len() && pinned.all(|row| pins.contains(&row.pin))
    }

    pub fn restore_pin_state(&mut self, pins: &[Pin]) {
        let current = self
            .current
            .then(|| self.rows.first().map(|r| r.pin.clone()))
            .flatten();
        for row in &mut self.rows {
            row.pinned = pins.contains(&row.pin);
        }
        for pin in pins {
            if !self.rows.iter().any(|r| r.pin == *pin) {
                self.rows.push(Row {
                    pin: pin.clone(),
                    pinned: true,
                });
            }
        }
        while self.rows.len() > MAX_ROWS {
            if let Some(i) = self.rows.iter().rposition(|r| !r.pinned) {
                self.rows.remove(i);
            } else {
                break;
            }
        }
        self.current = current.is_some_and(|p| self.rows.first().is_some_and(|r| r.pin == p));
    }

    pub fn restore(&mut self, pins: Vec<Pin>) {
        *self = Self::default();
        for pin in pins {
            if pin.valid() && !self.rows.iter().any(|r| r.pin == pin) {
                self.rows.push(Row { pin, pinned: true });
                if self.rows.len() == MAX_PINS {
                    break;
                }
            }
        }
    }

    /// Returns true only for edits to the pins saved with the review.
    pub fn show(&mut self, ui: &mut egui::Ui, scale: f64, suffix: &str) -> bool {
        if self.rows.is_empty() {
            return false;
        }
        let mut pins_changed = false;
        let colors = theme::palette(ui.ctx());
        let mut count = self.rows.iter().filter(|r| r.pinned).count();
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Saved measurements");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(count < self.rows.len(), |ui| {
                    if Icon::Clear.button(ui, "Clear unpinned measurements") {
                        self.current &= self.rows[0].pinned;
                        self.rows.retain(|r| r.pinned);
                    }
                });
            });
        });
        if count == MAX_PINS {
            ui.weak("Pin limit reached · unpin a row first");
        }
        let mut remove = None;
        egui::ScrollArea::vertical()
            .id_salt("dimension_history")
            .max_height(186.)
            .show(ui, |ui| {
                for (i, row) in self.rows.iter_mut().enumerate() {
                    let pin = &row.pin;
                    let value = pin.value.display(scale, suffix);
                    let text = format!("{}  {}", pin.label, value);
                    let icon = Icon::reading(&pin.label);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.;
                        let hint = if row.pinned {
                            "Unpin measurement"
                        } else {
                            "Pin measurement on the model"
                        };
                        let toggle = ui
                            .add_enabled_ui(row.pinned || count < MAX_PINS, |ui| {
                                Icon::Pin.control(ui, hint, row.pinned, 24.)
                            })
                            .inner;
                        if toggle {
                            row.pinned = !row.pinned;
                            pins_changed = true;
                            if row.pinned {
                                count += 1;
                            } else {
                                count -= 1;
                            }
                        }
                        let color = if row.pinned {
                            colors.second
                        } else {
                            colors.ink
                        };
                        icon.badge(ui, &text, color);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if Icon::Remove.button(ui, "Remove measurement") {
                                remove = Some(i);
                            }
                            if Icon::Copy.button(ui, "Copy measurement") {
                                ui.ctx().copy_text(text.clone());
                            }
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(egui::RichText::new(value).color(color))
                                            .truncate(),
                                    )
                                    .on_hover_text(text);
                                },
                            );
                        });
                    });
                }
            });
        if let Some(i) = remove {
            pins_changed |= self.rows.remove(i).pinned;
            if i == 0 {
                self.clear_current();
            }
        }
        pins_changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn overlay(
        &self,
        ctx: &egui::Context,
        scene: &Scene,
        camera: &Camera,
        size: [u32; 2],
        scale: f64,
        suffix: &str,
        show_current: bool,
    ) {
        if self.rows.is_empty() || size.contains(&0) {
            return;
        }
        let viewport = ctx.available_rect().shrink(4.);
        let painter = ctx
            .layer_painter(egui::LayerId::new(
                egui::Order::Background,
                egui::Id::new("measurement"),
            ))
            .with_clip_rect(viewport);
        let colors = theme::palette(ctx);
        let ppp = ctx.pixels_per_point();
        let mut occupied = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let active = i == 0 && self.current && show_current;
            if !row.pinned && !active {
                continue;
            }
            let Some(ends) = row.pin.visible(camera) else {
                continue;
            };
            let [Some(a), Some(b)] = ends.map(|p| {
                camera
                    .project(p, scene, size)
                    .map(|[x, y]| pos2(x / ppp, y / ppp))
            }) else {
                continue;
            };
            if !a.is_finite() || !b.is_finite() {
                continue;
            }
            let mid = a.lerp(b, 0.5);
            if !viewport.contains(mid) {
                continue;
            }
            let value = row.pin.value.display(scale, suffix);
            let text = match row.pin.label.as_str() {
                "Diameter" => format!("Ø {value}"),
                "Edge length" if !active => format!("Edge  {value}"),
                _ => value,
            };
            let galley = painter.layout_no_wrap(text, egui::FontId::proportional(12.), colors.ink);
            let extent = galley.size() + vec2(12., 6.);
            let normal = if a.distance(b) > 1. {
                (b - a).normalized().rot90()
            } else {
                vec2(0., -1.)
            };
            let clearance = (normal.x.abs() * extent.x + normal.y.abs() * extent.y) * 0.5 + 12.;
            let Some(rect) = [clearance, -clearance, clearance + 24., -clearance - 24.]
                .iter()
                .map(|&offset| Rect::from_center_size(mid + normal * offset, extent))
                .find(|r| {
                    viewport.contains_rect(*r) && !occupied.iter().any(|other| r.intersects(*other))
                })
            else {
                continue;
            };
            occupied.push(rect.expand(2.));
            let color = if row.pinned {
                colors.second
            } else {
                colors.accent
            };
            let stroke = Stroke::new(1.4, color);
            // The live selection already draws the measured geometry.
            if !active {
                painter.line_segment([a, b], stroke);
                for p in [a, b] {
                    painter.circle_filled(p, 2.5, color);
                }
            }
            painter.line_segment([mid, rect.clamp(mid)], stroke);
            painter.rect_filled(rect, 3., colors.panel);
            painter.rect_stroke(rect, 3., Stroke::new(1., color), egui::StrokeKind::Inside);
            painter.galley(rect.min + vec2(6., 3.), galley, colors.ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(h: &mut History, n: usize) {
        h.record(
            "Gap",
            Value::Length(n as f64),
            Some([[0.; 3], [n as f32, 0., 0.]]),
            &Camera::default(),
        );
    }

    #[test]
    fn units_change_without_modifying_history() {
        assert_eq!(Value::Length(0.25).display(1000., "mm"), "250.000 mm");
        assert_eq!(Value::Angle(90.).display(1000., "mm"), "90.00°");
    }

    #[test]
    fn pins_survive_eviction_reselection_and_clear_current() {
        let mut h = History::default();
        record(&mut h, 1);
        h.rows[0].pinned = true;
        for n in 2..100 {
            record(&mut h, n);
        }
        record(&mut h, 1);
        h.clear_current();
        assert!(!h.current && h.rows[0].pinned);
        assert_eq!(h.rows.len(), MAX_ROWS);
        let json = serde_json::to_string(&h.pins()).unwrap();
        h.restore(serde_json::from_str(&json).unwrap());
        assert_eq!(h.rows.len(), 1);
        assert_eq!(h.pins()[0].value, Value::Length(1.));
    }

    #[test]
    fn restore_filters_bad_and_duplicate_pins_and_caps_count() {
        let mut h = History::default();
        for n in 1..=MAX_ROWS {
            record(&mut h, n);
        }
        let mut pins: Vec<_> = h.rows.iter().map(|r| r.pin.clone()).collect();
        pins[0].value = Value::Angle(f64::NAN);
        pins[1].explode = -1.;
        pins[2].endpoints = Some([[f32::INFINITY; 3]; 2]);
        pins.insert(3, pins[3].clone());
        h.restore(pins);
        assert!(!h.current);
        assert_eq!(h.pins().len(), MAX_PINS);
        assert_eq!(h.pins()[1].value, Value::Length((MAX_ROWS - 4) as f64));
    }

    #[test]
    fn hide_cut_or_displaced_anchors() {
        let mut h = History::default();
        record(&mut h, 2);
        let pin = &h.rows[0].pin;
        let mut camera = Camera::default();
        assert!(pin.visible(&camera).is_some());
        camera.clip = [1., 0., 0., 1.];
        assert!(pin.visible(&camera).is_none());
        camera.clip = [0.; 4];
        camera.explode = 0.5;
        assert!(pin.visible(&camera).is_none());
    }
}
