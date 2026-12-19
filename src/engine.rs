//! The looper itself, kept apart from the plugin code so it can be tested
//! offline.
//!
//! Each overdub pass goes into its own layer, so undo removes exactly that
//! pass and redo brings it back. The audio thread never allocates or frees
//! memory: a background worker fills `Memory::pool` with empty layers and
//! frees whatever the audio thread drops into `Memory::trash`.

use crossbeam_queue::ArrayQueue;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Longest loop the first recording can make.
pub const MAX_SECONDS: f32 = 180.0;
/// Overdub passes kept separately for undo. Older passes merge into the base loop.
pub const UNDO_DEPTH: usize = 32;
/// Empty layers the worker keeps ready.
const POOL_TARGET: usize = 3;
/// Ramp used to start/stop playback, overdub punch-in/out and undo/redo.
const FADE_MS: f32 = 6.0;
/// Crossfade that hides the join where the loop wraps around.
const SEAM_MS: f32 = 12.0;
/// A loop shorter than this is treated as an accidental double press.
const MIN_LOOP_MS: f32 = 60.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    RecDub,
    PlayStop,
    Undo,
    Redo,
    Clear,
    Reverse,
    HalfSpeed,
    Multiply,
}

impl Cmd {

    pub fn label(self) -> &'static str {
        match self {
            Cmd::RecDub => "Record / Overdub",
            Cmd::PlayStop => "Play / Stop",
            Cmd::Undo => "Undo",
            Cmd::Redo => "Redo",
            Cmd::Clear => "Clear",
            Cmd::Reverse => "Reverse",
            Cmd::HalfSpeed => "Half Speed",
            Cmd::Multiply => "Multiply",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum State {
    Empty = 0,
    Recording,
    Playing,
    Overdubbing,
    Stopped,
    /// Silent but still running in time with the other tracks.
    Muted,
}

/// What a track does once its recording becomes a loop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum After {
    Play,
    Dub,
    Mute,
    Stop,
}

impl State {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => State::Recording,
            2 => State::Playing,
            3 => State::Overdubbing,
            4 => State::Stopped,
            5 => State::Muted,
            _ => State::Empty,
        }
    }
}

/// What the window shows. Written by the audio thread once per block.
#[derive(Default)]
pub struct Status {
    pub state: AtomicU8,
    pub pos: AtomicU32,
    pub len: AtomicU32,
    pub layers: AtomicU32,
    pub redo: AtomicU32,
    pub sr: AtomicU32,
    /// Set if an overdub couldn't get its own layer (so it can't be undone).
    pub direct: AtomicBool,
    pub reverse: AtomicBool,
    pub half: AtomicBool,
    pub multiplying: AtomicBool,
    /// Fading in or out after Play/Stop.
    pub fading: AtomicBool,
    /// Recording has been ended and is running on to a whole loop length.
    pub waiting: AtomicBool,
}

/// Buffers travelling between the audio thread and the background worker.
pub struct Memory {
    pool: ArrayQueue<Vec<f32>>,
    trash: ArrayQueue<Vec<f32>>,
    /// Size (in samples, both channels) of layers the pool should hold.
    /// 0 means there's no loop yet: keep one full-length spare instead, so an
    /// overdub straight after the first recording still gets its own layer.
    want: AtomicUsize,
    max: AtomicUsize,
    /// One full-length spare for multiply, whose length isn't known in advance.
    /// It costs nothing until written: the system only hands over the pages used.
    big: ArrayQueue<Vec<f32>>,
}

