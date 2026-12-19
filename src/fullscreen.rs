//! The big window: the same layout as the plugin window, in a window of its
//! own, scaled up so everything fits. In Bitwig it covers the middle of
//! Bitwig's window, leaving Bitwig's top bar (transport) and bottom bar
//! (Arrange / Mix / Edit) visible, and stays in front of Bitwig like a plugin
//! window. Elsewhere it fills the screen between the desktop's bars. Its title
//! bar has the usual minimise and close buttons; Esc or F11 closes it too. The
//! laptop keys work the looper directly while it has focus.

use crate::editor::{apply_scale, draw, fit_scale, handle_typed_keys};
use crate::params::SpParams;
use crate::Shared;
use baseview::{Size, WindowOpenOptions, WindowScalePolicy};
use egui_baseview::egui;
use egui_baseview::{EguiWindow, GraphicsConfig, Queue};
use nih_plug::prelude::ParamSetter;
use std::sync::atomic::Ordering;
use std::sync::Arc;

const TITLE: &str = "Spindle Looper Plugin";

/// Opens the big window, or closes it if it's open.
pub fn toggle(params: Arc<SpParams>, shared: Arc<Shared>) {
    if shared.fs_open.swap(true, Ordering::AcqRel) {
        shared.fs_close.store(true, Ordering::Release);
        return;
    }
    shared.fs_close.store(false, Ordering::Release);
    let guard = shared.clone();
    let spawned = std::thread::Builder::new().name("spindle-big-window".into()).spawn(move || {
        // Bitwig's middle area if Bitwig is found; otherwise the whole screen,
        // which the window manager fits between the desktop's bars.
        let target = host_area();
        let (w, h) = match target {
            Some(t) => (t.w, t.h.saturating_sub(TITLE_GUESS)),
            None => screen_size().unwrap_or((1280, 800)),
        };
        let settings = WindowOpenOptions {
            title: TITLE.into(),
            size: Size::new(w as f64, h as f64),
            scale: WindowScalePolicy::ScaleFactor(1.0),
            gl_config: Some(Default::default()),
        };
        let flag = shared.clone();
        EguiWindow::open_blocking(
            settings,
            GraphicsConfig::default(),
            Big { params, shared, target, placed: false, tries: 0 },
            |_, _, _| {},
            |ctx, queue, big: &mut Big| big.update(ctx, queue),
        );
        flag.fs_open.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        guard.fs_open.store(false, Ordering::Release);
    }
}

struct Big {
    params: Arc<SpParams>,
    shared: Arc<Shared>,
    /// Where the window (title bar included) should go, if over Bitwig.
    target: Option<Area>,
    placed: bool,
    tries: u32,
}

/// A rectangle on the screen, in pixels.
#[derive(Clone, Copy, Debug)]
pub struct Area {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

/// Bitwig's top bar (tabs, transport, toolbar) and bottom bar (Arrange /
/// Mix / Edit), in pixels at Bitwig's normal size.
const BITWIG_TOP_BAR: u32 = 76;
const BITWIG_BOTTOM_BAR: u32 = 34;
/// Height of a window title bar, until the real one is known.
const TITLE_GUESS: u32 = 32;

impl Big {
    fn update(&mut self, ctx: &egui::Context, queue: &mut Queue) {
        ctx.request_repaint();
        // Once the window is up, move it into place over Bitwig (the window
        // manager may still be setting it up at first, so keep trying).
        if let Some(t) = self.target {
            if !self.placed && self.tries < 300 {
                if self.tries % 15 == 0 {
                    self.placed = place(TITLE, t);
                }
                self.tries += 1;
            }
        }
        let close = ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::F11));
        if close || self.shared.fs_close.load(Ordering::Acquire) {
            queue.close_window();
            return;
        }
        let Some(gui) = self.shared.gui.lock().unwrap().clone() else {
            queue.close_window();
            return;
        };
        let setter = ParamSetter::new(gui.as_ref());
        if self.shared.learn.load(Ordering::Relaxed) < 0 {
            let count = self.params.track_count.value() as usize;
            handle_typed_keys(ctx, &self.params, &self.shared, count);
        }
        let s = fit_scale(ctx.screen_rect().size());
        apply_scale(ctx, s);
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| draw(ui, &self.params, &self.shared, &setter, s, true));
        });
    }
}

/// The middle of Bitwig's window, between its top and bottom bars.
#[cfg(target_os = "linux")]
fn host_area() -> Option<Area> {
    let x = X::connect()?;
    let (_, g) = x.bitwig()?;
    let h = g.h.checked_sub(BITWIG_TOP_BAR + BITWIG_BOTTOM_BAR)?;
    (h > 200).then_some(Area { x: g.x, y: g.y + BITWIG_TOP_BAR as i32, w: g.w, h })
}

#[cfg(not(target_os = "linux"))]
fn host_area() -> Option<Area> {
    None
}

