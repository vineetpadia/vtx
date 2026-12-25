//! Vector controls, independent of the installed system fonts.
use super::{theme::palette, ui::Mode};
use egui::{vec2, Color32, Painter, Pos2, Rect, Sense, Stroke, Ui, WidgetInfo, WidgetType};

#[derive(Clone, Copy)]
pub enum Icon {
    Measure(Mode),
    Options,
    Closed,
    Sidebar,
    Search,
    More,
    Gap,
    Copy,
    Clear,
    Remove,
    Pin,
}

impl Icon {
    pub fn reading(label: &str) -> Self {
        match label {
            "Point to plane" => Self::Measure(Mode::PointFace),
            "Plane separation" => Self::Measure(Mode::Faces),
            "Face angle" | "Angle" => Self::Measure(Mode::Angle),
            "Diameter" => Self::Measure(Mode::Diameter),
            "Edge length" => Self::Measure(Mode::Edge),
            "Minimum gap" | "Approx. gap" => Self::Gap,
            _ => Self::Measure(Mode::Distance),
        }
    }

    pub fn button(self, ui: &mut Ui, hint: &str) -> bool {
        self.control(ui, hint, false, 24.)
    }

    pub fn control(self, ui: &mut Ui, hint: &str, selected: bool, side: f32) -> bool {
        self.response(ui, hint, selected, side)
            .on_hover_text(hint)
            .clicked()
    }

