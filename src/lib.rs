//! Spindle: a looper pedal you play from your laptop keyboard. It runs on
//! its own clock, ignoring Bitwig's transport like a real pedal, or, if you
//! switch it to Transport, locks its loops to Bitwig's bars.

use crossbeam_queue::ArrayQueue;
use nih_plug::prelude::*;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
use std::sync::Arc;

#[cfg(target_os = "linux")]
mod compat;
mod editor;
pub mod engine;
mod fullscreen;
pub mod looper;
mod params;

use engine::{Memory, Status};
use looper::{Action, Func, Looper, LooperStatus, MAX_TRACKS};
use params::{octave_of, AfterRec, ClockMode, SpParams, ANY_OCTAVE};

/// Things the window and the audio thread share.
pub struct Shared {
    pub tracks: Vec<Arc<Status>>,
    pub looper: Arc<LooperStatus>,
    /// Button presses from the window.
    pub actions: ArrayQueue<Action>,
    /// Control waiting for a key (index into Func::ALL), or -1.
    pub learn: AtomicI8,
    /// Last note received (MIDI number), or -1.
    pub last_note: AtomicI8,
    /// The fullscreen view is open / should close (the plugin is going away).
    pub fs_open: AtomicBool,
    pub fs_close: AtomicBool,
    /// The host connection, for the big window to change settings with.
    pub gui: editor::GuiSlot,
}

pub struct Spindle {
    params: Arc<SpParams>,
    shared: Arc<Shared>,
    looper: Looper,
    quit: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Default for Spindle {
    fn default() -> Self {
        let looper = Looper::new();
        Self {
            params: Arc::new(SpParams::default()),
            shared: Arc::new(Shared {
                tracks: looper.track_status(),
                looper: looper.status.clone(),
                actions: ArrayQueue::new(64),
                learn: AtomicI8::new(-1),
                last_note: AtomicI8::new(-1),
                fs_open: AtomicBool::new(false),
                fs_close: AtomicBool::new(false),
                gui: std::sync::Mutex::new(None),
            }),
            looper,
            quit: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }
}

impl Drop for Spindle {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
        self.shared.fs_close.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Spindle {
    fn note_on(&mut self, note: u8) {
        self.shared.last_note.store(note as i8, Ordering::Relaxed);
        let pc = (note % 12) as i8;
        let octave = &self.params.key_octave;
        let in_octave = {
            let o = octave.load(Ordering::Relaxed);
            o == ANY_OCTAVE || o == octave_of(note)
        };
        let learn = self.shared.learn.load(Ordering::Relaxed);
        if learn < 0 && !in_octave {
            return; // a note for playing, not for the looper
        }
        self.shared.learn.store(-1, Ordering::Relaxed);
        let keys = self.params.keys();
        if learn >= 0 {
            // Teaching a key also moves the key octave to where it was pressed.
            if octave.load(Ordering::Relaxed) != ANY_OCTAVE {
                octave.store(octave_of(note), Ordering::Relaxed);
            }
            for k in keys {
                if k.load(Ordering::Relaxed) == pc {
                    k.store(-1, Ordering::Relaxed);
                }
            }
            keys[learn as usize].store(pc, Ordering::Relaxed);
        } else if let Some(i) = keys.iter().position(|k| k.load(Ordering::Relaxed) == pc) {
            self.looper.func(Func::ALL[i]);
        }
    }
}

impl Plugin for Spindle {
    const NAME: &'static str = "Spindle Looper Plugin";
    const VENDOR: &'static str = "Personal";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    const MIDI_INPUT: MidiConfig = MidiConfig::Basic;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        editor::create(self.params.clone(), self.shared.clone())
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        self.looper.prepare(buffer_config.sample_rate);
        if self.worker.is_none() {
            let mems = self.looper.memories();
            mems.iter().for_each(|m| m.service()); // have the first spares ready straight away
            self.worker = Some(Memory::spawn_worker(mems, self.quit.clone()));
        }
        true
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        self.looper.count = self.params.track_count.value() as usize;
        self.looper.set_feedback(self.params.feedback.value());
        let fade = |v: f32| if v < 0.05 { 0.0 } else { v };
        self.looper.set_fades(fade(self.params.fade_in.value()), fade(self.params.fade_out.value()));
        self.looper.set_rec_then_dub(self.params.after_rec.value() == AfterRec::Overdub);

        let t = context.transport();
        let sync = self.params.clock.value() == ClockMode::Transport;
        let (pos, bar_len) = match (t.tempo, t.pos_beats()) {
            (Some(tempo), Some(beats)) if tempo > 1.0 => {
                let beat = 60.0 / tempo * t.sample_rate as f64;
                let num = t.time_sig_numerator.filter(|n| *n > 0).unwrap_or(4) as f64;
                let den = t.time_sig_denominator.filter(|d| *d > 0).unwrap_or(4) as f64;
                ((beats * beat).round() as i64, (num * 4.0 / den * beat).round() as usize)
            }
            _ => (t.pos_samples().unwrap_or(0), 0),
        };
        self.looper.set_host(sync, t.playing, pos, bar_len);
        while let Some(a) = self.shared.actions.pop() {
            self.looper.action(a);
        }

        let mut next_event = context.next_event();
        for (i, mut frame) in buffer.iter_samples().enumerate() {
            while let Some(event) = next_event {
                if event.timing() > i as u32 {
                    break;
                }
                if let NoteEvent::NoteOn { note, .. } = event {
                    self.note_on(note);
                }
                next_event = context.next_event();
            }

            let channels = frame.len();
            let inp = if channels >= 2 {
                [*frame.get_mut(0).unwrap(), *frame.get_mut(1).unwrap()]
            } else {
                let x = *frame.get_mut(0).unwrap();
                [x, x]
            };
            let levels: [f32; MAX_TRACKS] = std::array::from_fn(|k| self.params.tracks[k].level.smoothed.next());
            let out = self.looper.process_frame(inp, &levels);
            let dry = self.params.dry_level.smoothed.next();
            let wet = self.params.loop_level.smoothed.next();
            if channels >= 2 {
                for (ch, s) in frame.iter_mut().enumerate() {
                    let c = ch.min(1);
                    *s = inp[c] * dry + out[c] * wet;
                }
            } else {
                *frame.get_mut(0).unwrap() = inp[0] * dry + (out[0] + out[1]) * 0.5 * wet;
            }
        }

        self.looper.publish();
        // Never let the host put us to sleep: the loop keeps playing on its own.
        ProcessStatus::KeepAlive
    }
}

impl ClapPlugin for Spindle {
    const CLAP_ID: &'static str = "personal.spindle";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("Looper pedal played from the computer keyboard, free-running or locked to the transport");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] =
        &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Mono, ClapFeature::Utility];
}

impl Vst3Plugin for Spindle {
    const VST3_CLASS_ID: [u8; 16] = *b"SpindleLoopPersn";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Tools];
}