impl Memory {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            pool: ArrayQueue::new(16),
            trash: ArrayQueue::new(256),
            want: AtomicUsize::new(0),
            max: AtomicUsize::new(0),
            big: ArrayQueue::new(1),
        })
    }

    /// One round of background work: free dropped buffers, top up the pool.
    pub fn service(&self) {
        while let Some(v) = self.trash.pop() {
            drop(v);
        }
        let max = self.max.load(Ordering::Acquire);
        if max > 0 && self.big.is_empty() {
            let _ = self.big.push(vec![0.0; max]);
        }
        let want = self.want.load(Ordering::Acquire);
        if want == 0 {
            let max = self.max.load(Ordering::Acquire);
            if max > 0 && self.pool.is_empty() {
                let _ = self.pool.push(vec![0.0; max]);
            }
        } else {
            while self.pool.len() < POOL_TARGET {
                if self.pool.push(vec![0.0; want]).is_err() {
                    break;
                }
            }
        }
    }

    /// One background thread looks after every track's memory.
    pub fn spawn_worker(mems: Vec<Arc<Memory>>, quit: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("spindle-memory".into())
            .spawn(move || {
                while !quit.load(Ordering::Relaxed) {
                    mems.iter().for_each(|m| m.service());
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
            .expect("spawn memory worker")
    }
}

struct Layer {
    data: Vec<f32>,
    fade: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Base,
    Layer(usize),
}

pub struct Engine {
    pub mem: Arc<Memory>,
    pub status: Arc<Status>,
    /// When the first recording ends: true = go straight into overdub.
    pub rec_then_dub: bool,
    /// Length every recording must be a whole multiple of (the first
    /// track's loop), or 0 while no loop exists yet.
    pub quantum: usize,
    /// The looper's shared clock, in frames; set before each command.
    pub clock: i64,
    /// Whether any other track is running, set before each command: decides
    /// between stop (rewind) and mute (keep time).
    pub others_running: bool,
    /// How much of the existing loop survives each overdub pass (1 = all of
    /// it, 0.7 = it drops to 70% every time round). Only while overdubbing.
    pub feedback: f32,
    /// Play/Stop fade times in seconds (0 = the usual quick fade).
    pub fade_in: f32,
    pub fade_out: f32,
    /// The current start or stop came from Play/Stop, so uses the fade times.
    gentle: bool,

    sr: f32,
    fade_step: f32,
    fade_frames: usize,
    seam_frames: usize,
    min_frames: usize,
    max_frames: usize,

    /// The first recording, interleaved stereo, sized for MAX_SECONDS.
    base: Vec<f32>,
    /// Overdub layers: `[..active]` are heard, `[active..]` are the redo stack.
    layers: Vec<Layer>,
    active: usize,

    state: State,
    len: usize,
    pos: usize,
    seam_len: usize,
    seam_active: bool,
    out_gain: f32,
    rec_gain: f32,
    write_to: Option<Target>,
    pending_clear: bool,
    /// Playing backwards. Overdubs made while reversed come out backwards
    /// when you switch back, like on a pedal.
    reverse: bool,
    /// Playing at half speed (an octave down). Overdubs made at half speed
    /// come out at double speed when you switch back, like on a pedal.
    half: bool,
    /// At half speed: true on the in-between frame, half way to the next sample.
    phase: bool,
    /// At half speed: the first of the two input frames that go into one sample.
    held: [f32; 2],
    /// Multiplying: the loop grows by one copy of itself (`mult_base` long)
    /// each time round, and what's played is recorded on top.
    multiplying: bool,
    /// Multiply has been ended; it stops growing at the next whole copy.
    mult_ending: bool,
    mult_base: usize,
    /// Base loop filled with copies up to here.
    copied_to: usize,
    /// Length before the last multiply, for undo (0 = nothing to undo).
    unmultiply: usize,
    /// Clock value when this track started recording; its loop start.
    origin: i64,
    /// When non-zero: keep recording up to this length, then close.
    pending_len: usize,
    pending_after: After,
}

impl Engine {
    pub fn new(mem: Arc<Memory>, status: Arc<Status>) -> Self {
        Self {
            mem,
            status,
            rec_then_dub: false,
            quantum: 0,
            clock: 0,
            others_running: false,
            feedback: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            gentle: false,
            sr: 0.0,
            fade_step: 1.0,
            fade_frames: 1,
            seam_frames: 1,
            min_frames: 1,
            max_frames: 0,
            base: Vec::new(),
            layers: Vec::with_capacity(UNDO_DEPTH + 1),
            active: 0,
            state: State::Empty,
            len: 0,
            pos: 0,
            seam_len: 0,
            seam_active: false,
            out_gain: 0.0,
            rec_gain: 0.0,
            write_to: None,
            pending_clear: false,
            reverse: false,
            half: false,
            multiplying: false,
            mult_ending: false,
            mult_base: 0,
            copied_to: 0,
            unmultiply: 0,
            phase: false,
            held: [0.0; 2],
            origin: 0,
            pending_len: 0,
            pending_after: After::Play,
        }
    }

    /// Sets up the buffers for a sample rate. Allocates, so never call this
    /// from the audio thread. A loop that already exists at this rate is kept.
    pub fn prepare(&mut self, sr: f32) {
        if sr == self.sr && !self.base.is_empty() {
            return;
        }
        self.finish_clear();
        self.sr = sr;
        self.fade_frames = ((FADE_MS * 0.001 * sr) as usize).max(1);
        self.fade_step = 1.0 / self.fade_frames as f32;
        self.seam_frames = ((SEAM_MS * 0.001 * sr) as usize).max(1);
        self.min_frames = (MIN_LOOP_MS * 0.001 * sr) as usize;
        self.max_frames = (MAX_SECONDS * sr) as usize;
        self.base = vec![0.0; self.max_frames * 2];
        self.mem.max.store(self.max_frames * 2, Ordering::Release);
        self.status.sr.store(sr as u32, Ordering::Relaxed);
        self.publish();
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn has_loop(&self) -> bool {
        self.len > 0
    }

    pub fn origin(&self) -> i64 {
        self.origin
    }

    /// Is this track keeping time (and so the shared clock running)?
    pub fn is_running(&self) -> bool {
        matches!(self.state, State::Recording | State::Playing | State::Overdubbing | State::Muted)
    }

    pub fn command(&mut self, cmd: Cmd) {
        if self.pending_clear {
            self.finish_clear();
        }
        let quiet = if self.others_running { After::Mute } else { After::Stop };
        self.gentle = cmd == Cmd::PlayStop;
        if self.multiplying {
            match cmd {
                Cmd::Multiply | Cmd::RecDub => self.end_multiply_press(),
                Cmd::PlayStop => {
                    self.end_multiply_now();
                    self.state = if self.others_running { State::Muted } else { State::Stopped };
                }
                Cmd::Undo => {
                    // Cancel: back to the original loop, without what was played.
                    self.multiplying = false;
                    self.len = self.mult_base;
                    self.pos %= self.len;
                    self.state = State::Playing;
                    self.active = self.active.saturating_sub(1);
                }
                Cmd::Clear => {
                    self.multiplying = false;
                    self.state = State::Empty;
                    self.pending_clear = true;
                }
                _ => {}
            }
            return;
        }
        match cmd {
            Cmd::Multiply => {
                if matches!(self.state, State::Playing | State::Overdubbing) && !self.reverse && self.len * 2 <= self.max_frames {
                    self.start_multiply();
                }
            }
            Cmd::RecDub => match self.state {
                State::Empty => {
                    self.pos = 0;
                    self.origin = self.clock;
                    self.pending_len = 0;
                    self.state = State::Recording;
                }
                State::Recording => {
                    if self.pending_len == 0 {
                        self.finish_recording(if self.rec_then_dub { After::Dub } else { After::Play });
                    }
                }
                State::Playing | State::Muted => self.start_overdub(),
                State::Overdubbing => self.state = State::Playing,
                State::Stopped => {
                    self.pos = self.entry_pos();
                    self.start_overdub();
                }
            },
            Cmd::PlayStop => match self.state {
                State::Empty => {}
                State::Recording => {
                    if self.pending_len == 0 {
                        self.finish_recording(quiet);
                    } else {
                        self.pending_after = quiet;
                    }
                }
                State::Playing | State::Overdubbing => {
                    self.state = if self.others_running { State::Muted } else { State::Stopped }
                }
                State::Muted => self.state = State::Playing,
                State::Stopped => {
                    self.pos = self.entry_pos();
                    self.state = State::Playing;
                }
            },
            Cmd::Undo => match self.state {
                State::Empty => {}
                State::Recording => self.finish_clear(),
                _ => {
                    if self.state == State::Overdubbing {
                        self.state = State::Playing;
                        if self.write_to == Some(Target::Base) {
                            return; // that pass went straight into the base loop
                        }
                    }
                    if self.active == 0 && self.unmultiply > 0 {
                        // Undo the multiply itself: back to the shorter loop.
                        self.len = self.unmultiply;
                        self.pos %= self.len;
                        self.unmultiply = 0;
                        self.mem.want.store(self.len * 2, Ordering::Release);
                    } else {
                        self.active = self.active.saturating_sub(1);
                    }
                }
            },
            Cmd::Redo => {
                if matches!(self.state, State::Playing | State::Stopped | State::Muted)
                    && self.active < self.layers.len()
                {
                    self.active += 1;
                }
            }
            Cmd::Reverse => {
                // While recording there's nothing to reverse yet.
                if self.state != State::Recording {
                    self.reverse = !self.reverse;
                }
            }
            Cmd::HalfSpeed => {
                // Keep the loop where it is in time, measured at the new speed.
                let f = if self.reverse && self.len > 0 { self.len - 1 - self.pos } else { self.pos };
                self.half = !self.half;
                self.phase = false;
                self.seam_active = false;
                self.origin = self.clock - (f * self.speed_div()) as i64;
            }
            Cmd::Clear => match self.state {
                State::Empty => {}
                State::Recording => self.finish_clear(),
                _ => {
                    // Let the loop fade out, then clear it (see process_frame).
                    self.state = State::Empty;
                    self.pending_clear = true;
                }
            },
        }
    }

    /// Stops this track and rewinds it (the "all stop" control).
    pub fn stop(&mut self, gentle: bool) {
        self.gentle = gentle;
        if self.multiplying {
            self.end_multiply_now();
        }
        match self.state {
            State::Recording if self.pending_len == 0 => self.finish_recording(After::Stop),
            State::Recording => self.pending_after = After::Stop,
            State::Playing | State::Overdubbing | State::Muted => self.state = State::Stopped,
            _ => {}
        }
    }

    /// Keeps the loop where it is but measures it from a new clock, so a
    /// switch between clocks doesn't make it jump.
    pub fn reanchor(&mut self, clock: i64) {
        if self.has_loop() {
            let f = if self.reverse { self.len - 1 - self.pos } else { self.pos };
            self.origin = clock - f as i64;
        }
        self.clock = clock;
    }

    /// Snaps a running loop back in line with the clock if it has drifted
    /// more than `tol` frames (the host transport jumped).
    pub fn resync(&mut self, clock: i64, tol: usize) {
        self.clock = clock;
        if self.has_loop() && matches!(self.state, State::Playing | State::Overdubbing | State::Muted) {
            let want = self.sync_pos();
            let d = want.abs_diff(self.pos);
            if d.min(self.len - d) > tol {
                self.pos = want;
                self.phase = self.sync_phase();
            }
        }
    }

    /// Starts this track in time with the clock (the "all play" control).
    pub fn play_synced(&mut self, gentle: bool) {
        self.gentle = gentle;
        if self.has_loop() && matches!(self.state, State::Stopped | State::Muted) {
            self.pos = self.sync_pos();
            self.phase = self.sync_phase();
            self.state = State::Playing;
        }
    }

    fn start_pos(&self) -> usize {
        if self.reverse && self.len > 0 {
            self.len - 1
        } else {
            0
        }
    }

    /// Where the loop should be right now to line up with the clock.
    fn sync_pos(&self) -> usize {
        let div = self.speed_div();
        let f = (self.clock - self.origin).rem_euclid((self.len * div) as i64) as usize / div;
        if self.reverse {
            self.len - 1 - f
        } else {
            f
        }
    }

    /// Frames of time per loop sample: 2 at half speed.
    fn speed_div(&self) -> usize {
        if self.half {
            2
        } else {
            1
        }
    }

    /// At half speed, whether the clock is on an in-between frame.
    fn sync_phase(&self) -> bool {
        self.half && (self.clock - self.origin).rem_euclid(2) == 1
    }

    /// Joining other playing tracks: line up. Alone: start from the top.
    fn entry_pos(&self) -> usize {
        if self.others_running {
            self.sync_pos()
        } else {
            self.start_pos()
        }
    }

    /// The press that ends a recording. Without a quantum the loop is
    /// exactly what was played. With one, it becomes a whole number of
    /// quantum lengths: pressed a little late, the extra is trimmed off;
    /// otherwise recording runs on to the next whole length.
    fn finish_recording(&mut self, after: After) {
        let r = self.pos;
        let q = self.quantum;
        if q == 0 {
            if r < self.min_frames {
                self.finish_clear();
            } else {
                self.close_here(after);
            }
            return;
        }
        let k = r / q;
        let extra = r - k * q;
        if k >= 1 && extra <= q / 4 {
            let len = k * q;
            self.len = len;
            self.seam_len = self.seam_frames.min(len / 4);
            // Crossfade what was played past the end into the start.
            let n = self.seam_len.min(extra);
            for i in 0..n {
                let g = i as f32 / n as f32;
                for ch in 0..2 {
                    let tail = self.base[(len + i) * 2 + ch];
                    let head = &mut self.base[i * 2 + ch];
                    *head = tail * (1.0 - g) + *head * g;
                }
            }
            let fade = n < self.seam_len / 2;
            self.pos = extra % len;
            self.seam_active = false;
            self.loop_ready(after, fade);
        } else {
            self.pending_len = (k + 1) * q;
            self.pending_after = after;
        }
    }

    /// Ends the recording right now: the loop is everything recorded.
    fn close_here(&mut self, after: After) {
        self.pending_len = 0;
        self.len = self.pos;
        self.pos = 0;
        self.seam_len = self.seam_frames.min(self.len / 4);
        self.seam_active = true;
        self.loop_ready(after, false);
    }

    fn loop_ready(&mut self, after: After, mut fade: bool) {
        self.mem.want.store(self.len * 2, Ordering::Release);
        self.out_gain = 1.0;
        if self.reverse || after == After::Stop {
            // No live playing will follow the end, so fade the edges instead.
            self.seam_active = false;
            fade = true;
        }
        if fade {
            self.fade_edges();
        }
        if self.reverse {
            self.pos = self.len - 1 - self.pos;
        }
        match after {
            After::Play => self.state = State::Playing,
            After::Dub => self.start_overdub(),
            After::Mute => {
                self.state = State::Muted;
                self.out_gain = 0.0;
            }
            After::Stop => {
                self.state = State::Stopped;
                self.out_gain = 0.0;
                self.pos = self.start_pos();
            }
        }
    }

    /// When the loop ends without anything recorded after it (stop pressed
    /// while recording), fade its ends instead of crossfading the join.
    fn fade_edges(&mut self) {
        let n = self.seam_len.max(1);
        for k in 0..n {
            let g = k as f32 / n as f32;
            for ch in 0..2 {
                self.base[k * 2 + ch] *= g;
                self.base[(self.len - 1 - k) * 2 + ch] *= g;
            }
        }
    }

    fn start_overdub(&mut self) {
        // A new pass makes the redo stack meaningless.
        while self.layers.len() > self.active {
            let l = self.layers.pop().unwrap();
            self.trash(l.data);
        }
        if self.active == UNDO_DEPTH {
            let oldest = self.layers.remove(0);
            for (b, l) in self.base[..self.len * 2].iter_mut().zip(&oldest.data) {
                *b += l * oldest.fade;
            }
            self.trash(oldest.data);
            self.active -= 1;
        }
        self.rec_gain = 0.0;
        self.write_to = match self.take_buffer() {
            Some(data) => {
                self.layers.push(Layer { data, fade: 1.0 });
                self.active += 1;
                Some(Target::Layer(self.active - 1))
            }
            None => Some(Target::Base),
        };
        self.status.direct.store(self.write_to == Some(Target::Base), Ordering::Relaxed);
        self.state = State::Overdubbing;
    }

    fn take_buffer(&mut self) -> Option<Vec<f32>> {
        while let Some(v) = self.mem.pool.pop() {
            if v.len() >= self.len * 2 {
                return Some(v);
            }
            self.trash(v);
        }
        None
    }

    fn trash(&self, v: Vec<f32>) {
        if let Err(v) = self.mem.trash.push(v) {
            drop(v); // only if the worker has stalled badly
        }
    }

    fn start_multiply(&mut self) {
        // Fold the overdubs into the base loop: it's about to be copied out
        // to the new length, and their buffers are only as long as the old one.
        for layer in &self.layers[..self.active] {
            for (b, l) in self.base[..self.len * 2].iter_mut().zip(&layer.data) {
                *b += l;
            }
        }
        while let Some(l) = self.layers.pop() {
            self.trash(l.data);
        }
        self.active = 0;
        let f = self.pos * self.speed_div() + self.phase as usize;
        self.origin = self.clock - f as i64;
        self.mult_base = self.len;
        self.copied_to = self.len;
        self.multiplying = true;
        self.mult_ending = false;
        self.unmultiply = 0;
        self.rec_gain = 0.0;
        self.write_to = None;
        while let Some(v) = self.mem.big.pop() {
            if v.len() >= self.max_frames * 2 {
                self.layers.push(Layer { data: v, fade: 1.0 });
                self.active = 1;
                self.write_to = Some(Target::Layer(0));
                break;
            }
            self.trash(v);
        }
        self.status.direct.store(false, Ordering::Relaxed);
        self.state = State::Overdubbing;
    }

    /// Multiply pressed again: a little way into a new copy, drop that copy;
    /// otherwise finish the copy being played.
    fn end_multiply_press(&mut self) {
        let b = self.mult_base;
        if self.pos >= b && self.pos % b <= b / 4 {
            self.end_multiply_now();
        } else {
            self.mult_ending = true;
        }
    }

    /// Ends multiplying at the last whole copy.
    fn end_multiply_now(&mut self) {
        let b = self.mult_base;
        let copies = (self.pos / b).max(1);
        self.len = copies * b;
        if self.pos >= self.len {
            self.pos -= self.len;
        }
        self.finish_multiply();
    }

    fn finish_multiply(&mut self) {
        self.multiplying = false;
        self.mult_ending = false;
        self.unmultiply = if self.len > self.mult_base { self.mult_base } else { 0 };
        self.mem.want.store(self.len * 2, Ordering::Release);
        self.state = State::Playing;
    }

    fn finish_clear(&mut self) {
        while let Some(l) = self.layers.pop() {
            self.trash(l.data);
        }
        while let Some(v) = self.mem.pool.pop() {
            self.trash(v);
        }
        self.mem.want.store(0, Ordering::Release);
        self.active = 0;
        self.state = State::Empty;
        self.len = 0;
        self.pos = 0;
        self.seam_active = false;
        self.out_gain = 0.0;
        self.rec_gain = 0.0;
        self.write_to = None;
        self.pending_clear = false;
        self.pending_len = 0;
        self.multiplying = false;
        self.mult_ending = false;
        self.unmultiply = 0;
        self.status.direct.store(false, Ordering::Relaxed);
    }

    /// Takes one stereo input frame and returns the loop's output (no dry signal).
    pub fn process_frame(&mut self, inp: [f32; 2]) -> [f32; 2] {
        if self.state == State::Recording {
            self.base[self.pos * 2] = inp[0];
            self.base[self.pos * 2 + 1] = inp[1];
            self.pos += 1;
            let q = self.quantum;
            let limit = if q > 0 { (self.max_frames / q).max(1) * q } else { self.max_frames };
            if self.pending_len > 0 && self.pos >= self.pending_len {
                self.close_here(self.pending_after);
            } else if self.pos >= limit {
                self.close_here(if self.rec_then_dub { After::Dub } else { After::Play });
            }
            return [0.0; 2];
        }
        if self.len == 0 {
            return [0.0; 2];
        }

        let playing = matches!(self.state, State::Playing | State::Overdubbing);
        let secs = if playing { self.fade_in } else { self.fade_out };
        let step = if self.gentle && secs > 0.0 { (1.0 / (secs * self.sr)).min(self.fade_step) } else { self.fade_step };
        self.out_gain = ramp(self.out_gain, playing, step);
        if self.out_gain == 1.0 && playing {
            self.gentle = false;
        }
        if self.out_gain == 0.0 && !playing && self.state != State::Muted {
            if self.pending_clear {
                self.finish_clear();
            } else {
                self.pos = self.start_pos();
            }
            self.rec_gain = 0.0;
            return [0.0; 2];
        }

        if self.multiplying {
            // The new copy fills in just ahead of the playhead.
            let need = (self.pos + 2).min(self.len);
            while self.copied_to < need {
                let (to, from) = (self.copied_to * 2, (self.copied_to - self.mult_base) * 2);
                self.base[to] = self.base[from];
                self.base[to + 1] = self.base[from + 1];
                self.copied_to += 1;
            }
        }
        let i = self.pos * 2;
        if self.seam_active && !self.reverse && !self.half && self.pos < self.seam_len {
            // First pass: blend what was played just after the loop ended
            // into its start, so the wrap from end to start is continuous.
            let g = self.pos as f32 / self.seam_len as f32;
            self.base[i] = inp[0] * (1.0 - g) + self.base[i] * g;
            self.base[i + 1] = inp[1] * (1.0 - g) + self.base[i + 1] * g;
        }

        for (k, layer) in self.layers.iter_mut().enumerate() {
            layer.fade = ramp(layer.fade, k < self.active, self.fade_step);
        }
        let mut out = self.mix(i);
        if self.half && self.phase {
            // Half way between this sample and the next one it's heading to.
            let next = if self.reverse {
                if self.pos == 0 { self.len - 1 } else { self.pos - 1 }
            } else if self.pos + 1 >= self.len {
                0
            } else {
                self.pos + 1
            };
            let b = self.mix(next * 2);
            out = [(out[0] + b[0]) * 0.5, (out[1] + b[1]) * 0.5];
        }
        out[0] *= self.out_gain;
        out[1] *= self.out_gain;

        // Overdub after reading, so new playing is heard from the next pass.
        self.rec_gain = ramp(self.rec_gain, self.state == State::Overdubbing, self.fade_step);
        let mut inp = [inp[0] * self.rec_gain, inp[1] * self.rec_gain];
        if self.half {
            // Two frames of playing go into each sample of the loop.
            if !self.phase {
                self.held = inp;
                self.advance();
                return out;
            }
            inp = [(self.held[0] + inp[0]) * 0.5, (self.held[1] + inp[1]) * 0.5];
        }
        if self.rec_gain > 0.0 && self.feedback < 1.0 {
            // Feedback: what was there fades a little on each overdub pass,
            // as the playhead goes over it.
            let g = 1.0 - (1.0 - self.feedback) * self.rec_gain;
            self.base[i] *= g;
            self.base[i + 1] *= g;
            for layer in &mut self.layers[..self.active] {
                layer.data[i] *= g;
                layer.data[i + 1] *= g;
            }
        }
        if self.rec_gain > 0.0 {
            let dst = match self.write_to {
                Some(Target::Base) => Some(&mut self.base),
                Some(Target::Layer(k)) => self.layers.get_mut(k).map(|l| &mut l.data),
                None => None,
            };
            if let Some(d) = dst {
                d[i] += inp[0];
                d[i + 1] += inp[1];
            }
        }
        self.advance();
        out
    }

    /// The loop at sample `i` (index into interleaved data): base plus the
    /// layers that are heard.
    fn mix(&self, i: usize) -> [f32; 2] {
        let mut out = [self.base[i], self.base[i + 1]];
        for layer in &self.layers {
            if layer.fade > 0.0 {
                out[0] += layer.data[i] * layer.fade;
                out[1] += layer.data[i + 1] * layer.fade;
            }
        }
        out
    }

    /// Moves the playhead on by one frame of time.
    fn advance(&mut self) {
        if self.half && !self.phase {
            self.phase = true;
            return;
        }
        self.phase = false;
        if self.reverse {
            if self.pos == 0 {
                self.pos = self.len - 1;
                self.seam_active = false;
            } else {
                self.pos -= 1;
            }
        } else {
            self.pos += 1;
            if self.pos >= self.len {
                if self.multiplying && !self.mult_ending && self.len + self.mult_base <= self.max_frames {
                    self.len += self.mult_base; // keep going: one more copy
                    return;
                }
                if self.multiplying {
                    self.finish_multiply();
                }
                self.pos = 0;
                self.seam_active = false;
            }
        }
    }

    /// Tells the window what's going on.
    pub fn publish(&self) {
        let s = &self.status;
        s.state.store(self.state as u8, Ordering::Relaxed);
        s.pos.store(self.pos as u32, Ordering::Relaxed);
        s.len.store(self.len as u32, Ordering::Relaxed);
        s.layers.store(self.active as u32, Ordering::Relaxed);
        s.reverse.store(self.reverse, Ordering::Relaxed);
        s.half.store(self.half, Ordering::Relaxed);
        s.multiplying.store(self.multiplying, Ordering::Relaxed);
        s.fading.store(self.gentle && self.len > 0 && self.out_gain > 0.0 && self.out_gain < 1.0, Ordering::Relaxed);
        s.waiting.store(self.pending_len > 0 || self.mult_ending, Ordering::Relaxed);
        s.redo.store((self.layers.len() - self.active) as u32, Ordering::Relaxed);
    }
}

fn ramp(v: f32, up: bool, step: f32) -> f32 {
    if up {
        (v + step).min(1.0)
    } else {
        (v - step).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 1000.0;

    fn engine() -> Engine {
        let mut e = Engine::new(Memory::new(), Arc::new(Status::default()));
        e.prepare(SR);
        e.mem.service();
        e
    }

    fn run(e: &mut Engine, frames: usize, f: impl Fn(usize) -> f32) -> Vec<f32> {
        (0..frames)
            .map(|n| {
                let x = f(n);
                let o = e.process_frame([x, x]);
                e.mem.service();
                o[0]
            })
            .collect()
    }

    /// Records a 1 s loop of a constant 0.5, checks it plays back and
    /// that overdub/undo/redo/clear behave.
    #[test]
    fn record_overdub_undo_redo_clear() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 1000, |_| 0.5);
        e.command(Cmd::RecDub);
        assert_eq!(e.state(), State::Playing);
        assert_eq!(e.len, 1000);
        // During the first pass the seam blends in the live input (0 here).
        run(&mut e, 1000, |_| 0.0);
        let pass = run(&mut e, 1000, |_| 0.0);
        assert!((pass[500] - 0.5).abs() < 1e-6, "base plays back");

        e.command(Cmd::RecDub);
        assert_eq!(e.state(), State::Overdubbing);
        run(&mut e, 1000, |_| 0.25);
        e.command(Cmd::RecDub);
        let pass = run(&mut e, 1000, |_| 0.0);
        assert!((pass[500] - 0.75).abs() < 1e-6, "overdub adds: {}", pass[500]);

        e.command(Cmd::Undo);
        let pass = run(&mut e, 1000, |_| 0.0);
        assert!((pass[500] - 0.5).abs() < 1e-6, "undo removes the pass");
        e.command(Cmd::Redo);
        let pass = run(&mut e, 1000, |_| 0.0);
        assert!((pass[500] - 0.75).abs() < 1e-6, "redo restores it");

        e.command(Cmd::Clear);
        run(&mut e, 100, |_| 0.0);
        assert_eq!(e.state(), State::Empty);
        assert_eq!(e.len, 0);
        assert!(run(&mut e, 100, |_| 0.3).iter().all(|v| *v == 0.0));
    }

    /// A sine whose loop length isn't a whole number of cycles would click
    /// at the wrap; the seam crossfade must keep the jump small.
    #[test]
    fn seam_is_smooth() {
        let mut e = engine();
        let sine = |n: usize| (n as f32 * 0.037).sin() * 0.8;
        e.command(Cmd::RecDub);
        run(&mut e, 1234, sine);
        e.command(Cmd::RecDub);
        // Keep playing the sine so the post-roll continues it.
        run(&mut e, 1234, |n| sine(n + 1234));
        let out = run(&mut e, 2468, |_| 0.0);
        let max_step = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        let raw_jump = (sine(1233) - sine(0)).abs();
        println!("largest sample step {max_step:.4}, sine's own ~{:.4}, unfaded jump {raw_jump:.4}", 0.8 * 0.037);
        assert!(max_step < 0.1 && max_step < raw_jump / 5.0, "click at loop seam");
    }

    #[test]
    fn stop_and_restart() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 500, |_| 0.5);
        e.command(Cmd::PlayStop); // ends the recording, stopped
        assert_eq!(e.state(), State::Stopped);
        assert!(run(&mut e, 200, |_| 0.0).iter().all(|v| *v == 0.0));
        e.command(Cmd::PlayStop);
        let out = run(&mut e, 500, |_| 0.0);
        assert!((out[250] - 0.5).abs() < 1e-6);
        e.command(Cmd::PlayStop);
        run(&mut e, 50, |_| 0.0);
        assert_eq!(e.pos, 0, "stop rewinds");
    }

    /// More passes than UNDO_DEPTH: the oldest merge into the base loop
    /// and nothing is lost.
    #[test]
    fn deep_overdubs_merge() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 200, |_| 0.0);
        e.command(Cmd::RecDub);
        run(&mut e, 200, |_| 0.0);
        for _ in 0..(UNDO_DEPTH + 5) {
            e.command(Cmd::RecDub);
            run(&mut e, 200, |_| 0.01);
            e.command(Cmd::RecDub);
            run(&mut e, 200, |_| 0.0);
        }
        assert_eq!(e.active, UNDO_DEPTH);
        let out = run(&mut e, 200, |_| 0.0);
        let expect = 0.01 * (UNDO_DEPTH + 5) as f32;
        assert!((out[100] - expect).abs() < 1e-4, "{} vs {expect}", out[100]);
    }

    /// A ramp recorded forwards plays back descending when reversed.
    #[test]
    fn reverse_plays_backwards() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 400, |n| n as f32 / 400.0);
        e.command(Cmd::RecDub);
        run(&mut e, 400, |n| (n + 400) as f32 / 400.0); // first pass, seam
        e.command(Cmd::Reverse);
        let out = run(&mut e, 400, |_| 0.0);
        assert!(out[150] > out[250], "should descend: {} {}", out[150], out[250]);
        e.command(Cmd::PlayStop);
        run(&mut e, 50, |_| 0.0);
        assert_eq!(e.pos, 399, "reversed stop rewinds to the end");
    }

    /// With feedback below 100% the old loop fades on each overdub pass while
    /// the new playing stays; plain playback doesn't fade.
    #[test]
    fn feedback_fades_old_material_while_overdubbing() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 500, |_| 1.0);
        e.command(Cmd::RecDub);
        run(&mut e, 1000, |_| 0.0); // seam pass + one clean pass
        e.feedback = 0.5;
        let out = run(&mut e, 500, |_| 0.0);
        assert!((out[250] - 1.0).abs() < 1e-6, "no fade without overdub");
        e.command(Cmd::RecDub);
        run(&mut e, 500, |_| 0.0); // pass 1: 1.0 → 0.5
        run(&mut e, 500, |_| 0.0); // pass 2: → 0.25
        e.command(Cmd::RecDub);
        let out = run(&mut e, 500, |_| 0.0);
        assert!((out[250] - 0.25).abs() < 1e-6, "halved each pass: {}", out[250]);
    }

    /// Half speed: the loop takes twice as long and plays in between
    /// samples; an overdub made at half speed comes back at double speed.
    #[test]
    fn half_speed() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 400, |n| n as f32);
        e.command(Cmd::PlayStop);
        e.command(Cmd::PlayStop); // from the top, edges faded
        e.command(Cmd::HalfSpeed);
        let out = run(&mut e, 800, |_| 0.0);
        assert!((out[200] - 100.0).abs() < 1e-3, "frame 200 → sample 100: {}", out[200]);
        assert!((out[201] - 100.5).abs() < 1e-3, "in between: {}", out[201]);
        assert_eq!(e.pos, 0, "one pass takes 800 frames");

        // Overdub a 0..800 ramp at half speed: sample k gets about 2k.
        e.command(Cmd::RecDub);
        run(&mut e, 800, |n| n as f32);
        e.command(Cmd::RecDub);
        e.command(Cmd::HalfSpeed);
        let out = run(&mut e, 400, |_| 0.0);
        assert!((out[100] - (100.0 + 200.5)).abs() < 1e-3, "back at normal speed: {}", out[100]);
    }

    /// Multiply: a 300-frame loop of 1.0 becomes three copies with what was
    /// played on top; undo takes off the playing, then the extra length.
    #[test]
    fn multiply_extends_and_undoes() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 300, |_| 1.0);
        e.command(Cmd::RecDub);
        run(&mut e, 300, |_| 0.0); // seam pass
        e.command(Cmd::RecDub); // an overdub, folded in by multiply
        run(&mut e, 300, |_| 0.5);
        e.command(Cmd::Multiply);
        assert_eq!(e.active, 1);
        run(&mut e, 700, |n| if n < 300 { 0.0 } else { 2.0 }); // third copy started
        e.command(Cmd::Multiply);
        assert!(e.multiplying, "finishes the copy it's in");
        run(&mut e, 200, |_| 2.0);
        assert!(!e.multiplying);
        assert_eq!(e.len, 900);
        assert_eq!(e.state(), State::Playing);
        let out = run(&mut e, 900, |_| 0.0);
        assert!((out[150] - 1.5).abs() < 1e-4, "copy 1, nothing on top: {}", out[150]);
        assert!((out[450] - 3.5).abs() < 1e-4, "copy 2 with the playing: {}", out[450]);
        assert!((out[750] - 3.5).abs() < 1e-4, "copy 3: {}", out[750]);
        e.command(Cmd::Undo);
        let out = run(&mut e, 900, |_| 0.0);
        assert!((out[450] - 1.5).abs() < 1e-4, "playing undone: {}", out[450]);
        e.command(Cmd::Undo);
        assert_eq!(e.len, 300, "length undone");
    }

    #[test]
    fn multiply_pressed_just_late_trims() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 400, |_| 1.0);
        e.command(Cmd::RecDub);
        run(&mut e, 400, |_| 0.0);
        e.command(Cmd::Multiply);
        run(&mut e, 850, |_| 0.0); // 50 into the third copy
        e.command(Cmd::Multiply);
        assert!(!e.multiplying);
        assert_eq!(e.len, 800);
        assert_eq!(e.pos, 50);
    }

    /// Play/Stop with fade times ramps slowly; other stops stay quick.
    #[test]
    fn fade_in_and_out() {
        let mut e = engine();
        e.fade_in = 0.5;
        e.fade_out = 1.0;
        e.command(Cmd::RecDub);
        run(&mut e, 300, |_| 1.0);
        e.command(Cmd::RecDub);
        run(&mut e, 300, |_| 0.0);
        e.command(Cmd::PlayStop); // fade out over 1 s (1000 frames)
        let out = run(&mut e, 1100, |_| 0.0);
        assert!((out[500] - 0.5).abs() < 0.01, "half way out: {}", out[500]);
        assert_eq!(out[1050], 0.0);
        e.command(Cmd::PlayStop); // fade in over 0.5 s
        let out = run(&mut e, 600, |_| 0.0);
        assert!((out[250] - 0.5).abs() < 0.01, "half way in: {}", out[250]);
        assert!((out[550] - 1.0).abs() < 1e-6);
        e.stop(false); // e.g. the transport stopping: quick
        let out = run(&mut e, 20, |_| 0.0);
        assert_eq!(out[10], 0.0);
    }

    #[test]
    fn accidental_double_press_is_ignored() {
        let mut e = engine();
        e.command(Cmd::RecDub);
        run(&mut e, 10, |_| 0.5);
        e.command(Cmd::RecDub);
        assert_eq!(e.state(), State::Empty);
    }

    #[test]
    fn rec_then_overdub_gets_own_layer() {
        let mut e = engine();
        e.rec_then_dub = true;
        e.command(Cmd::RecDub);
        run(&mut e, 300, |_| 0.5);
        e.command(Cmd::RecDub);
        assert_eq!(e.state(), State::Overdubbing);
        assert_eq!(e.active, 1, "used the spare full-length layer");
        run(&mut e, 300, |_| 0.1);
        e.command(Cmd::Undo);
        run(&mut e, 300, |_| 0.0);
        let out = run(&mut e, 300, |_| 0.0);
        assert!((out[150] - 0.5).abs() < 1e-6);
    }
}
