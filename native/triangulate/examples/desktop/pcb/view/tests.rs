use super::*;
use egui::{pos2, Event, MouseWheelUnit, PointerButton, Pos2, RawInput};
use std::sync::atomic::AtomicBool;

struct App {
    ctx: Context,
    scene: Scene,
    view: View,
    canvas: Rect,
}

impl App {
    fn new() -> Self {
        let cancel = AtomicBool::new(false);
        let board = super::super::parse(
            br#"(kicad_pcb (version 20240108)
            (layers (0 F.Cu signal) (31 B.Cu signal) (45 Edge.Cuts user))
            (gr_rect (start 0 0) (end 40 20) (stroke (width .1)) (layer Edge.Cuts))
            (footprint "R" (at 10 5) (layer F.Cu)
                (property "Reference" "R42" (hide yes)) (property "Value" "10k" (hide yes))
                (pad "1" smd rect (at 0 0) (size 1 2) (layers F.Cu) (net 1 "CLK")))
            (segment (start 10 6) (end 29 15) (width .2) (layer B.Cu) (net 1)))"#,
            &cancel,
        )
        .unwrap();
        let index = super::super::Index::build(&board, &cancel).unwrap();
        let geometry = super::super::Geometry::build(&board, &cancel).unwrap();
        let scene = Scene {
            board,
            index,
            geometry,
        };
        let ctx = Context::default();
        let view = View::new(&scene);
        let mut app = Self {
            ctx,
            scene,
            view,
            canvas: Rect::NOTHING,
        };
        app.frame(vec![], Modifiers::NONE);
        app
    }

    fn frame(&mut self, events: Vec<Event>, modifiers: Modifiers) -> egui::FullOutput {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 600.))),
            modifiers,
            events,
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(2.);
        let ctx = self.ctx.clone();
        ctx.run(input, |ctx| {
            egui::TopBottomPanel::top("tabs")
                .exact_height(32.)
                .show(ctx, |_| {});
            self.canvas = self.view.show(ctx, &self.scene, [1800, 1200]);
        })
    }

    fn project(&self, [x, y]: [f64; 2]) -> Pos2 {
        let d = &self.view.display;
        let dx = (x - d.center[0]) * if d.flip { -1. } else { 1. };
        pos2(450., 300.) + vec2(dx as f32, (y - d.center[1]) as f32) * (d.scale * 0.5) as f32
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.frame(
            vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                modifiers,
                repeat: false,
            }],
            modifiers,
        );
    }

    fn button(&mut self, pos: Pos2, pressed: bool, modifiers: Modifiers) {
        self.frame(
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    pressed,
                    button: PointerButton::Primary,
                    modifiers,
                },
            ],
            modifiers,
        );
    }

    fn click(&mut self, pos: Pos2, modifiers: Modifiers) {
        self.button(pos, true, modifiers);
        self.button(pos, false, modifiers);
    }

    fn press(&mut self, label: &str) {
        let out = self.frame(vec![], Modifiers::NONE);
        let center = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing control: {}", label));
        self.click(center, Modifiers::NONE);
    }
}

