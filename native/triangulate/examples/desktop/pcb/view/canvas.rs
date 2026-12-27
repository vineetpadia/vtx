use super::*;
use egui::{pos2, CursorIcon, Event, Painter, PointerButton, Pos2, Sense, Stroke};

// The shader projects about the *whole target*. The point at the center of
// the unobstructed canvas is generally not Display::center (even at fit).
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Viewport {
    rect: Rect,
    size: [u32; 2],
    ppp: f64,
    flip: bool,
}

impl Viewport {
    fn sign(self, axis: usize) -> f64 {
        if axis == 0 && self.flip {
            -1.
        } else {
            1.
        }
    }

    fn offset(self, pos: Pos2, scale: f64, axis: usize) -> f64 {
        let pixels = pos[axis] as f64 * self.ppp - self.size[axis] as f64 * 0.5;
        pixels * self.sign(axis) / scale
    }

    fn world(self, d: &Display, pos: Pos2) -> [f64; 2] {
        [0, 1].map(|i| d.center[i] + self.offset(pos, d.scale, i))
    }

    fn place(self, d: &mut Display, mm: [f64; 2], pos: Pos2) {
        d.center = [0, 1].map(|i| mm[i] - self.offset(pos, d.scale, i));
    }

    fn project(self, d: &Display, pt: Pt) -> Pos2 {
        let [x, y] = [0, 1].map(|i| {
            let delta = (pt[i] as f64 / MM - d.center[i]) * d.scale * self.sign(i);
            ((delta + self.size[i] as f64 * 0.5) / self.ppp) as f32
        });
        pos2(x, y)
    }

    fn fit(self, d: &mut Display, bounds: Bounds) {
        let center = [0, 1].map(|i| (bounds[i] as f64 + bounds[i + 2] as f64) * 0.5 / MM);
        let [x, y] = [0, 1].map(|i| {
            let span = (bounds[i + 2] as f64 - bounds[i] as f64) / MM;
            self.rect.size()[i] as f64 * self.ppp / span.max(1.)
        });
        d.scale = (0.89 * x.min(y)).clamp(1e-8, MM);
        self.place(d, center, self.rect.center());
    }

    fn focus_marks(self, p: &Painter, d: &Display, [l, t, r, b]: Bounds) {
        // Components are groups, not GPU object IDs. Mark their indexed extent
        // without re-walking the board or redrawing any of its primitives.
        let bounds =
            Rect::from_two_pos(self.project(d, [l, t]), self.project(d, [r, b])).expand(5.);
        let len = 12_f32.min(bounds.width().min(bounds.height()) * 0.35);
        for (corner, dx, dy) in [
            (bounds.left_top(), len, len),
            (bounds.right_top(), -len, len),
            (bounds.left_bottom(), len, -len),
            (bounds.right_bottom(), -len, -len),
        ] {
            let pen = Stroke::new(1.75_f32, Color32::from_rgb(95, 255, 247));
            p.line_segment([corner, corner + vec2(dx, 0.)], pen);
            p.line_segment([corner, corner + vec2(0., dy)], pen);
        }
    }
}

impl View {
    pub(in super::super) fn canvas_center(&self) -> [f64; 2] {
        self.viewport.map_or(self.display.center, |v| {
            v.world(&self.display, v.rect.center())
        })
    }