/// Moves and sizes our window so that, title bar included, it fills `t`, and
/// keeps it in front of Bitwig. Returns true once it's there.
#[cfg(target_os = "linux")]
fn place(title: &str, t: Area) -> bool {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConfigureWindowAux, ConnectionExt, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    let Some(x) = X::connect() else { return true };
    let Some(me) = x.find(|name, _| name == title.as_bytes()) else { return false };
    let Some((bitwig, _)) = x.bitwig() else { return true };
    // Stay in front of Bitwig, like its plugin windows.
    let _ = x.conn.change_property32(PropMode::REPLACE, me, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, &[bitwig]);
    let (left, right, top, bottom) = x.frame_extents(me).unwrap_or((0, 0, TITLE_GUESS, 0));
    let want = Area {
        x: t.x + left as i32,
        y: t.y + top as i32,
        w: t.w.saturating_sub(left + right),
        h: t.h.saturating_sub(top + bottom),
    };
    if let Some(g) = x.geometry(me) {
        if (g.x - want.x).abs() <= 2 && (g.y - want.y).abs() <= 2 && g.w.abs_diff(want.w) <= 2 && g.h.abs_diff(want.h) <= 2 {
            return true;
        }
    }
    // Position given for the frame's top-left (north-west gravity).
    let aux = ConfigureWindowAux::new().x(t.x).y(t.y).width(want.w).height(want.h);
    let _ = x.conn.configure_window(me, &aux);
    let _ = x.conn.flush();
    false
}

#[cfg(not(target_os = "linux"))]
fn place(_title: &str, _t: Area) -> bool {
    true
}

/// A little X11 helper for finding windows and their sizes.
#[cfg(target_os = "linux")]
struct X {
    conn: x11rb::rust_connection::RustConnection,
    root: u32,
}

#[cfg(target_os = "linux")]
impl X {
    fn connect() -> Option<Self> {
        use x11rb::connection::Connection;
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots[screen].root;
        Some(Self { conn, root })
    }

    fn atom(&self, name: &str) -> Option<u32> {
        use x11rb::protocol::xproto::ConnectionExt;
        Some(self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
    }

    fn prop(&self, win: u32, prop: u32, kind: u32, len: u32) -> Option<x11rb::protocol::xproto::GetPropertyReply> {
        use x11rb::protocol::xproto::ConnectionExt;
        self.conn.get_property(false, win, prop, kind, 0, len).ok()?.reply().ok()
    }

    /// The first top-level window whose name and class pass `pick`.
    fn find(&self, pick: impl Fn(&[u8], &[u8]) -> bool) -> Option<u32> {
        self.windows().into_iter().find(|w| pick(&self.name(*w), &self.class(*w)))
    }

    fn windows(&self) -> Vec<u32> {
        use x11rb::protocol::xproto::AtomEnum;
        let Some(list) = self.atom("_NET_CLIENT_LIST") else { return Vec::new() };
        self.prop(self.root, list, AtomEnum::WINDOW.into(), 4096)
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    fn name(&self, win: u32) -> Vec<u8> {
        use x11rb::protocol::xproto::AtomEnum;
        self.prop(win, AtomEnum::WM_NAME.into(), AtomEnum::ANY.into(), 256).map(|r| r.value).unwrap_or_default()
    }

    fn class(&self, win: u32) -> Vec<u8> {
        use x11rb::protocol::xproto::AtomEnum;
        self.prop(win, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into(), 256).map(|r| r.value).unwrap_or_default()
    }

    /// Bitwig's main window (the biggest one of its windows) and where it is.
    fn bitwig(&self) -> Option<(u32, Area)> {
        self.windows()
            .into_iter()
            .filter(|w| String::from_utf8_lossy(&self.class(*w)).to_lowercase().contains("bitwig"))
            .filter_map(|w| Some((w, self.geometry(w)?)))
            .max_by_key(|(_, g)| g.w * g.h)
    }

    /// A window's position on the screen and its size (without the frame).
    fn geometry(&self, win: u32) -> Option<Area> {
        use x11rb::protocol::xproto::ConnectionExt;
        let g = self.conn.get_geometry(win).ok()?.reply().ok()?;
        let p = self.conn.translate_coordinates(win, self.root, 0, 0).ok()?.reply().ok()?;
        Some(Area { x: p.dst_x as i32, y: p.dst_y as i32, w: g.width as u32, h: g.height as u32 })
    }

    /// The window manager's frame around a window: left, right, top, bottom.
    fn frame_extents(&self, win: u32) -> Option<(u32, u32, u32, u32)> {
        use x11rb::protocol::xproto::AtomEnum;
        let v: Vec<u32> = self.prop(win, self.atom("_NET_FRAME_EXTENTS")?, AtomEnum::CARDINAL.into(), 4)?.value32()?.collect();
        (v.len() == 4).then(|| (v[0], v[1], v[2], v[3]))
    }
}

/// The screen's size in pixels.
#[cfg(target_os = "linux")]
fn screen_size() -> Option<(u32, u32)> {
    use x11rb::connection::Connection;
    let (conn, screen) = x11rb::connect(None).ok()?;
    let s = &conn.setup().roots[screen];
    Some((s.width_in_pixels as u32, s.height_in_pixels as u32))
}

#[cfg(not(target_os = "linux"))]
fn screen_size() -> Option<(u32, u32)> {
    None
}
