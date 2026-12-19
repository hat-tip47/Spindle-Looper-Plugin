//! Finding and moving windows on Linux (X11), for the Fullscreen button: it
//! grows Spindle's own plugin window to fill the middle of Bitwig's window,
//! between Bitwig's top bar and bottom bar.

/// A rectangle on the screen, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Bitwig's top bar (tabs, transport, toolbar) and bottom bar (Arrange /
/// Mix / Edit), in pixels at Bitwig's normal size.
const BITWIG_TOP_BAR: u32 = 76;
const BITWIG_BOTTOM_BAR: u32 = 34;

/// What's needed to make the plugin window fill an area.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// The host's window that holds the plugin (the one with the title bar).
    pub window: u32,
    /// Where that window's frame (title bar included) is now.
    pub frame: Area,
    /// The area to fill: Bitwig's middle, or the desktop's work area.
    pub target: Area,
    /// Pixels around the plugin's own area: the window manager's frame plus
    /// anything the host draws around the plugin.
    pub extra_w: u32,
    pub extra_h: u32,
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConfigureWindowAux, ConnectionExt, GetPropertyReply};
    use x11rb::rust_connection::RustConnection;

    struct X {
        conn: RustConnection,
        root: u32,
    }

    impl X {
        fn connect() -> Option<Self> {
            let (conn, screen) = x11rb::connect(None).ok()?;
            let root = conn.setup().roots[screen].root;
            Some(Self { conn, root })
        }

        fn atom(&self, name: &str) -> Option<u32> {
            Some(self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
        }

        fn prop(&self, win: u32, prop: u32, kind: u32, len: u32) -> Option<GetPropertyReply> {
            self.conn.get_property(false, win, prop, kind, 0, len).ok()?.reply().ok()
        }

        fn cardinals(&self, win: u32, name: &str, len: u32) -> Option<Vec<u32>> {
            Some(self.prop(win, self.atom(name)?, AtomEnum::CARDINAL.into(), len)?.value32()?.collect())
        }

        fn windows(&self) -> Vec<u32> {
            let Some(list) = self.atom("_NET_CLIENT_LIST") else { return Vec::new() };
            self.prop(self.root, list, AtomEnum::WINDOW.into(), 4096)
                .and_then(|r| r.value32().map(|v| v.collect()))
                .unwrap_or_default()
        }

        fn class(&self, win: u32) -> String {
            self.prop(win, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into(), 256)
                .map(|r| String::from_utf8_lossy(&r.value).to_lowercase())
                .unwrap_or_default()
        }

        /// A window's position on the screen and its size (without the frame).
        fn geometry(&self, win: u32) -> Option<Area> {
            let g = self.conn.get_geometry(win).ok()?.reply().ok()?;
            let p = self.conn.translate_coordinates(win, self.root, 0, 0).ok()?.reply().ok()?;
            Some(Area { x: p.dst_x as i32, y: p.dst_y as i32, w: g.width as u32, h: g.height as u32 })
        }

        /// The window manager's frame: left, right, top, bottom.
        fn frame_extents(&self, win: u32) -> (u32, u32, u32, u32) {
            match self.cardinals(win, "_NET_FRAME_EXTENTS", 4).as_deref() {
                Some([l, r, t, b]) => (*l, *r, *t, *b),
                _ => (0, 0, 0, 0),
            }
        }

        /// The top-level window (one the window manager knows) that holds `win`.
        fn toplevel(&self, mut win: u32) -> Option<u32> {
            let managed = self.windows();
            for _ in 0..32 {
                if managed.contains(&win) {
                    return Some(win);
                }
                let tree = self.conn.query_tree(win).ok()?.reply().ok()?;
                if tree.parent == self.root || tree.parent == 0 {
                    return None;
                }
                win = tree.parent;
            }
            None
        }
    }

    pub fn layout(parent: u32, plugin_size: (u32, u32)) -> Option<Layout> {
        let x = X::connect()?;
        let window = x.toplevel(parent)?;
        let g = x.geometry(window)?;
        let (l, r, t, b) = x.frame_extents(window);
        let frame = Area { x: g.x - l as i32, y: g.y - t as i32, w: g.w + l + r, h: g.h + t + b };
        // Bitwig's main window: its biggest window that isn't this one.
        let bitwig = x
            .windows()
            .into_iter()
            .filter(|w| *w != window && x.class(*w).contains("bitwig"))
            .filter_map(|w| x.geometry(w))
            .max_by_key(|a| a.w * a.h);
        let target = match bitwig {
            Some(a) if a.h > BITWIG_TOP_BAR + BITWIG_BOTTOM_BAR + 200 => Area {
                x: a.x,
                y: a.y + BITWIG_TOP_BAR as i32,
                w: a.w,
                h: a.h - BITWIG_TOP_BAR - BITWIG_BOTTOM_BAR,
            },
            _ => match x.cardinals(x.root, "_NET_WORKAREA", 4).as_deref() {
                Some([wx, wy, ww, wh]) => Area { x: *wx as i32, y: *wy as i32, w: *ww, h: *wh },
                _ => return None,
            },
        };
        Some(Layout {
            window,
            frame,
            target,
            extra_w: frame.w.saturating_sub(plugin_size.0),
            extra_h: frame.h.saturating_sub(plugin_size.1),
        })
    }

    /// Where a window's frame is now.
    pub fn frame_pos(window: u32) -> Option<(i32, i32)> {
        let x = X::connect()?;
        let g = x.geometry(window)?;
        let (l, _, t, _) = x.frame_extents(window);
        Some((g.x - l as i32, g.y - t as i32))
    }

    /// Asks for a window's frame to be put at `pos`.
    pub fn move_frame(window: u32, pos: (i32, i32)) {
        if let Some(x) = X::connect() {
            let _ = x.conn.configure_window(window, &ConfigureWindowAux::new().x(pos.0).y(pos.1));
            let _ = x.conn.flush();
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;
    pub fn layout(_parent: u32, _plugin_size: (u32, u32)) -> Option<Layout> {
        None
    }
    pub fn frame_pos(_window: u32) -> Option<(i32, i32)> {
        None
    }
    pub fn move_frame(_window: u32, _pos: (i32, i32)) {}
}

pub use imp::{frame_pos, layout, move_frame};