    pub(super) fn canvas(&mut self, ui: &mut Ui, scene: &Scene, size: [u32; 2], status: &Painter) {
        let v = Viewport {
            rect: ui.max_rect(),
            size,
            ppp: ui.ctx().pixels_per_point() as f64,
            flip: self.display.flip,
        };
        let d = &mut self.display;
        if let Some(bounds) = self.framed {
            v.fit(d, bounds);
        } else if let Some(old) = self.viewport.filter(|old| *old != v) {
            let mm = old.world(d, old.rect.center());
            d.scale *= v.ppp / old.ppp;
            v.place(d, mm, v.rect.center());
        }
        self.viewport = Some(v);

        let response = ui.interact(v.rect, ui.id().with("pcb.canvas"), Sense::click_and_drag());
        let pointer = response.hover_pos().filter(|&p| v.rect.contains(p));
        let dragging = response.dragged() || response.drag_stopped();
        if dragging {
            // Recover the movement before egui's click/drag threshold as well.
            let delta = ui.input(|i| {
                if response.drag_started() {
                    if let (Some(a), Some(b)) = (i.pointer.press_origin(), i.pointer.interact_pos())
                    {
                        return b - a;
                    }
                }
                i.pointer.delta()
            });
            let center = v.rect.center();
            v.place(d, v.world(d, center), center + delta);
            self.framed = None;
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if let Some(pos) = pointer {
            // Use raw wheel deltas so a decaying scroll over the layer list
            // cannot leak into the canvas. Ctrl-wheel is already in this sum.
            let (wheel, pinch) = ui.input(|i| {
                let pinch = i.events.iter().fold(1_f64, |factor, event| match event {
                    Event::Zoom(z) => factor * *z as f64,
                    _ => factor,
                });
                (i.raw_scroll_delta, pinch)
            });
            if wheel != egui::Vec2::ZERO || pinch != 1. {
                let anchor = v.world(d, pos);
                let factor = (wheel.y as f64 * 0.005).exp() * pinch;
                d.scale = (d.scale * factor.clamp(0.05, 20.)).clamp(1e-8, MM);
                let pan = if factor == 1. { wheel.x } else { 0. };
                v.place(d, anchor, pos + vec2(pan, 0.));
                self.framed = None;
            }
        }

        let cursor = pointer.map(|pos| v.world(d, pos));
        let hit = cursor.filter(|_| !dragging).and_then(|mm| {
            let pt = mm.map(|a| (a * MM).round() as i64);
            let tolerance = (3.5 * v.ppp * MM / d.scale).ceil() as i64;
            scene.index.probe(&scene.board, d, pt, tolerance)
        });
        if let Some(pos) = pointer.filter(|_| response.clicked_by(PointerButton::Primary)) {
            self.inspect_below = pos.y < v.rect.center().y;
            let ctrl = ui.input(|i| {
                i.modifiers.ctrl
                    || i.modifiers.command
                    || i.events.iter().any(|event| match event {
                        Event::PointerButton {
                            button: PointerButton::Primary,
                            pressed: false,
                            modifiers,
                            ..
                        } => modifiers.ctrl || modifiers.command,
                        _ => false,
                    })
            });
            // Egui's double-click timer is global, including toolbar clicks.
            let double = response.double_clicked() && hit == self.display.selected;
            self.click(scene, hit, ctrl, double);
            if let Some(bounds) = self.framed {
                v.fit(&mut self.display, bounds);
            }
            ui.ctx().request_repaint(); // inspector was laid out before the canvas
        }
        if let Some(id) = self.component {
            v.focus_marks(
                ui.painter(),
                &self.display,
                scene.index.component_bounds(id),
            );
        }
        if let Some(circle) = self.circle {
            let at = v.project(&self.display, circle.at);
            let radius = (circle.radius as f64 / MM * self.display.scale / v.ppp) as f32;
            let p = ui.painter();
            for stroke in [
                Stroke::new(3_f32, Color32::BLACK),
                Stroke::new(1.25_f32, Color32::YELLOW),
            ] {
                if (1.0..100_000.).contains(&radius) {
                    p.circle_stroke(at, radius, stroke);
                }
                for delta in [vec2(7., 0.), vec2(0., 7.)] {
                    p.line_segment([at - delta, at + delta], stroke);
                }
            }
        }
        let hover = hit.map(|id| scene.index.describe(&scene.board, id));
        if let Some(text) = &hover {
            response
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text_at_pointer(text);
        } else if !dragging {
            response.on_hover_cursor(CursorIcon::Crosshair);
        }
        self.readout(status, scene, cursor, hover.as_deref());
    }

    fn click(&mut self, scene: &Scene, hit: Option<usize>, ctrl: bool, double: bool) {
        let previous = self.display.highlight;
        self.clear();
        let Some(id) = hit else { return };
        let object = &scene.board.objects[id];
        if ctrl && object.net != 0 {
            self.display.highlight = (previous != Some(object.net)).then_some(object.net);
        } else if let Some(part) = object.component.filter(|_| double) {
            self.jump(scene, Hit::Component(part));
        } else {
            self.display.selected = Some(id);
        }
    }
}
