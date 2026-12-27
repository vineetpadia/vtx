//! Per-document PCB controls. Board geometry stays in the retained renderer;
//! egui only paints the chrome, readouts and component focus marks.
use super::super::theme::palette;
use super::{color, index::Hit, Board, Bounds, Display, Kind, Pt, Scene, Shape, MM};
use egui::{vec2, Color32, Context, Frame, Key, Modifiers, Popup, Rect, RichText, Ui};

mod canvas;
mod controls;
mod inspect;
mod layers;
mod search;
#[cfg(test)]
mod tests;

pub struct View {
    pub display: Display,
    pub open: bool,
    pub(super) review_open: bool,
    pub(super) circle: Option<super::review::Circle>,
    viewport: Option<canvas::Viewport>,
    // Keep a fitted view fitted across resizes until the first manual move.
    framed: Option<Bounds>,
    component: Option<usize>,
    inspect_below: bool,
    layers_open: Option<bool>,
    before_solo: Option<Vec<bool>>,
    search: search::Search,
    grid_mm: f64,
    mils: bool,
}

impl View {
    pub fn new(scene: &Scene) -> Self {
        Self {
            open: false,
            review_open: false,
            circle: None,
            display: Display::initial(&scene.board),
            viewport: None,
            framed: Some(scene.index.bounds()),
            component: None,
            inspect_below: false,
            layers_open: None,
            before_solo: None,
            search: Default::default(),
            grid_mm: 1.,
            mils: false,
        }
    }

    // Object IDs are local to one revision. Carry only view preferences and
    // camera across reloads; never apply stale selections to a new board.
    pub fn restore_navigation(&mut self, previous: &Self, same_stack: bool) {
        self.viewport = previous.viewport;
        self.framed = None;
        self.layers_open = previous.layers_open;
        self.mils = previous.mils;
        self.grid_mm = previous.grid_mm;
        let d = &mut self.display;
        let old = &previous.display;
        d.flip = old.flip;
        d.scale = old.scale;
        d.center = old.center;
        d.grid = old.grid;
        d.opacity = old.opacity;
        d.kinds = old.kinds;
        d.dim = old.dim;
        if same_stack {
            d.active = old.active;
            d.visible.clone_from(&old.visible);
            self.before_solo.clone_from(&previous.before_solo);
        }
    }
}

impl Display {
    pub fn initial(board: &Board) -> Self {
        let (visible, active) = layers::initial(board);
        Self {
            center: [0.; 2],
            scale: 1.,
            flip: false,
            visible,
            active,
            dim: false,
            opacity: 1.,
            kinds: [true; 7],
            selected: None,
            highlight: None,
            marks: None,
            grid: 1.,
        }
    }
}

impl View {
    /// `size` is the full GPU target in pixels, not the available egui area.
    pub fn show(&mut self, ctx: &Context, scene: &Scene, size: [u32; 2]) -> Rect {
        let active_before = self.display.active;
        if !Popup::is_any_open(ctx) && !ctx.wants_keyboard_input() {
            let pressed = |key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
            if pressed(Key::L) {
                self.layers_open = Some(!self.layers_shown(ctx));
            }
            if pressed(Key::I) {
                self.review_open = !self.review_open;
            }
            if pressed(Key::Escape) {
                self.review_open = false;
                self.clear();
            }
            if pressed(Key::F) || pressed(Key::Home) {
                self.framed = Some(scene.index.bounds());
            }
            if pressed(Key::B) {
                self.display.flip = !self.display.flip;
            }
            if pressed(Key::G) {
                self.toggle_grid();
            }
            if pressed(Key::PageUp) {
                self.step_layer(-1);
            }
            if pressed(Key::PageDown) {
                self.step_layer(1);
            }
        }

        self.toolbar(ctx, scene);
        let status = self.footer(ctx, scene);
        let sidebar = self.layers_shown(ctx);
        if sidebar {
            self.layers(ctx, scene, active_before);
        }
        let canvas = egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                if rect.is_positive() && !size.contains(&0) {
                    self.canvas(ui, scene, size, &status);
                }
                rect
            })
            .inner;
        if !sidebar && self.has_selection() && canvas.is_positive() {
            self.floating_inspector(ctx, scene, canvas);
        }
        canvas
    }

    fn layers_shown(&self, ctx: &Context) -> bool {
        self.layers_open
            .unwrap_or(ctx.available_rect().width() >= 540.)
    }

    pub(super) fn review_focus(&mut self, bounds: Bounds, id: Option<usize>, board: &Board) {
        self.clear();
        self.framed = Some(bounds);
        self.display.selected = id;
        if let Some(id) = id {
            let o = &board.objects[id];
            self.display.kinds[o.kind as usize] = true;
            if self.display.layer(o).is_none() {
                if let Some(&layer) = o.layers.first() {
                    self.before_solo = None;
                    self.display.visible[layer] = true;
                    self.display.active = layer;
                }
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.display.selected = None;
        self.display.highlight = None;
        self.component = None;
    }

    fn has_selection(&self) -> bool {
        self.display.selected.is_some()
            || self.display.highlight.is_some()
            || self.component.is_some()
    }

    fn jump(&mut self, scene: &Scene, hit: Hit) {
        self.clear();
        match hit {
            Hit::Component(id) => {
                self.component = Some(id);
                self.framed = Some(scene.index.component_bounds(id));
            }
            Hit::Net(id) => {
                self.display.highlight = Some(id);
                if let Some(bounds) = scene.index.net_bounds(id) {
                    self.framed = Some(bounds);
                }
            }
        }
    }

    fn unit(&self) -> &'static str {
        if self.mils {
            "mil"
        } else {
            "mm"
        }
    }

    fn unit_mm(&self) -> f64 {
        if self.mils {
            0.0254
        } else {
            1.
        }
    }
}

fn compact(ui: &mut Ui) {
    let spacing = ui.spacing_mut();
    spacing.item_spacing = vec2(4., 3.);
    spacing.button_padding = vec2(6., 3.);
    spacing.interact_size.y = 20.;
}

fn swatch(ui: &mut Ui, name: &str) {
    let [r, g, b] = color(name);
    let (rect, _) = ui.allocate_exact_size(vec2(10., 10.), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, 1., Color32::from_rgb(r, g, b));
}
