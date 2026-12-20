//! The window: the tracks, pedal buttons, key assignments, levels. Drag the
//! corner to resize it: the layout scales to fit.

use crate::engine::{Cmd, State};
use crate::looper::{Action, Func};
use crate::params::{
    key_letter, letter_to_pc, note_name, octave_text, ClockMode, SpParams, ANY_OCTAVE, DEFAULT_OCTAVE, MAX_OCTAVE,
    MIN_OCTAVE,
};
use crate::{x11win, Shared};
use nih_plug::prelude::*;
use nih_plug_egui::{create_egui_editor, egui, resizable_window::ResizableWindow, widgets::ParamSlider};
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub fn state_look(s: State) -> (&'static str, egui::Color32) {
    match s {
        State::Empty => ("EMPTY", egui::Color32::GRAY),
        State::Recording => ("RECORDING", egui::Color32::from_rgb(230, 60, 50)),
        State::Playing => ("PLAYING", egui::Color32::from_rgb(70, 200, 90)),
        State::Overdubbing => ("OVERDUB", egui::Color32::from_rgb(240, 160, 40)),
        State::Stopped => ("STOPPED", egui::Color32::from_rgb(120, 150, 220)),
        State::Muted => ("MUTED", egui::Color32::from_rgb(110, 110, 130)),
    }
}

/// The size the layout is designed for. Bigger or smaller windows scale it.
pub const BASE_W: f32 = 780.0;
pub const BASE_H: f32 = 470.0;

/// How much to scale the layout so all of it fits a window this size.
pub fn fit_scale(size: egui::Vec2) -> f32 {
    (size.x / BASE_W).min(size.y / BASE_H).clamp(0.6, 4.0)
}

/// Makes text, spacing and controls `s` times their normal size.
pub fn apply_scale(ctx: &egui::Context, s: f32) {
    let id = egui::Id::new("spindle-scale");
    if ctx.data(|d| d.get_temp::<f32>(id)) == Some(s) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id, s));
    let mut style = egui::Style::default();
    for font in style.text_styles.values_mut() {
        font.size *= s;
    }
    let sp = &mut style.spacing;
    sp.item_spacing *= s;
    sp.button_padding *= s;
    sp.interact_size *= s;
    sp.indent *= s;
    sp.slider_width *= s;
    sp.combo_width *= s;
    sp.text_edit_width *= s;
    sp.icon_width *= s;
    sp.icon_width_inner *= s;
    sp.icon_spacing *= s;
    sp.tooltip_width *= s;
    sp.scroll.bar_width *= s;
    ctx.set_style(style);
}

pub fn create(params: Arc<SpParams>, shared: Arc<Shared>) -> Option<Box<dyn Editor>> {
    create_egui_editor(
        params.editor_state.clone(),
        WinState::default(),
        |_, _| {},
        move |ctx, setter, win| {
            ctx.request_repaint(); // keep the position bars moving
            if shared.learn.load(Ordering::Relaxed) < 0 {
                let count = params.track_count.value() as usize;
                handle_typed_keys(ctx, &params, &shared, count);
            }
            let (w, h) = params.editor_state.size();
            let s = fit_scale(egui::vec2(w as f32, h as f32));
            apply_scale(ctx, s);
            win.keep_placing(&params);
            let mut toggle = ctx.input(|i| i.key_pressed(egui::Key::F11));
            let egui_state = params.editor_state.clone();
            ResizableWindow::new("spindle").min_size(egui::vec2(560.0, 300.0)).show(ctx, egui_state.as_ref(), |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| toggle |= draw(ui, &params, &shared, setter, s, win.big));
            });
            if toggle {
                win.toggle(&params);
            }
        },
    )
}

/// Fullscreen: Spindle's own window grown to fill the middle of Bitwig (or
/// the screen), and back again. Only ever the one window.
#[derive(Default)]
struct WinState {
    big: bool,
    /// The window's size and position to go back to.
    restore: Option<((u32, u32), Option<(i32, i32)>)>,
    /// The host's window, and where its frame should go (moved once the
    /// host has resized it; retried for a moment).
    placing: Option<(u32, (i32, i32), u32)>,
    window: Option<u32>,
}

