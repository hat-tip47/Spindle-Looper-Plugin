use nih_plug::prelude::*;
use nih_plug_egui::EguiState;
use std::sync::atomic::{AtomicI8, Ordering};
use std::sync::Arc;

use crate::looper::MAX_TRACKS;

#[derive(Params)]
pub struct TrackParams {
    #[id = "level"]
    pub level: FloatParam,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum AfterRec {
    #[name = "Play"]
    Play,
    #[name = "Overdub"]
    Overdub,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum ClockMode {
    /// Its own clock, like a pedal: the transport is ignored.
    #[name = "Free"]
    Free,
    /// Follows the host: bar-aligned loops that start and stop with it.
    #[name = "Transport"]
    Transport,
}

#[derive(Params)]
pub struct SpParams {
    #[persist = "editor-state-v2"]
    pub editor_state: Arc<EguiState>,

    /// Which note (0 = C … 11 = B, any octave) triggers each control, in
    /// `Func::ALL` order. -1 = not assigned.
    /// Only notes in this octave work the looper, so the rest of a MIDI
    /// keyboard stays free for playing. Octaves are named like Bitwig's (MIDI
    /// note 60 = C3), from -2 to 8. `ANY_OCTAVE` = every octave.
    #[persist = "key-octave"]
    pub key_octave: Arc<AtomicI8>,

    #[persist = "key-recdub"]
    pub key_recdub: Arc<AtomicI8>,
    #[persist = "key-playstop"]
    pub key_playstop: Arc<AtomicI8>,
    #[persist = "key-undo"]
    pub key_undo: Arc<AtomicI8>,
    #[persist = "key-redo"]
    pub key_redo: Arc<AtomicI8>,
    #[persist = "key-clear"]
    pub key_clear: Arc<AtomicI8>,
    #[persist = "key-reverse"]
    pub key_reverse: Arc<AtomicI8>,
    #[persist = "key-half"]
    pub key_half: Arc<AtomicI8>,
    #[persist = "key-multiply"]
    pub key_multiply: Arc<AtomicI8>,
    #[persist = "key-allplay"]
    pub key_allplay: Arc<AtomicI8>,
    #[persist = "key-prev"]
    pub key_prev: Arc<AtomicI8>,
    #[persist = "key-next"]
    pub key_next: Arc<AtomicI8>,

    /// How many tracks are shown and selectable.
    #[id = "tracks"]
    pub track_count: IntParam,
    #[nested(array, group = "Track")]
    pub tracks: [TrackParams; MAX_TRACKS],

    #[id = "loop"]
    pub loop_level: FloatParam,
    #[id = "dry"]
    pub dry_level: FloatParam,
    #[id = "after"]
    pub after_rec: EnumParam<AfterRec>,
    #[id = "clock"]
    pub clock: EnumParam<ClockMode>,
    /// How much of the loop survives each overdub pass.
    #[id = "feedback"]
    pub feedback: FloatParam,
    /// Play/Stop fade times.
    #[id = "fadein"]
    pub fade_in: FloatParam,
    #[id = "fadeout"]
    pub fade_out: FloatParam,
    /// Transport clock: bars of clicks before a new recording (0 = off).
    #[id = "countin"]
    pub count_in: IntParam,
    #[id = "click"]
    pub click_level: FloatParam,
    /// Free clock: a new recording waits until you play.
    #[id = "trigger"]
    pub wait_for_input: BoolParam,
    #[id = "triglevel"]
    pub trigger_level: FloatParam,
}

impl SpParams {
    pub fn keys(&self) -> [&AtomicI8; 11] {
        [
            &self.key_recdub,
            &self.key_playstop,
            &self.key_undo,
            &self.key_redo,
            &self.key_clear,
            &self.key_reverse,
            &self.key_half,
            &self.key_multiply,
            &self.key_allplay,
            &self.key_prev,
            &self.key_next,
        ]
    }

    pub fn key_snapshot(&self) -> [i8; 11] {
        self.keys().map(|k| k.load(Ordering::Relaxed))
    }
}

fn level(name: &str, default_db: f32) -> FloatParam {
    FloatParam::new(
        name,
        util::db_to_gain(default_db),
        FloatRange::Skewed {
            min: util::db_to_gain(-60.0),
            max: util::db_to_gain(6.0),
            factor: FloatRange::gain_skew_factor(-60.0, 6.0),
        },
    )
    .with_smoother(SmoothingStyle::Logarithmic(30.0))
    .with_unit(" dB")
    .with_value_to_string(formatters::v2s_f32_gain_to_db(1))
    .with_string_to_value(formatters::s2v_f32_gain_to_db())
}

/// 0 = no fade (just the usual click-free few milliseconds), up to 20 s.
fn fade_time(name: &str) -> FloatParam {
    FloatParam::new(name, 0.0, FloatRange::Skewed { min: 0.0, max: 20.0, factor: 0.4 })
        .with_value_to_string(Arc::new(|v| if v < 0.05 { "off".into() } else { format!("{v:.1} s") }))
        .with_string_to_value(Arc::new(|t| {
            let t = t.trim().trim_end_matches('s').trim();
            if t.eq_ignore_ascii_case("off") { Some(0.0) } else { t.parse().ok() }
        }))
}

impl Default for SpParams {
    fn default() -> Self {
        // Default keys match Bitwig's computer-keyboard piano: A S D F G H,
        // Y (half speed), E (multiply), T (all play/stop), U and J (previous/next track).
        Self {
            editor_state: EguiState::from_size(780, 470),
            key_octave: Arc::new(AtomicI8::new(DEFAULT_OCTAVE)),
            key_recdub: Arc::new(AtomicI8::new(0)),   // C  = A
            key_playstop: Arc::new(AtomicI8::new(2)), // D  = S
            key_undo: Arc::new(AtomicI8::new(4)),     // E  = D
            key_redo: Arc::new(AtomicI8::new(5)),     // F  = F
            key_clear: Arc::new(AtomicI8::new(7)),    // G  = G
            key_reverse: Arc::new(AtomicI8::new(9)),  // A  = H
            key_half: Arc::new(AtomicI8::new(8)),     // G# = Y
            key_multiply: Arc::new(AtomicI8::new(3)), // D# = E
            key_allplay: Arc::new(AtomicI8::new(6)),  // F# = T
            key_prev: Arc::new(AtomicI8::new(10)),    // A# = U
            key_next: Arc::new(AtomicI8::new(11)),    // B  = J
            track_count: IntParam::new("Tracks", 5, IntRange::Linear { min: 1, max: MAX_TRACKS as i32 }),
            tracks: std::array::from_fn(|_| TrackParams { level: level("Level", 0.0) }),
            loop_level: level("Loop Level", 0.0),
            dry_level: level("Dry Level", 0.0),
            after_rec: EnumParam::new("After Recording", AfterRec::Play),
            clock: EnumParam::new("Clock", ClockMode::Free),
            feedback: FloatParam::new("Feedback", 1.0, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit("%")
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            fade_in: fade_time("Fade In"),
            fade_out: fade_time("Fade Out"),
            count_in: IntParam::new("Count-in", 2, IntRange::Linear { min: 0, max: 4 })
                .with_value_to_string(Arc::new(|v| match v {
                    0 => "off".into(),
                    1 => "1 bar".into(),
                    n => format!("{n} bars"),
                }))
                .with_string_to_value(Arc::new(|t| {
                    let t = t.trim();
                    if t.eq_ignore_ascii_case("off") { Some(0) } else { t.split_whitespace().next()?.parse().ok() }
                })),
            click_level: level("Click Level", -12.0),
            wait_for_input: BoolParam::new("Wait For Input", true),
            trigger_level: FloatParam::new("Trigger Level", -40.0, FloatRange::Linear { min: -60.0, max: -6.0 })
                .with_unit(" dB")
                .with_step_size(1.0),
        }
    }
}

pub const ANY_OCTAVE: i8 = -3;
pub const MIN_OCTAVE: i8 = -2;
pub const MAX_OCTAVE: i8 = 8;
/// C1: the lowest octave of a 61-key keyboard.
pub const DEFAULT_OCTAVE: i8 = 1;

/// The octave a MIDI note is in, named like Bitwig's (60 = C3).
pub fn octave_of(note: u8) -> i8 {
    (note / 12) as i8 - 2
}

pub fn octave_text(oct: i8) -> String {
    if oct == ANY_OCTAVE {
        "any octave".into()
    } else {
        let lo = (oct as i32 + 2) * 12;
        format!("C{oct}–B{oct} (notes {lo}–{})", (lo + 11).min(127))
    }
}

const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
/// Bitwig's computer-keyboard piano layout, one letter per note.
const LETTERS: [&str; 12] = ["A", "W", "S", "E", "D", "F", "T", "G", "Y", "H", "U", "J"];

pub fn note_name(pc: i8) -> &'static str {
    NAMES.get(pc as usize).copied().unwrap_or("–")
}

pub fn key_letter(pc: i8) -> &'static str {
    LETTERS.get(pc as usize).copied().unwrap_or("–")
}

/// Letter on the laptop keyboard → note, for when the plugin window has focus.
pub fn letter_to_pc(letter: &str) -> Option<i8> {
    LETTERS.iter().position(|l| l.eq_ignore_ascii_case(letter)).map(|p| p as i8)
}
