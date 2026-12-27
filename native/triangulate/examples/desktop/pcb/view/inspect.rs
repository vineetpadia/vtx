use super::*;
use egui::{Align, Align2, Area, Label, Layout, ScrollArea, Stroke};

impl View {
    // Keep selection details available when the layer panel is collapsed,
    // without moving the board under a second click.
    pub(super) fn floating_inspector(&mut self, ctx: &Context, scene: &Scene, canvas: Rect) {
        let p = palette(ctx);
        let width = (canvas.width() - 42.).clamp(100., 210.);
        let (pivot, pos) = if self.inspect_below {
            (Align2::RIGHT_BOTTOM, canvas.right_bottom() - vec2(10., 10.))
        } else {
            (Align2::RIGHT_TOP, canvas.right_top() + vec2(-10., 10.))
        };
        Area::new(egui::Id::new("pcb.selection"))
            .pivot(pivot)
            .fixed_pos(pos)
            .default_width(width + 20.)
            .constrain_to(canvas)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.panel)
                    .stroke(Stroke::new(1_f32, p.border))
                    .inner_margin(9)
                    .show(ui, |ui| {
                        compact(ui);
                        ui.set_width(width);
                        ui.set_max_height((canvas.height() * 0.45 - 28.).clamp(40., 230.));
                        self.inspector(ui, scene);
                    });
            });
    }

    pub(super) fn inspector(&mut self, ui: &mut Ui, scene: &Scene) {
        let board = &scene.board;
        let item = self.display.selected.map(|id| &board.objects[id]);
        let component = self.component.or_else(|| item.and_then(|o| o.component));
        let net = self
            .display
            .highlight
            .or_else(|| item.map(|o| o.net).filter(|&n| n != 0));
        let bounds = self
            .display
            .selected
            .map(|id| scene.index.object_bounds(id))
            .or_else(|| self.component.map(|id| scene.index.component_bounds(id)))
            .or_else(|| net.and_then(|n| scene.index.net_bounds(n)));
        let title = match item.map(|o| o.kind) {
            Some(Kind::Pad) => "Pad",
            Some(Kind::Via) => "Via",
            Some(Kind::Track) => "Track",
            Some(Kind::Graphic) => "Graphic",
            Some(Kind::Footprint) => "Footprint",
            Some(Kind::Text) => "Text",
            Some(Kind::Zone) => "Zone",
            None if self.component.is_some() => "Component",
            None => "Net",
        };
        ui.horizontal(|ui| {
            ui.strong(title);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("×")
                    .on_hover_text("Clear selection · Esc")
                    .clicked()
                {
                    self.clear();
                }
                if let Some(b) = bounds {
                    if ui
                        .button("Focus")
                        .on_hover_text("Zoom to selection")
                        .clicked()
                    {
                        self.framed = Some(b);
                    }
                }
            });
        });
        ScrollArea::vertical()
            .id_salt("properties")
            .min_scrolled_height(1.)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.;
                ui.spacing_mut().interact_size.y = 16.;
                let uuid = match item {
                    Some(o) => o.uuid.as_deref(),
                    None => component.and_then(|i| board.components[i].uuid.as_deref()),
                };
                if let Some(uuid) = uuid {
                    if field(ui, "Copy UUID", uuid, true) {
                        ui.ctx().copy_text(uuid.into());
                    }
                }
                if let Some(o) = item.filter(|o| o.contour != 0) {
                    field(ui, "Contour", o.contour.to_string(), false);
                }
                if let Some(id) = component {
                    let c = &board.components[id];
                    if field(ui, "Ref", &c.reference, item.is_some()) {
                        self.jump(scene, Hit::Component(id));
                    }
                    field(ui, "Value", &c.value, false);
                    if item.is_none() {
                        field(ui, "Layer", &board.layers[c.layer], false);
                        field(ui, "Origin", self.position(c.at), false);
                        field(ui, "Angle", format!("{}°", c.angle), false);
                        field(ui, "Footprint", &c.footprint, false);
                    }
                }
                if let Some(o) = item {
                    if let Some(pin) = &o.contact {
                        if o.kind == Kind::Pad {
                            field(ui, "Number", &pin.number, false);
                        }
                        if !pin.function.is_empty() {
                            field(ui, "Function", &pin.function, false);
                        }
                        if !pin.electrical.is_empty() {
                            field(ui, "Pin type", &pin.electrical, false);
                        }
                        field(ui, "Type", &pin.kind, false);
                    }
                }
                if let Some(id) = net {
                    if field(ui, "Net", &board.nets[id], item.is_some()) {
                        self.clear();
                        self.display.highlight = Some(id);
                    }
                    if bounds.is_none() {
                        ui.weak("No routed geometry");
                    }
                } else if matches!(
                    item.map(|o| o.kind),
                    Some(Kind::Track | Kind::Pad | Kind::Via | Kind::Zone)
                ) {
                    field(ui, "Net", "—", false);
                }
                if let Some(o) = item {
                    let layers = o
                        .layers
                        .iter()
                        .map(|&l| board.layers[l].as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    field(ui, "Layers", layers, false);
                    let bare = o.bare().iter().filter(|l| o.layers.contains(l));
                    let bare: Vec<_> = bare.map(|&l| board.layers[l].as_str()).collect();
                    if !bare.is_empty() {
                        field(ui, "No ring", bare.join(", "), false);
                    }
                    if o.width > 0 {
                        let label = match o.kind {
                            Kind::Via => "Diameter",
                            Kind::Text => "Pen",
                            _ => "Width",
                        };
                        field(ui, label, self.length(o.width as f64), false);
                    }
                    // A box border or glyph outlines may precede the text.
                    let text = |s: &&Shape| matches!(s, Shape::Text { .. });
                    match o.shapes.iter().find(text).or(o.shapes.first()) {
                        Some(Shape::Rect {
                            size,
                            angle,
                            center,
                            ..
                        }) => {
                            field(ui, "Center", self.position(*center), false);
                            field(ui, "Size", self.size(size[0] as f64, size[1] as f64), false);
                            field(ui, "Angle", format!("{angle}°"), false);
                        }
                        Some(Shape::Stroke(a, b, w)) if matches!(o.kind, Kind::Pad | Kind::Via) => {
                            field(
                                ui,
                                "Center",
                                self.position([(a[0] + b[0]) / 2, (a[1] + b[1]) / 2]),
                                false,
                            );
                            if o.kind == Kind::Pad {
                                field(ui, "Size", self.capsule((*a, *b, *w)), false);
                            }
                        }
                        Some(Shape::Stroke(a, b, _) | Shape::Arc(a, _, b, _))
                            if o.kind == Kind::Track =>
                        {
                            field(ui, "Start", self.position(*a), false);
                            if let Some(Shape::Arc(_, mid, ..)) = o.shapes.first() {
                                field(ui, "Mid", self.position(*mid), false);
                            }
                            field(ui, "End", self.position(*b), false);
                        }
                        Some(Shape::Text {
                            text,
                            at,
                            size: [w, h],
                            angle,
                            ..
                        }) => {
                            field(ui, "Text", text, false);
                            field(ui, "Anchor", self.position(*at), false);
                            field(ui, "Size", self.size(*w as f64, *h as f64), false);
                            if *angle != 0. {
                                field(ui, "Angle", format!("{angle}°"), false);
                            }
                        }
                        _ => (),
                    }
                    if let Some(drill) = o.drill {
                        field(ui, "Drill", self.capsule(drill), false);
                    }
                    if self.display.layer(o).is_none() || self.display.opacity == 0. {
                        ui.colored_label(palette(ui.ctx()).warning, "Hidden by display settings");
                    }
                }
                let show_bounds = item.is_none_or(|o| match o.kind {
                    Kind::Track | Kind::Via => false,
                    Kind::Pad => {
                        o.shapes.len() > 1 || matches!(o.shapes.first(), Some(Shape::Polygon(_)))
                    }
                    _ => true,
                });
                if let Some([x, y, r, b]) = bounds.filter(|_| show_bounds) {
                    field(
                        ui,
                        "Bounds",
                        self.size((r - x) as f64, (b - y) as f64),
                        false,
                    );
                }
            });
    }

    fn length(&self, nm: f64) -> String {
        format!("{} {}", self.amount(nm), self.unit())
    }

    fn amount(&self, nm: f64) -> String {
        let digits = if self.mils { 4 } else { 6 };
        format!("{:.*}", digits, nm / (self.unit_mm() * MM))
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }

    fn position(&self, [x, y]: Pt) -> String {
        format!("{}, {}", self.amount(x as f64), self.length(y as f64))
    }

    fn size(&self, x: f64, y: f64) -> String {
        format!("{} × {}", self.amount(x), self.length(y))
    }

    fn capsule(&self, (a, b, w): (Pt, Pt, i64)) -> String {
        if a == b {
            return format!("Ø{}", self.length(w as f64));
        }
        let length = ((b[0] - a[0]) as f64).hypot((b[1] - a[1]) as f64) + w as f64;
        self.size(length, w as f64)
    }
}

fn field(ui: &mut Ui, name: &str, value: impl AsRef<str>, link: bool) -> bool {
    let p = palette(ui.ctx());
    ui.horizontal(|ui| {
        let key = ui.label(RichText::new(name).size(12.).color(p.muted));
        ui.add_space((56. - key.rect.width()).max(0.));
        let text = value.as_ref();
        let text = if text.is_empty() { "—" } else { text };
        let value = RichText::new(text)
            .size(12.)
            .color(if link { p.accent } else { p.ink });
        let mut label = Label::new(value).truncate();
        if link {
            label = label.sense(egui::Sense::click());
        }
        let r = ui.add(label);
        link && r
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(if name == "Net" {
                "Highlight net"
            } else {
                "Focus component"
            })
            .clicked()
    })
    .inner
}