impl WinState {
    fn toggle(&mut self, params: &SpParams) {
        let state = &params.editor_state;
        if self.big {
            let (size, pos) = self.restore.take().unwrap_or(((BASE_W as u32, BASE_H as u32), None));
            state.set_requested_size(size);
            if let (Some(w), Some(p)) = (self.window, pos) {
                self.placing = Some((w, p, 0));
            }
            self.big = false;
            return;
        }
        let size = state.size();
        let Some(l) = state.parent_window().and_then(|p| x11win::layout(p, size)) else {
            // Can't see the windows (not on Linux/X11): just make it big.
            self.restore = Some((size, None));
            state.set_requested_size(((size.0 as f32 * 1.6) as u32, (size.1 as f32 * 1.6) as u32));
            self.big = true;
            return;
        };
        self.restore = Some((size, Some((l.frame.x, l.frame.y))));
        self.window = Some(l.window);
        let w = l.target.w.saturating_sub(l.extra_w).max(560);
        let h = l.target.h.saturating_sub(l.extra_h).max(300);
        state.set_requested_size((w, h));
        self.placing = Some((l.window, (l.target.x, l.target.y), 0));
        self.big = true;
    }

    /// Moves the window into place once the host has resized it.
    fn keep_placing(&mut self, _params: &SpParams) {
        let Some((win, pos, tries)) = self.placing else { return };
        if tries % 6 == 0 {
            if x11win::frame_pos(win).is_some_and(|p| (p.0 - pos.0).abs() <= 2 && (p.1 - pos.1).abs() <= 2) {
                if tries > 0 {
                    self.placing = None;
                    return;
                }
            } else {
                x11win::move_frame(win, pos);
            }
        }
        self.placing = (tries < 90).then_some((win, pos, tries + 1));
    }
}

