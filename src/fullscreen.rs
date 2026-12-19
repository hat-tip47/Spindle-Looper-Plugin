//! The big window: the same layout as the plugin window, in a window of its
//! own that fills the screen (the desktop's own bars stay visible), scaled up
//! so everything fits. Its title bar has the usual minimise and close buttons;
//! Esc or F11 closes it too. The laptop keys work the looper directly while it
//! has focus.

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
        // Ask for the whole screen; the window manager fits it between the
        // desktop's bars (maximised).
        let (w, h) = screen_size().unwrap_or((1280, 800));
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
            Big { params, shared },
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
}

impl Big {
    fn update(&mut self, ctx: &egui::Context, queue: &mut Queue) {
        ctx.request_repaint();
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
