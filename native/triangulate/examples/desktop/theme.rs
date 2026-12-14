use egui::{Color32, Context, CornerRadius, Stroke, Style, Theme, Vec2, Visuals};

#[derive(Clone, Copy)]
pub struct Palette {
    pub panel: Color32,
    pub border: Color32,
    pub ink: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub second: Color32,
    pub gap: Color32,
    pub warning: Color32,
}

const LIGHT: Palette = Palette {
    panel: Color32::WHITE,
    border: Color32::from_gray(224),
    ink: Color32::from_rgb(28, 39, 53),
    muted: Color32::from_gray(110),
    accent: Color32::from_rgb(0, 124, 168),
    second: Color32::from_rgb(0, 139, 98),
    gap: Color32::from_rgb(110, 85, 155),
    warning: Color32::from_rgb(160, 95, 10),
};

const DARK: Palette = Palette {
    panel: Color32::from_rgb(35, 39, 45),
    border: Color32::from_rgb(82, 92, 105),
    ink: Color32::from_rgb(234, 239, 245),
    muted: Color32::from_rgb(174, 185, 198),
    accent: Color32::from_rgb(132, 202, 248),
    second: Color32::from_rgb(103, 218, 180),
    gap: Color32::from_rgb(201, 176, 250),
    warning: Color32::from_rgb(250, 193, 109),
};

pub fn palette(ctx: &Context) -> Palette {
    match ctx.theme() {
        Theme::Light => LIGHT,
        Theme::Dark => DARK,
    }
}

/// Install both egui style slots and pin the choice independently of the OS theme.
pub fn apply(ctx: &Context, dark: bool) {
    ctx.set_style_of(Theme::Light, style(LIGHT, Visuals::light()));
    ctx.set_style_of(Theme::Dark, style(DARK, Visuals::dark()));
    ctx.set_theme(if dark { Theme::Dark } else { Theme::Light });
}

fn style(p: Palette, mut visuals: Visuals) -> Style {
    visuals.panel_fill = p.panel;
    visuals.window_fill = p.panel;
    visuals.override_text_color = Some(p.ink);
    visuals.selection.stroke = Stroke::new(1., p.accent);
    visuals.window_shadow = egui::epaint::Shadow::NONE;
    visuals.window_corner_radius = CornerRadius::ZERO;
    visuals.menu_corner_radius = CornerRadius::ZERO;

    let w = &mut visuals.widgets;
    for state in [
        &mut w.noninteractive,
        &mut w.inactive,
        &mut w.hovered,
        &mut w.active,
        &mut w.open,
    ] {
        state.corner_radius = CornerRadius::ZERO;
    }
    w.inactive.weak_bg_fill = Color32::TRANSPARENT;
    if visuals.dark_mode {
        visuals.window_stroke = Stroke::new(1., p.border);
        visuals.extreme_bg_color = Color32::from_rgb(24, 28, 33);
        visuals.faint_bg_color = Color32::from_rgb(42, 47, 54);
        visuals.hyperlink_color = p.accent;
        visuals.warn_fg_color = p.warning;
        visuals.selection.bg_fill = Color32::from_rgb(43, 75, 99);

        w.noninteractive.bg_fill = p.panel;
        w.noninteractive.weak_bg_fill = p.panel;
        w.noninteractive.bg_stroke = visuals.window_stroke;
        w.noninteractive.fg_stroke.color = p.ink;
        w.inactive.bg_fill = Color32::from_rgb(48, 54, 63);
        w.inactive.bg_stroke = visuals.window_stroke;
        w.inactive.fg_stroke.color = p.ink;
        w.hovered.bg_fill = Color32::from_rgb(49, 66, 81);
        w.hovered.bg_stroke = Stroke::new(1., Color32::from_rgb(103, 145, 175));
        w.hovered.fg_stroke.color = p.ink;
        for state in [&mut w.active, &mut w.open] {
            state.bg_fill = visuals.selection.bg_fill;
            state.weak_bg_fill = state.bg_fill;
            state.bg_stroke = visuals.selection.stroke;
            state.fg_stroke.color = p.ink;
        }
    } else {
        visuals.selection.bg_fill = Color32::from_rgb(224, 243, 249);
        w.inactive.bg_fill = Color32::from_rgb(246, 248, 250);
        w.inactive.bg_stroke = Stroke::new(1., Color32::from_gray(227));
        w.hovered.bg_fill = Color32::from_rgb(235, 245, 249);
        w.hovered.bg_stroke = Stroke::new(1., Color32::from_rgb(186, 216, 228));
    }
    w.hovered.weak_bg_fill = w.hovered.bg_fill;

    let mut style = Style {
        visuals,
        animation_time: 0.,
        ..Style::default()
    };
    style.spacing.button_padding = Vec2::new(10., 6.);
    style.spacing.item_spacing = Vec2::new(8., 8.);
    style
}