nih_export_clap!(Spindle);
nih_export_vst3!(Spindle);

#[cfg(test)]
mod tests {
    use super::*;
    use engine::State;

    /// Only notes in the key octave (C1 by default) work the looper;
    /// "any octave" brings back every octave; teaching a key moves the octave.
    #[test]
    fn key_octave() {
        let mut s = Spindle::default();
        s.looper.prepare(1000.0);
        s.looper.memories().iter().for_each(|m| m.service());
        let state = |s: &Spindle| s.looper.tracks[0].state();

        s.note_on(60); // C3: outside C1, just a note to play
        assert_eq!(state(&s), State::Empty);
        assert_eq!(s.shared.last_note.load(Ordering::Relaxed), 60, "still shown as received");
        s.note_on(36); // C1: Record
        assert_eq!(state(&s), State::Recording);
        s.looper.tracks[0].command(engine::Cmd::Clear);

        s.params.key_octave.store(params::ANY_OCTAVE, Ordering::Relaxed);
        s.note_on(84); // C5 works in any octave
        assert_eq!(state(&s), State::Recording);
        s.looper.tracks[0].command(engine::Cmd::Clear);

        // Teach Record to D4 (note 74): the key octave follows.
        s.params.key_octave.store(1, Ordering::Relaxed);
        s.shared.learn.store(0, Ordering::Relaxed);
        s.note_on(74);
        assert_eq!(s.params.key_octave.load(Ordering::Relaxed), 4);
        assert_eq!(s.params.key_recdub.load(Ordering::Relaxed), 2);
        s.note_on(38); // D1 no longer does anything
        assert_eq!(state(&s), State::Empty);
        s.note_on(74);
        assert_eq!(state(&s), State::Recording);
    }
}

#[cfg(test)]
mod window_check {
    use super::*;

    /// Stands in for the host in tests.
    struct NoHost;
    impl GuiContext for NoHost {
        fn plugin_api(&self) -> PluginApi {
            PluginApi::Clap
        }
        fn request_resize(&self) -> bool {
            false
        }
        unsafe fn raw_begin_set_parameter(&self, _: ParamPtr) {}
        unsafe fn raw_set_parameter_normalized(&self, _: ParamPtr, _: f32) {}
        unsafe fn raw_end_set_parameter(&self, _: ParamPtr) {}
        fn get_state(&self) -> PluginState {
            unimplemented!()
        }
        fn set_state(&self, _: PluginState) {}
    }

    /// Opens the big window for a few seconds (run by hand: it shows a window).
    #[test]
    #[ignore]
    fn fullscreen_window_opens_and_closes() {
        let s = Spindle::default();
        *s.shared.gui.lock().unwrap() = Some(Arc::new(NoHost));
        fullscreen::toggle(s.params.clone(), s.shared.clone());
        std::thread::sleep(std::time::Duration::from_secs(4));
        assert!(s.shared.fs_open.load(Ordering::Acquire), "window open");
        s.shared.fs_close.store(true, Ordering::Release);
        std::thread::sleep(std::time::Duration::from_millis(800));
        assert!(!s.shared.fs_open.load(Ordering::Acquire), "window closed");
    }
}