#[test]
fn fit_zoom_drag_and_flip_use_logical_canvas_and_physical_target() {
    let mut app = App::new();
    let center = [20., 10.];
    assert!(app.canvas.left() > 0. && app.canvas.top() > 32. && app.canvas.bottom() < 600.);
    assert!(app.project(center).distance(app.canvas.center()) < 0.01);
    assert!(app.canvas.contains(app.project([0., 0.])));
    assert!(app.canvas.contains(app.project([40., 20.])));
    let pad = [10., 5.];
    let pos = app.project(pad);
    let fit_scale = app.view.display.scale;
    let zoom = Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0., 1.),
        modifiers: Modifiers::NONE,
    };
    app.frame(
        vec![Event::PointerMoved(pos2(80., 180.)), zoom.clone()],
        Modifiers::NONE,
    );
    assert_eq!(app.view.display.scale, fit_scale);
    app.frame(vec![Event::PointerMoved(pos), zoom], Modifiers::NONE);
    assert!(app.view.display.scale > fit_scale);
    assert!(app.project(pad).distance(pos) < 0.01);
    let moved = pos + vec2(37., 25.);
    app.button(pos, true, Modifiers::NONE);
    app.frame(vec![Event::PointerMoved(moved)], Modifiers::NONE);
    app.button(moved, false, Modifiers::NONE);
    assert!(app.project(pad).distance(moved) < 0.01);
    assert!(!app.view.has_selection());
    app.key(Key::B, Modifiers::NONE);
    let mirrored = app.project(pad);
    assert!((mirrored.x + moved.x - 2. * app.canvas.center().x).abs() < 0.01);
    app.click(mirrored, Modifiers::CTRL);
    assert_eq!(app.view.display.highlight, Some(1));
    app.key(Key::Escape, Modifiers::NONE);
    assert!(!app.view.has_selection());
    app.key(Key::L, Modifiers::NONE);
    assert_eq!(app.canvas.left(), 0.);
    app.key(Key::F, Modifiers::NONE);
    assert!(app.project(center).distance(app.canvas.center()) < 0.01);
}

#[test]
fn controls_update_display_without_selecting_through_popups() {
    let mut app = App::new();
    app.press("B.Cu");
    assert_eq!(app.view.display.active, 1);
    app.press("Solo");
    assert_eq!(app.view.display.visible, [false, true, false]);
    app.key(Key::PageUp, Modifiers::NONE);
    assert_eq!(app.view.display.visible, [true, false, false]);
    app.press("Solo");
    assert_eq!(app.view.display.visible, [true; 3]);
    app.press("Dim");
    assert!(app.view.display.dim);
    app.press("Grid  1 mm");
    app.press("0.25");
    assert_eq!(app.view.display.grid, 0.25);
    app.key(Key::Escape, Modifiers::NONE);
    app.key(Key::G, Modifiers::NONE);
    assert_eq!(app.view.display.grid, 0.);
    app.key(Key::G, Modifiers::NONE);
    assert_eq!(app.view.display.grid, 0.25);
    app.press("Filters");
    app.press("Pads");
    assert!(!app.view.display.kinds[Kind::Pad as usize]);
    app.key(Key::Escape, Modifiers::NONE);
    app.click(app.project([10., 5.]), Modifiers::NONE);
    assert!(!app.view.has_selection());
    app.press("mm");
    assert!(app.view.mils);
    assert_eq!(app.view.display.grid, 0.25);
}

#[test]
fn click_then_double_click_focuses_part() {
    let mut app = App::new();
    let pos = app.project([10., 5.]);
    let scale = app.view.display.scale;
    app.click(pos, Modifiers::NONE);
    assert_eq!(app.view.display.selected, Some(1));
    app.click(pos, Modifiers::NONE);
    assert_eq!(app.view.component, Some(0));
    assert!(app.view.display.scale > scale);
    assert!(app.project([10., 5.]).distance(app.canvas.center()) < 0.01);
}

#[test]
fn find_uses_values_and_nets_and_escape_closes_popup_first() {
    let mut app = App::new();
    for text in ["10k", "clk", "R42"] {
        app.key(Key::F, Modifiers::CTRL);
        assert!(app.ctx.wants_keyboard_input());
        app.frame(vec![Event::Text(text.into())], Modifiers::NONE);
        app.key(Key::Enter, Modifiers::NONE);
        assert!(!Popup::is_any_open(&app.ctx));
        if text == "clk" {
            assert_eq!(app.view.display.highlight, Some(1));
        } else {
            assert_eq!(app.view.component, Some(0));
        }
    }
    app.key(Key::F, Modifiers::CTRL);
    app.key(Key::Escape, Modifiers::NONE);
    assert_eq!(app.view.component, Some(0));
    app.key(Key::Escape, Modifiers::NONE);
    assert!(!app.view.has_selection());
}