/// The whole layout, `s` times its normal size. Returns true if Fullscreen
/// was clicked.
fn draw(ui: &mut egui::Ui, params: &Arc<SpParams>, shared: &Arc<Shared>, setter: &ParamSetter, s: f32, big: bool) -> bool {
        let mut fullscreen = false;
        let count = params.track_count.value() as usize;
        let selected = shared.looper.selected.load(Ordering::Relaxed) as usize;
        let base_len = shared.looper.base_len.load(Ordering::Relaxed) as f32;
        let sync = shared.looper.sync.load(Ordering::Relaxed);
        let host_playing = shared.looper.host_playing.load(Ordering::Relaxed);
        let bar_len = shared.looper.bar_len.load(Ordering::Relaxed) as f32;
        let armed = shared.looper.armed.load(Ordering::Relaxed);
        let cued = shared.looper.cued.load(Ordering::Relaxed);
        let counting = shared.looper.counting.load(Ordering::Relaxed);
        let count_beats = shared.looper.count_beats.load(Ordering::Relaxed);
        let listening = shared.looper.listening.load(Ordering::Relaxed);
        let learning = shared.learn.load(Ordering::Relaxed);
        let push = |a: Action| {
            let _ = shared.actions.push(a);
        };

        let sel = &shared.tracks[selected.min(shared.tracks.len() - 1)];
        let (text, color) = state_look(State::from_u8(sel.state.load(Ordering::Relaxed)));
        let sr = sel.sr.load(Ordering::Relaxed).max(1) as f32;

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Spindle Looper Plugin").size(18.0 * s).strong());
            ui.add_space(8.0 * s);
            ui.label(egui::RichText::new(format!("Track {}", selected + 1)).size(20.0 * s).strong());
            ui.label(egui::RichText::new(text).size(20.0 * s).strong().color(color));
            ui.add_space(8.0 * s);
            if sync && bar_len > 0.0 {
                let t = if host_playing { "▶" } else { "■ waiting for transport" };
                ui.label(format!("{t}   1 bar = {:.2} s", bar_len / sr));
            } else if sync {
                ui.label(if host_playing { "▶" } else { "■ waiting for transport" });
            } else if base_len > 0.0 {
                ui.label(format!("loop {:.2} s", base_len / sr));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, tip) = if big {
                    ("Exit Fullscreen", "Back to the normal size (F11)")
                } else {
                    ("Fullscreen", "Fill Bitwig's window between its top and bottom bars (F11)")
                };
                if ui.add(egui::Button::new(egui::RichText::new(label).strong())).on_hover_text(tip).clicked() {
                    fullscreen = true;
                }
                for f in Func::ALL[Func::PEDALS..].iter().rev() {
                    if ui.button(f.label()).clicked() {
                        push(Action::Func(*f));
                    }
                }
                ui.add_space(8.0 * s);
                // The clock switch: free running, or locked to Bitwig's transport.
                let (text, color, tip, next) = if sync {
                    ("⏵ TRANSPORT", egui::Color32::from_rgb(90, 170, 240),
                     "Locked to Bitwig: recordings start on the next bar and last whole bars, \
                      loops start and stop with the transport. Click to run free.",
                     ClockMode::Free)
                } else {
                    ("⟳ FREE", egui::Color32::from_rgb(200, 200, 200),
                     "Runs on its own clock, ignoring Bitwig's transport. Click to lock to it.",
                     ClockMode::Transport)
                };
                let b = egui::Button::new(egui::RichText::new(text).strong().color(color))
                    .min_size(egui::vec2(110.0 * s, 22.0 * s));
                if ui.add(b).on_hover_text(tip).clicked() {
                    setter.begin_set_parameter(&params.clock);
                    setter.set_parameter(&params.clock, next);
                    setter.end_set_parameter(&params.clock);
                }
            });
        });

        ui.horizontal(|ui| {
            for f in &Func::ALL[..Func::PEDALS] {
                let b = egui::Button::new(egui::RichText::new(f.label()).size(13.0 * s))
                    .min_size(egui::vec2(72.0 * s, 30.0 * s));
                if ui.add(b).clicked() {
                    push(Action::Func(*f));
                }
            }
        });
        ui.add_space(4.0 * s);

        egui::Grid::new("tracks").num_columns(5).spacing([8.0 * s, 4.0 * s]).show(ui, |ui| {
            for i in 0..count.min(shared.tracks.len()) {
                let st = &shared.tracks[i];
                let state = State::from_u8(st.state.load(Ordering::Relaxed));
                let (text, color) = state_look(state);
                let len = st.len.load(Ordering::Relaxed) as f32;
                let pos = st.pos.load(Ordering::Relaxed) as f32;

                let num = egui::RichText::new(format!(" {} ", i + 1)).size(15.0 * s).strong();
                if ui.add(egui::SelectableLabel::new(i == selected, num)).clicked() {
                    push(Action::Select(i as u8));
                }

                let waiting = st.waiting.load(Ordering::Relaxed);
                let bit = 1u8 << i;
                let mut label: String = if counting & bit != 0 {
                    format!("COUNT IN {count_beats}")
                } else if armed & bit != 0 {
                    "NEXT BAR…".into()
                } else if listening & bit != 0 {
                    "PLAY TO START".into()
                } else if cued & bit != 0 {
                    "CUED".into()
                } else if waiting {
                    "FINISHING".into()
                } else if st.multiplying.load(Ordering::Relaxed) {
                    "MULTIPLY".into()
                } else if st.fading.load(Ordering::Relaxed) {
                    if matches!(state, State::Stopped | State::Muted) { "FADING OUT" } else { "FADING IN" }.into()
                } else {
                    text.into()
                };
                if st.reverse.load(Ordering::Relaxed) {
                    label.push_str(" ◀");
                }
                if st.half.load(Ordering::Relaxed) {
                    label.push_str(" ½");
                }
                ui.add_sized([95.0 * s, 18.0 * s], egui::Label::new(egui::RichText::new(label).strong().color(color)));

                let frac = if state == State::Recording || len == 0.0 { 0.0 } else { pos / len };
                let secs = if state == State::Recording { pos / sr } else { len / sr };
                let mut info = if secs > 0.0 { format!("{secs:.1} s") } else { String::new() };
                if sync && bar_len > 0.0 && len > 0.0 {
                    let bars = (len / bar_len).round();
                    info.push_str(&format!("  {bars} bar{}", if bars == 1.0 { "" } else { "s" }));
                } else if base_len > 0.0 && len > 0.0 {
                    info.push_str(&format!("  ×{}", (len / base_len).round()));
                }
                let dubs = st.layers.load(Ordering::Relaxed);
                if dubs > 0 {
                    info.push_str(&format!("  {dubs} dubs"));
                }
                ui.add(egui::ProgressBar::new(frac).desired_width(170.0 * s).fill(color).text(info));

                ui.horizontal(|ui| {
                    for (label, cmd) in [
                        ("Rec", Cmd::RecDub),
                        ("Play", Cmd::PlayStop),
                        ("Undo", Cmd::Undo),
                        ("Rev", Cmd::Reverse),
                        ("½", Cmd::HalfSpeed),
                        ("×", Cmd::Multiply),
                        ("Clear", Cmd::Clear),
                    ] {
                        if ui.small_button(label).clicked() {
                            push(Action::Track(i as u8, cmd));
                        }
                    }
                });

                ui.add(ParamSlider::for_param(&params.tracks[i].level, setter).with_width(110.0 * s));
                ui.end_row();
            }
        });
        ui.add_space(4.0 * s);

        egui::Grid::new("settings").num_columns(4).spacing([10.0 * s, 4.0 * s]).show(ui, |ui| {
            ui.label(params.track_count.name());
            ui.add(ParamSlider::for_param(&params.track_count, setter).with_width(150.0 * s));
            ui.label(params.after_rec.name());
            ui.add(ParamSlider::for_param(&params.after_rec, setter).with_width(150.0 * s));
            ui.end_row();
            ui.label(params.dry_level.name());
            ui.add(ParamSlider::for_param(&params.dry_level, setter).with_width(150.0 * s));
            ui.label(params.loop_level.name());
            ui.add(ParamSlider::for_param(&params.loop_level, setter).with_width(150.0 * s));
            ui.end_row();
            ui.label(params.feedback.name()).on_hover_text(
                "While overdubbing, the existing loop fades to this much on every pass. \
                 100% = nothing fades (normal). Lower = older layers die away like a tape loop.",
            );
            ui.add(ParamSlider::for_param(&params.feedback, setter).with_width(150.0 * s));
            ui.label("");
            ui.label("");
            ui.end_row();
            // How a new recording starts depends on the clock.
            if sync {
                ui.label(params.count_in.name()).on_hover_text(
                    "Locked to Bitwig: Rec waits for the next bar, clicks this many bars, then records. \
                     Off = start on the next bar line.",
                );
                ui.add(ParamSlider::for_param(&params.count_in, setter).with_width(150.0 * s));
                ui.label(params.click_level.name());
                ui.add(ParamSlider::for_param(&params.click_level, setter).with_width(150.0 * s));
            } else {
                let mut on = params.wait_for_input.value();
                let r = ui.checkbox(&mut on, params.wait_for_input.name()).on_hover_text(
                    "Free clock: after you press Rec on an empty track, recording waits for your first note, \
                     so the loop starts exactly when you do.",
                );
                if r.changed() {
                    setter.begin_set_parameter(&params.wait_for_input);
                    setter.set_parameter(&params.wait_for_input, on);
                    setter.end_set_parameter(&params.wait_for_input);
                }
                let peak = f32::from_bits(shared.looper.input_peak.load(Ordering::Relaxed));
                let db = if peak > 0.0 { 20.0 * peak.log10() } else { -100.0 };
                let thr = params.trigger_level.value();
                ui.label(params.trigger_level.name()).on_hover_text(
                    "Recording starts the moment your input gets this loud. The bar shows your input: \
                     set the level just above the hum you get when not playing.",
                );
                ui.horizontal(|ui| {
                    ui.add(ParamSlider::for_param(&params.trigger_level, setter).with_width(110.0 * s));
                    let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
                    let col = if db >= thr { egui::Color32::from_rgb(90, 200, 90) } else { egui::Color32::GRAY };
                    ui.add(egui::ProgressBar::new(frac).desired_width(60.0 * s).fill(col));
                });
            }
            ui.end_row();
            ui.label(params.fade_in.name())
                .on_hover_text("Play/Stop brings a track in gradually over this time. Off = straight in.");
            ui.add(ParamSlider::for_param(&params.fade_in, setter).with_width(150.0 * s));
            ui.label(params.fade_out.name())
                .on_hover_text("Play/Stop fades a track out over this time. Press Play/Stop again during the fade to bring it back.");
            ui.add(ParamSlider::for_param(&params.fade_out, setter).with_width(150.0 * s));
            ui.end_row();
        });

        // Which octave of a MIDI keyboard works the looper.
        let oct = params.key_octave.load(Ordering::Relaxed);
        let last = shared.last_note.load(Ordering::Relaxed);
        ui.horizontal(|ui| {
            ui.label("Key Octave").on_hover_text(
                "Only keys in this octave work the looper; the rest of a MIDI keyboard plays as normal. \
                 Teaching a key (in the Keys list) also moves it to the octave you pressed.",
            );
            let any = oct == ANY_OCTAVE;
            if ui.add_enabled(!any && oct > MIN_OCTAVE, egui::Button::new(" − ")).clicked() {
                params.key_octave.store(oct - 1, Ordering::Relaxed);
            }
            ui.label(egui::RichText::new(octave_text(oct)).strong());
            if ui.add_enabled(!any && oct < MAX_OCTAVE, egui::Button::new(" + ")).clicked() {
                params.key_octave.store(oct + 1, Ordering::Relaxed);
            }
            let mut any_now = any;
            if ui.checkbox(&mut any_now, "Any octave").on_hover_text(
                "Every octave works the looper: handy with the laptop keyboard, \
                 whatever octave Bitwig's keyboard is set to.",
            ).changed() {
                let v = if any_now {
                    ANY_OCTAVE
                } else if last >= 0 {
                    (last / 12) - 2
                } else {
                    DEFAULT_OCTAVE
                };
                params.key_octave.store(v, Ordering::Relaxed);
            }
        });

        let heard = if last >= 0 {
            let o = (last / 12) - 2;
            let outside = oct != ANY_OCTAVE && o != oct;
            format!(
                "Keys   (last note received: {}{}{})",
                note_name(last % 12),
                o,
                if outside { ", outside the key octave" } else { "" }
            )
        } else {
            "Keys   (no notes received yet)".to_string()
        };
        egui::CollapsingHeader::new(heard).id_salt("keys").default_open(false).show(ui, |ui| {
            egui::Grid::new("keys").num_columns(6).spacing([10.0 * s, 3.0 * s]).show(ui, |ui| {
                for (i, (f, key)) in Func::ALL.iter().zip(params.keys()).enumerate() {
                    let pc = key.load(Ordering::Relaxed);
                    ui.label(f.label());
                    if learning == i as i8 {
                        if ui.button("press a key…").clicked() {
                            shared.learn.store(-1, Ordering::Relaxed);
                        }
                    } else {
                        let txt = if pc >= 0 {
                            let o = if oct == ANY_OCTAVE { String::new() } else { oct.to_string() };
                            format!("{} ({}{o})", key_letter(pc), note_name(pc))
                        } else {
                            "not set".to_string()
                        };
                        if ui.button(txt).on_hover_text("Click, then press a key to change it").clicked() {
                            shared.learn.store(i as i8, Ordering::Relaxed);
                        }
                    }
                    if i % 3 == 2 {
                        ui.end_row();
                    }
                }
            });
            ui.small("Click a key to change it. With this window focused you can also type the letters, and use 1-8 or the up/down arrows to pick a track.");
        });
        fullscreen
}

/// Keys pressed while a Spindle window has focus: the same letters as
/// Bitwig's keyboard piano, 1-8 to pick a track, and the up/down arrows.
pub fn handle_typed_keys(ctx: &egui::Context, params: &SpParams, shared: &Shared, count: usize) {
    let push = |a: Action| {
        let _ = shared.actions.push(a);
    };
    let typed: Vec<String> = ctx.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    });
    let keys = params.key_snapshot();
    let (up, down) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown)));
    if up {
        push(Action::Func(Func::PrevTrack));
    }
    if down {
        push(Action::Func(Func::NextTrack));
    }
    for t in typed {
        if let Some(d) = t.chars().next().and_then(|c| c.to_digit(10)) {
            if d >= 1 && d as usize <= count {
                push(Action::Select(d as u8 - 1));
            }
        } else if let Some(pc) = letter_to_pc(&t) {
            if let Some(i) = keys.iter().position(|k| *k == pc) {
                push(Action::Func(Func::ALL[i]));
            }
        }
    }
}
