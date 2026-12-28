//! Linux pane transport. The host owns the parent XID until stdin closes.
use super::{theme, Event, Result, Viewer};
use egui::Color32;
use serde::{Deserialize, Deserializer};
use std::{io::BufRead, num::NonZeroU32};
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event_loop::{EventLoopBuilder, EventLoopProxy},
    platform::x11::EventLoopBuilderExtX11,
    raw_window_handle::{
        HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, XcbWindowHandle,
    },
    window::{Window, WindowAttributes},
};

pub(super) fn parent(builder: &mut EventLoopBuilder<Event>) -> Result<Option<NonZeroU32>> {
    let Some(id) = std::env::var_os("VTX_ATTO_PARENT") else {
        return Ok(None);
    };
    let id = id
        .to_string_lossy()
        .parse()
        .map_err(|_| "VTX_ATTO_PARENT must be a nonzero decimal X11 window ID")?;
    builder.with_x11();
    Ok(Some(id))
}

pub(super) fn initial() -> Option<Layout> {
    serde_json::from_str(&std::env::var("VTX_ATTO_LAYOUT").ok()?).ok()
}

pub(super) fn attributes(
    attrs: WindowAttributes,
    parent: Option<NonZeroU32>,
    layout: Option<&Layout>,
) -> WindowAttributes {
    let Some(id) = parent else { return attrs };
    let handle = RawWindowHandle::Xcb(XcbWindowHandle::new(id));
    // Allocate the surface at its final size: no throwaway render and reconfigure.
    let size = layout
        .and_then(Layout::size)
        .unwrap_or(PhysicalSize::new(640, 480));
    // SAFETY: the host supplies a live XID on DISPLAY and keeps it alive for the child.
    unsafe { attrs.with_parent_window(Some(handle)) }
        .with_decorations(false)
        .with_visible(false)
        .with_inner_size(size)
}

#[derive(Deserialize)]
pub(super) struct Layout {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    visible: bool,
    colors: Colors,
    dark: bool,
}

fn hex<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Color32, D::Error> {
    Color32::from_hex(&String::deserialize(d)?)
        .map_err(|_| serde::de::Error::custom("invalid hex color"))
}

#[derive(Deserialize, PartialEq)]
pub(super) struct Colors {
    #[serde(deserialize_with = "hex")]
    pub bg: Color32,
    #[serde(deserialize_with = "hex")]
    pub fg: Color32,
    #[serde(rename = "code-bg", deserialize_with = "hex")]
    pub code: Color32,
    #[serde(deserialize_with = "hex")]
    pub accent: Color32,
    #[serde(rename = "bg-raised", deserialize_with = "hex")]
    pub raised: Color32,
    #[serde(deserialize_with = "hex")]
    pub border: Color32,
    #[serde(deserialize_with = "hex")]
    pub muted: Color32,
}

pub(super) fn listen(proxy: EventLoopProxy<Event>) {
    std::thread::spawn(move || {
        for line in std::io::stdin()
            .lock()
            .lines()
            .map_while(std::result::Result::ok)
        {
            match serde_json::from_str(&line) {
                Ok(layout) => {
                    if proxy.send_event(Event::Pane(Some(layout))).is_err() {
                        return;
                    }
                }
                Err(err) => eprintln!("VTX: invalid pane layout: {err}"),
            }
        }
        let _ = proxy.send_event(Event::Pane(None));
    });
}

impl Layout {
    fn size(&self) -> Option<PhysicalSize<u32>> {
        (self.visible
            && self.width > 0
            && self.height > 0
            && self.width <= 16384
            && self.height <= 16384)
            .then_some(PhysicalSize::new(self.width as u32, self.height as u32))
    }

    pub(super) fn apply(&self, viewer: &mut Viewer, previous: Option<&Self>) {
        let theme_changed = previous.is_none_or(|p| p.dark != self.dark || p.colors != self.colors);
        if theme_changed {
            if let Some(ui) = &viewer.ui {
                theme::apply_host(&ui.ctx, self.dark, &self.colors);
            }
            viewer.camera.light_background = !self.dark;
            viewer.renderer.canvas = Some(self.colors.code);
            viewer.scene_dirty = true;
        }
        let window = &viewer.window;
        let old_size = previous.and_then(Self::size);
        let Some(size) = self.size() else {
            if old_size.is_some() {
                window.set_visible(false);
            }
            return;
        };
        if old_size.is_none() || previous.is_some_and(|p| (p.x, p.y) != (self.x, self.y)) {
            window.set_outer_position(PhysicalPosition::new(self.x, self.y));
        }
        if old_size != Some(size)
            && (viewer.config.width, viewer.config.height) != (size.width, size.height)
        {
            let _ = window.request_inner_size(size);
        }
        if old_size.is_none() {
            window.set_visible(true);
        }
        if theme_changed || old_size != Some(size) {
            window.request_redraw();
        }
    }
}

// A nested X window isn't managed by the WM, so winit's _NET_ACTIVE_WINDOW
// request can't direct keyboard input to the child. Focus only on a click.
pub(super) fn focus(window: &Window) {
    use x11_dl::xlib;
    static XLIB: std::sync::OnceLock<Option<xlib::Xlib>> = std::sync::OnceLock::new();
    let Some(x) = XLIB.get_or_init(|| xlib::Xlib::open().ok()) else {
        return;
    };
    let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else {
        return;
    };
    let (RawDisplayHandle::Xlib(d), RawWindowHandle::Xlib(w)) = (display.as_raw(), handle.as_raw())
    else {
        return;
    };
    let Some(display) = d.display else { return };
    // SAFETY: both handles belong to this live winit window on the event thread.
    unsafe {
        (x.XSetInputFocus)(
            display.as_ptr().cast(),
            w.window,
            xlib::RevertToParent,
            xlib::CurrentTime,
        );
        (x.XFlush)(display.as_ptr().cast());
    }
}