    pub fn response(self, ui: &mut Ui, hint: &str, selected: bool, side: f32) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::Button, ui.is_enabled(), selected, hint)
        });
        let colors = palette(ui.ctx());
        let hot = response.hovered() || response.has_focus();
        if hot || selected {
            ui.painter().rect_filled(
                rect,
                4.,
                if selected {
                    ui.visuals().selection.bg_fill
                } else {
                    ui.visuals().widgets.hovered.bg_fill
                },
            );
        }
        let color = if hot && matches!(self, Self::Clear | Self::Remove) {
            colors.warning
        } else if selected || hot {
            colors.accent
        } else if side > 24. {
            colors.ink
        } else {
            colors.muted
        };
        self.paint(
            ui.painter(),
            rect.center(),
            if side > 24. { 1. } else { 0.85 },
            color,
        );
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    pub fn badge(self, ui: &mut Ui, hint: &str, color: Color32) {
        let (rect, response) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
        self.paint(ui.painter(), rect.center(), 0.9, color);
        response.on_hover_text(hint);
    }

    /// A small muted symbol inside another control.
    pub fn mark(self, p: &Painter, center: Pos2, color: Color32) {
        self.paint(p, center, 0.62, color);
    }

    fn paint(self, p: &Painter, center: Pos2, scale: f32, color: Color32) {
        let at = |x: f32, y: f32| center + vec2(x - 10., y - 10.) * scale;
        let pen = Stroke::new(1.55 * scale, color);
        let line = |x, y, u, v| {
            p.line_segment([at(x, y), at(u, v)], pen);
        };
        let dot = |x, y| {
            p.circle_filled(at(x, y), 2.1 * scale, color);
        };
        let arrow = |x, y, s: f32| {
            line(x, y, x + s * 2.5, y - 2.5);
            line(x, y, x + s * 2.5, y + 2.5);
        };
        let plane = |x: f32| {
            line(x, 5., x + 4., 2.);
            line(x + 4., 2., x + 4., 15.);
            line(x + 4., 15., x, 18.);
            line(x, 18., x, 5.);
        };
        match self {
            Self::Options => {
                line(5., 8., 10., 13.);
                line(10., 13., 15., 8.);
            }
            Self::Sidebar => {
                p.rect_stroke(Rect::from_two_pos(at(2.5, 3.5), at(17.5, 16.5)), 2., pen, egui::StrokeKind::Middle);
                line(8., 3.5, 8., 16.5);
            }
            Self::Search => {
                p.circle_stroke(at(8.5, 8.5), 5. * scale, pen);
                line(12.2, 12.2, 17., 17.);
            }
            Self::More => {
                for x in [4., 10., 16.] {
                    p.circle_filled(at(x, 10.), 1.5 * scale, color);
                }
            }
            Self::Closed => {
                line(8., 5., 13., 10.);
                line(13., 10., 8., 15.);
            }
            Self::Copy => {
                p.rect_stroke(
                    Rect::from_two_pos(at(7., 7.), at(17., 18.)),
                    1.5,
                    pen,
                    egui::StrokeKind::Middle,
                );
                line(4., 13., 2.5, 13.);
                line(2.5, 13., 2.5, 2.);
                line(2.5, 2., 12.5, 2.);
                line(12.5, 2., 12.5, 4.);
            }
            Self::Clear => {
                line(2., 5., 18., 5.);
                line(7., 2., 13., 2.);
                line(4., 5., 5., 18.);
                line(5., 18., 15., 18.);
                line(15., 18., 16., 5.);
                line(8., 8., 8.5, 15.);
                line(12., 8., 11.5, 15.);
            }
            Self::Remove => {
                line(5., 5., 15., 15.);
                line(5., 15., 15., 5.);
            }
            Self::Pin => {
                line(5., 3., 15., 3.);
                line(7., 3., 7., 9.);
                line(13., 3., 13., 9.);
                line(7., 9., 4., 12.);
                line(13., 9., 16., 12.);
                line(4., 12., 16., 12.);
                line(10., 12., 10., 18.);
            }
            Self::Measure(Mode::Smart) => {
                line(3., 3., 8., 17.);
                line(3., 3., 17., 8.);
                line(17., 8., 11., 10.);
                line(11., 10., 8., 17.);
                line(11., 10., 18., 17.);
                line(15., 1., 15., 5.);
                line(13., 3., 17., 3.);
            }
            Self::Measure(Mode::Distance) => {
                line(3., 15., 17., 5.);
                dot(3., 15.);
                dot(17., 5.);
            }
            Self::Measure(Mode::Angle) => {
                line(2., 16., 18., 16.);
                line(2., 16., 13., 2.);
                let mut last = at(11., 16.);
                for i in 1..=8 {
                    let a = i as f32 * 0.112;
                    let next = at(2. + 9. * a.cos(), 16. - 9. * a.sin());
                    p.line_segment([last, next], pen);
                    last = next;
                }
            }
            Self::Measure(Mode::Diameter) => {
                p.circle_stroke(center, 6.5 * scale, pen);
                line(2., 18., 18., 2.);
            }
            Self::Measure(Mode::Edge) => {
                line(2., 14., 15., 1.);
                line(5., 18., 18., 5.);
                line(2., 14., 5., 18.);
                line(15., 1., 18., 5.);
                for i in [5., 8., 11.] {
                    line(i, 16. - i, i + 2., 18. - i);
                }
            }
            Self::Measure(Mode::Faces) => {
                plane(1.);
                plane(15.);
                line(5., 10., 15., 10.);
                arrow(6., 10., 1.);
                arrow(14., 10., -1.);
            }
            Self::Measure(Mode::PointFace) => {
                dot(3., 10.);
                plane(14.);
                line(3., 10., 14., 10.);
                line(10., 10., 10., 6.);
                line(10., 6., 14., 6.);
            }
            Self::Gap => {
                line(2., 4., 2., 16.);
                line(18., 4., 18., 16.);
                line(4., 10., 16., 10.);
                arrow(4., 10., 1.);
                arrow(16., 10., -1.);
            }
        }
    }
}

pub fn modes(ui: &mut Ui, mode: &mut Mode, faces: bool) {
    let entries = [
        (Mode::Smart, "Smart measure"),
        (Mode::Faces, "Face to face"),
        (Mode::PointFace, "Point to face"),
        (Mode::Edge, "Edges"),
        (Mode::Distance, "Point distance"),
        (Mode::Angle, "Angle"),
        (Mode::Diameter, "Diameter / radius"),
    ];
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        let side = ((ui.available_width() - 24.) / 7.).min(34.);
        for &(value, label) in &entries[if faces { 0 } else { 3 }..] {
            if Icon::Measure(value).control(ui, label, *mode == value, side) {
                *mode = value;
            }
        }
    });
    if let Some((_, label)) = entries.iter().find(|(value, _)| value == mode) {
        ui.strong(*label);
    }
}
