//! Several tracks layered together and kept in time.
//!
//! The first loop recorded sets the length; every later recording becomes a
//! whole multiple of it. A shared clock counts frames from the start of that
//! first loop, so a track that's restarted lines up with the others.
//!
//! In transport mode the clock is the host's song position instead:
//! recordings start on the next bar line and last whole bars, and the loops
//! stop and start with the host's transport.

use crate::engine::{Cmd, Engine, Memory, State, Status};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

pub const MAX_TRACKS: usize = 8;

/// Everything a key can be assigned to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Func {
    RecDub,
    PlayStop,
    Undo,
    Redo,
    Clear,
    Reverse,
    HalfSpeed,
    Multiply,
    AllPlayStop,
    PrevTrack,
    NextTrack,
}

impl Func {
    /// The first `PEDALS` act on the selected track.
    pub const PEDALS: usize = 8;
    pub const ALL: [Func; 11] = [
        Func::RecDub,
        Func::PlayStop,
        Func::Undo,
        Func::Redo,
        Func::Clear,
        Func::Reverse,
        Func::HalfSpeed,
        Func::Multiply,
        Func::AllPlayStop,
        Func::PrevTrack,
        Func::NextTrack,
    ];

    pub fn label(self) -> &'static str {
        match self.track_cmd() {
            Some(c) => c.label(),
            None => match self {
                Func::AllPlayStop => "All Play / Stop",
                Func::PrevTrack => "Previous Track",
                _ => "Next Track",
            },
        }
    }

    fn track_cmd(self) -> Option<Cmd> {
        Some(match self {
            Func::RecDub => Cmd::RecDub,
            Func::PlayStop => Cmd::PlayStop,
            Func::Undo => Cmd::Undo,
            Func::Redo => Cmd::Redo,
            Func::Clear => Cmd::Clear,
            Func::Reverse => Cmd::Reverse,
            Func::HalfSpeed => Cmd::HalfSpeed,
            Func::Multiply => Cmd::Multiply,
            _ => return None,
        })
    }
}

/// Requests from the window.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    /// As if its key were pressed (acts on the selected track).
    Func(Func),
    /// A button on one track's row.
    Track(u8, Cmd),
    Select(u8),
}

#[derive(Default)]
pub struct LooperStatus {
    pub selected: AtomicU8,
    pub base_len: AtomicU32,
    /// Following the host transport.
    pub sync: AtomicBool,
    pub host_playing: AtomicBool,
    /// One bar of the host's tempo in frames (0 if unknown).
    pub bar_len: AtomicU32,
    /// Bit per track: waiting for the next bar to start recording.
    pub armed: AtomicU8,
    /// Bit per track: will play when the transport starts.
    pub cued: AtomicU8,
    /// Bit per track: counting in (transport clock).
    pub counting: AtomicU8,
    /// Beats left in the count-in.
    pub count_beats: AtomicU8,
    /// Bit per track: waiting for you to play (free clock).
    pub listening: AtomicU8,
    /// Loudest input sample of the last block (f32 bits).
    pub input_peak: AtomicU32,
}

/// Drift (frames) a loop may have from the host's position before it's
/// snapped back in line.
const SYNC_TOLERANCE: usize = 256;

pub struct Looper {
    pub tracks: Vec<Engine>,
    pub status: Arc<LooperStatus>,
    /// How many tracks are shown and selectable.
    pub count: usize,
    selected: usize,
    clock: i64,
    /// The first loop's length; every other loop is a multiple of it.
    base_len: usize,

    sync: bool,
    host_playing: bool,
    bar_len: usize,
    /// Bar the clock was in last frame, to spot bar lines.
    last_bar: i64,
    armed: [bool; MAX_TRACKS],
    cued: [bool; MAX_TRACKS],

    sr: f32,
    /// Transport clock: bars of count-in before a new recording.
    pub count_in: u32,
    pub beats_per_bar: u32,
    pub click_gain: f32,
    /// Bars of count-in still to come, per armed track.
    count_left: [u32; MAX_TRACKS],
    /// Armed and already counting (past the first bar line).
    counting: [bool; MAX_TRACKS],
    last_beat: i64,
    click_pos: usize,
    click_len: usize,
    click_freq: f32,
    /// The count-in click for the last frame (add it to the output).
    pub click: f32,
    /// Free clock: a new recording waits until the input reaches this
    /// (linear gain); None = start straight away.
    pub trigger: Option<f32>,
    listening: [bool; MAX_TRACKS],
    input_peak: f32,
}

impl Looper {
    pub fn new() -> Self {
        Self {
            tracks: (0..MAX_TRACKS).map(|_| Engine::new(Memory::new(), Arc::new(Status::default()))).collect(),
            status: Arc::new(LooperStatus::default()),
            count: 5,
            selected: 0,
            clock: 0,
            base_len: 0,
            sync: false,
            host_playing: false,
            bar_len: 0,
            last_bar: 0,
            armed: [false; MAX_TRACKS],
            cued: [false; MAX_TRACKS],
            sr: 48000.0,
            count_in: 0,
            beats_per_bar: 4,
            click_gain: 0.25,
            count_left: [0; MAX_TRACKS],
            counting: [false; MAX_TRACKS],
            last_beat: 0,
            click_pos: 0,
            click_len: 0,
            click_freq: 0.0,
            click: 0.0,
            trigger: None,
            listening: [false; MAX_TRACKS],
            input_peak: 0.0,
        }
    }

    pub fn track_status(&self) -> Vec<Arc<Status>> {
        self.tracks.iter().map(|t| t.status.clone()).collect()
    }

    pub fn memories(&self) -> Vec<Arc<Memory>> {
        self.tracks.iter().map(|t| t.mem.clone()).collect()
    }

    /// Not for the audio thread: allocates.
    pub fn prepare(&mut self, sr: f32) {
        self.sr = sr;
        self.tracks.iter_mut().for_each(|t| t.prepare(sr));
        self.refresh();
    }

    pub fn set_feedback(&mut self, fb: f32) {
        self.tracks.iter_mut().for_each(|t| t.feedback = fb);
    }

    pub fn set_fades(&mut self, fade_in: f32, fade_out: f32) {
        for t in &mut self.tracks {
            t.fade_in = fade_in;
            t.fade_out = fade_out;
        }
    }

    pub fn set_rec_then_dub(&mut self, on: bool) {
        self.tracks.iter_mut().for_each(|t| t.rec_then_dub = on);
    }

    fn any_running(&self) -> bool {
        self.tracks.iter().any(Engine::is_running)
    }

    /// Picks up the first loop's length once it exists, forgets it once
    /// every track is empty, and tells each track.
    fn refresh(&mut self) {
        if self.base_len == 0 {
            if let Some(t) = self.tracks.iter().find(|t| t.has_loop()) {
                self.base_len = t.len();
            }
        } else if self.tracks.iter().all(|t| !t.has_loop() && t.state() != State::Recording) {
            self.base_len = 0;
        }
        // Following the transport, any whole number of bars will do.
        let q = if self.sync && self.bar_len > 0 { self.bar_len } else { self.base_len };
        for t in &mut self.tracks {
            t.quantum = q;
        }
    }

    /// Call once per block, before anything else: what the host's transport
    /// is doing. `pos` is the song position and `bar_len` one bar, in frames.
    pub fn set_host(&mut self, sync: bool, playing: bool, pos: i64, bar_len: usize) {
        if !sync {
            if self.sync {
                // Back to free running: carry on from where everything is.
                self.sync = false;
                self.armed = [false; MAX_TRACKS];
                self.counting = [false; MAX_TRACKS];
                self.cued = [false; MAX_TRACKS];
                self.refresh();
            }
            return;
        }
        self.bar_len = bar_len;
        if !self.sync {
            // Switched on: measure the loops from the song position from now
            // on, without moving them. A stopped transport stops them below.
            self.sync = true;
            self.listening = [false; MAX_TRACKS];
            self.clock = pos;
            self.tracks.iter_mut().for_each(|t| t.reanchor(pos));
            self.host_playing = true;
        }
        if playing && !self.host_playing {
            self.clock = pos;
            self.mark_bar();
            for (t, cued) in self.tracks.iter_mut().zip(&mut self.cued) {
                if std::mem::take(cued) {
                    t.resync(pos, 0);
                    t.play_synced(false);
                }
            }
        } else if !playing && self.host_playing {
            for (t, cued) in self.tracks.iter_mut().zip(&mut self.cued) {
                *cued = t.is_running();
                t.stop(false);
            }
        } else if playing {
            if (pos - self.clock).abs() > SYNC_TOLERANCE as i64 {
                self.mark_bar(); // the transport jumped
            }
            self.clock = pos;
            self.tracks.iter_mut().for_each(|t| t.resync(pos, SYNC_TOLERANCE));
        }
        self.host_playing = playing;
        self.refresh();
    }

    /// Remembers which bar the clock is in, so the next bar line is spotted
    /// (and a start exactly on a bar line counts as one).
    fn mark_bar(&mut self) {
        if self.bar_len > 0 {
            let bar = self.bar_len as i64;
            let b = self.clock.div_euclid(bar);
            self.last_bar = if self.clock.rem_euclid(bar) == 0 { b - 1 } else { b };
        }
    }

    pub fn action(&mut self, a: Action) {
        match a {
            Action::Func(f) => self.func(f),
            Action::Track(i, cmd) => self.track_command(i as usize, cmd),
            Action::Select(i) => self.selected = (i as usize).min(self.count.max(1) - 1),
        }
    }

    pub fn func(&mut self, f: Func) {
        let n = self.count.max(1);
        match f {
            Func::AllPlayStop => self.all_play_stop(),
            Func::PrevTrack => self.selected = (self.selected + n - 1) % n,
            Func::NextTrack => self.selected = (self.selected + 1) % n,
            _ => self.track_command(self.selected, f.track_cmd().unwrap()),
        }
    }

    pub fn track_command(&mut self, i: usize, cmd: Cmd) {
        if i >= self.tracks.len() {
            return;
        }
        self.refresh();
        if self.sync {
            self.sync_command(i, cmd);
            self.refresh();
            return;
        }
        if std::mem::take(&mut self.listening[i]) {
            return; // pressing anything again cancels the wait
        }
        if cmd == Cmd::RecDub && self.trigger.is_some() && self.tracks[i].state() == State::Empty {
            self.listening[i] = true;
            return;
        }
        self.free_command(i, cmd);
    }

    /// A track's control on the free clock, once any wait is over.
    fn free_command(&mut self, i: usize, cmd: Cmd) {
        let was_running = self.any_running();
        let others = self.tracks.iter().enumerate().any(|(k, t)| k != i && t.is_running());
        let before = self.tracks[i].state();

        // The very first recording starts the clock from zero.
        if cmd == Cmd::RecDub && before == State::Empty && self.base_len == 0 && !was_running {
            self.clock = 0;
        }
        let t = &mut self.tracks[i];
        t.others_running = others;
        t.clock = self.clock;
        t.command(cmd);

        // A track started on its own restarts the clock from its loop start,
        // so others joining later line up with it.
        if !was_running && before == State::Stopped && t.is_running() {
            self.clock = t.origin();
        }
        self.refresh();
    }

    /// A track's control while following the transport.
    fn sync_command(&mut self, i: usize, cmd: Cmd) {
        let t = &mut self.tracks[i];
        if self.armed[i] {
            // Pressing anything again cancels the wait.
            self.armed[i] = false;
            self.counting[i] = false;
            return;
        }
        if cmd == Cmd::RecDub && t.state() == State::Empty && (self.bar_len > 0 || !self.host_playing) {
            self.armed[i] = true;
            self.count_left[i] = self.count_in;
            return;
        }
        if !self.host_playing && t.has_loop() && !t.is_running() {
            // Stopped transport: choose what plays when it starts.
            match cmd {
                Cmd::RecDub | Cmd::PlayStop => {
                    self.cued[i] = !self.cued[i];
                    return;
                }
                Cmd::Clear => self.cued[i] = false,
                _ => {}
            }
        }
        t.others_running = self.host_playing;
        t.clock = self.clock;
        t.command(cmd);
    }

    fn all_play_stop(&mut self) {
        if self.sync {
            if !self.host_playing {
                let any = self.cued.iter().any(|c| *c);
                for (t, c) in self.tracks.iter().zip(&mut self.cued) {
                    *c = !any && t.has_loop();
                }
            } else if self.any_running() {
                self.tracks.iter_mut().for_each(|t| t.stop(true));
            } else {
                for t in &mut self.tracks {
                    t.resync(self.clock, 0);
                    t.play_synced(true);
                }
            }
            self.refresh();
            return;
        }
        if self.any_running() {
            self.tracks.iter_mut().for_each(|t| t.stop(true));
        } else {
            self.clock = 0;
            for t in &mut self.tracks {
                t.clock = 0;
                t.play_synced(true);
            }
        }
        self.refresh();
    }

    /// One stereo frame in; the tracks' loops mixed (no dry signal).
    pub fn process_frame(&mut self, inp: [f32; 2], levels: &[f32; MAX_TRACKS]) -> [f32; 2] {
        self.input_peak = self.input_peak.max(inp[0].abs()).max(inp[1].abs());
        if self.sync && self.host_playing && self.bar_len > 0 {
            let b = self.clock.div_euclid(self.bar_len as i64);
            if b != self.last_bar {
                self.last_bar = b;
                // A bar line: armed tracks count in, then start recording.
                for i in 0..MAX_TRACKS {
                    if !self.armed[i] {
                        continue;
                    }
                    if self.count_left[i] > 0 {
                        self.count_left[i] -= 1;
                        self.counting[i] = true;
                        continue;
                    }
                    self.armed[i] = false;
                    self.counting[i] = false;
                    let t = &mut self.tracks[i];
                    t.clock = self.clock;
                    t.others_running = true;
                    t.command(Cmd::RecDub);
                }
            }
            // Count-in clicks, one per beat, the first of each bar higher.
            let beats = self.beats_per_bar.max(1) as i64;
            let beat = (self.clock * beats).div_euclid(self.bar_len as i64);
            if beat != self.last_beat {
                self.last_beat = beat;
                if self.counting.iter().any(|c| *c) {
                    self.click_pos = 0;
                    self.click_len = (self.sr * 0.04) as usize;
                    self.click_freq = if beat.rem_euclid(beats) == 0 { 1760.0 } else { 1100.0 };
                }
            }
        } else if !self.sync && self.listening.iter().any(|l| *l) {
            // Free clock: the first note you play starts the recording.
            let thr = self.trigger.unwrap_or(0.0);
            if inp[0].abs().max(inp[1].abs()) >= thr {
                for i in 0..MAX_TRACKS {
                    if std::mem::take(&mut self.listening[i]) {
                        self.free_command(i, Cmd::RecDub);
                    }
                }
            }
        }
        self.click = 0.0;
        if self.click_pos < self.click_len {
            let n = self.click_pos as f32;
            let env = 1.0 - n / self.click_len as f32;
            self.click = (std::f32::consts::TAU * self.click_freq * n / self.sr).sin() * env * env * self.click_gain;
            self.click_pos += 1;
        }
        let mut out = [0.0f32; 2];
        let mut running = self.sync && self.host_playing;
        for (t, level) in self.tracks.iter_mut().zip(levels) {
            running |= t.is_running();
            let o = t.process_frame(inp);
            out[0] += o[0] * level;
            out[1] += o[1] * level;
        }
        if running {
            self.clock += 1;
        }
        out
    }

    /// Call once per block, after processing.
    pub fn publish(&mut self) {
        self.refresh();
        self.tracks.iter().for_each(Engine::publish);
        self.status.selected.store(self.selected as u8, Ordering::Relaxed);
        self.status.base_len.store(self.base_len as u32, Ordering::Relaxed);
        let bits = |v: &[bool; MAX_TRACKS]| v.iter().enumerate().fold(0u8, |m, (k, b)| m | ((*b as u8) << k));
        self.status.sync.store(self.sync, Ordering::Relaxed);
        self.status.host_playing.store(self.host_playing, Ordering::Relaxed);
        self.status.bar_len.store(self.bar_len as u32, Ordering::Relaxed);
        self.status.armed.store(bits(&self.armed), Ordering::Relaxed);
        self.status.cued.store(bits(&self.cued), Ordering::Relaxed);
        self.status.counting.store(bits(&self.counting), Ordering::Relaxed);
        self.status.listening.store(bits(&self.listening), Ordering::Relaxed);
        self.status.input_peak.store(std::mem::take(&mut self.input_peak).to_bits(), Ordering::Relaxed);
        // Beats until recording starts, for the track counting in soonest.
        let beats = self.beats_per_bar.max(1) as i64;
        let into_bar = if self.bar_len > 0 {
            // The clock already points at the next frame.
            ((self.clock - 1).rem_euclid(self.bar_len as i64) * beats / self.bar_len as i64) as u32
        } else {
            0
        };
        let left = (0..MAX_TRACKS)
            .filter(|&i| self.counting[i])
            .map(|i| self.count_left[i] * beats as u32 + beats as u32 - into_bar)
            .min()
            .unwrap_or(0);
        self.status.count_beats.store(left.min(255) as u8, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 1000.0;

    fn looper() -> Looper {
        let mut l = Looper::new();
        l.prepare(SR);
        l.memories().iter().for_each(|m| m.service());
        l
    }

    /// Runs frames; returns each track's own output (level 1 on only that track).
    fn run(l: &mut Looper, frames: usize, x: f32) -> Vec<f32> {
        (0..frames)
            .map(|_| {
                let o = l.process_frame([x, x], &[1.0; MAX_TRACKS]);
                l.memories().iter().for_each(|m| m.service());
                o[0]
            })
            .collect()
    }

    #[test]
    fn second_track_rounds_to_whole_loops_and_stays_in_sync() {
        let mut l = looper();
        // Track 1: a 1000-frame loop of 1.0.
        l.func(Func::RecDub);
        run(&mut l, 1000, 1.0);
        l.func(Func::RecDub);
        run(&mut l, 1000, 0.0);
        assert_eq!(l.base_len, 1000);

        // Track 2: start mid-loop, end a bit after two loops (trimmed to 2000).
        run(&mut l, 300, 0.0);
        l.func(Func::NextTrack);
        l.func(Func::RecDub);
        run(&mut l, 2100, 2.0);
        l.func(Func::RecDub);
        assert_eq!(l.tracks[1].len(), 2000, "trimmed to 2 loops");
        assert_eq!(l.tracks[1].state(), State::Playing);

        // Track 3: end at 1.5 loops: it should run on to 2 loops.
        l.func(Func::NextTrack);
        l.func(Func::RecDub);
        run(&mut l, 1500, 4.0);
        l.func(Func::RecDub);
        assert_eq!(l.tracks[2].state(), State::Recording, "keeps going to a whole length");
        run(&mut l, 500, 4.0);
        assert_eq!(l.tracks[2].len(), 2000);
        assert_eq!(l.tracks[2].state(), State::Playing);

        // Every track's position agrees with the clock.
        l.publish();
        for t in &l.tracks[..3] {
            let expect = (l.clock - t.origin()).rem_euclid(t.len() as i64);
            assert_eq!(t.status.pos.load(Ordering::Relaxed) as i64, expect, "track out of sync");
        }
        let out = run(&mut l, 2000, 0.0);
        assert!((out[1000] - 7.0).abs() < 1e-3, "all three layered: {}", out[1000]);
    }

    #[test]
    fn mute_keeps_time_and_all_stop_restarts_together() {
        let mut l = looper();
        l.func(Func::RecDub);
        run(&mut l, 1000, 1.0);
        l.func(Func::RecDub);
        l.func(Func::NextTrack);
        l.func(Func::RecDub);
        run(&mut l, 1000, 2.0);
        l.func(Func::RecDub);
        run(&mut l, 1000, 0.0);

        // Stopping track 2 while track 1 plays mutes it in time.
        l.func(Func::PlayStop);
        assert_eq!(l.tracks[1].state(), State::Muted);
        run(&mut l, 1234, 0.0);
        l.func(Func::PlayStop);
        l.publish();
        let p0 = l.tracks[0].status.pos.load(Ordering::Relaxed);
        let p1 = l.tracks[1].status.pos.load(Ordering::Relaxed);
        assert_eq!(p0, p1, "unmuted track still in sync");

        l.func(Func::AllPlayStop);
        run(&mut l, 50, 0.0);
        assert!(l.tracks.iter().all(|t| !t.is_running()));
        l.func(Func::AllPlayStop);
        let out = run(&mut l, 100, 0.0);
        // Past the start crossfade, both loops sound together.
        assert!((out[50] - 3.0).abs() < 1e-3, "both restart from the top: {}", out[50]);
        l.publish();
        assert_eq!(l.tracks[0].status.pos.load(Ordering::Relaxed), 100);
        assert_eq!(l.tracks[1].status.pos.load(Ordering::Relaxed), 100);
    }

    /// A lone stopped track restarted while nothing plays starts at its
    /// top, and a second track joined afterwards lines up with it.
    #[test]
    fn restart_alone_then_join() {
        let mut l = looper();
        l.func(Func::RecDub);
        run(&mut l, 1000, 1.0);
        l.func(Func::RecDub);
        run(&mut l, 400, 0.0);
        l.func(Func::NextTrack);
        l.func(Func::RecDub);
        run(&mut l, 1000, 2.0);
        l.func(Func::RecDub);
        l.func(Func::AllPlayStop); // stop both
        run(&mut l, 50, 0.0);
        l.func(Func::PlayStop); // track 2 alone, from its top
        run(&mut l, 100, 0.0);
        l.func(Func::PrevTrack);
        l.func(Func::PlayStop); // track 1 joins in sync
        l.publish();
        for t in &l.tracks[..2] {
            let expect = (l.clock - t.origin()).rem_euclid(t.len() as i64);
            assert_eq!(t.status.pos.load(Ordering::Relaxed) as i64, expect);
        }
    }

    /// Runs `frames` frames as the host would: in blocks of 100, telling the
    /// looper where the transport is before each block.
    fn host_run(l: &mut Looper, song: &mut i64, playing: bool, frames: usize, x: f32) -> Vec<f32> {
        let mut out = Vec::new();
        for _ in 0..frames / 100 {
            l.set_host(true, playing, *song, 400);
            out.extend(run(l, 100, x));
            l.publish();
            if playing {
                *song += 100;
            }
        }
        out
    }

    /// Transport mode: recording waits for the bar line, ends on whole bars,
    /// stops and resumes with the transport, and follows a jump.
    #[test]
    fn transport_mode_follows_bars() {
        let mut l = looper();
        let mut song = 0i64;
        l.set_host(true, false, song, 400);
        l.func(Func::RecDub); // armed while stopped
        assert_eq!(l.tracks[0].state(), State::Empty);
        host_run(&mut l, &mut song, false, 300, 0.0);
        assert_eq!(l.tracks[0].state(), State::Empty, "waits for the transport");

        // Transport starts at the top of bar 1: recording starts right away.
        host_run(&mut l, &mut song, true, 100, 1.0);
        assert_eq!(l.tracks[0].state(), State::Recording);
        assert_eq!(l.tracks[0].origin(), 0);
        // Ended a little past 2 bars: trimmed to exactly 2 bars.
        host_run(&mut l, &mut song, true, 800, 1.0);
        l.func(Func::RecDub);
        assert_eq!(l.tracks[0].len(), 800);
        assert_eq!(l.tracks[0].state(), State::Playing);

        // Track 2 armed mid-bar starts on the next bar line (song 1200).
        host_run(&mut l, &mut song, true, 100, 0.0); // song 1000
        l.func(Func::NextTrack);
        l.func(Func::RecDub);
        host_run(&mut l, &mut song, true, 100, 0.0);
        assert_eq!(l.tracks[1].state(), State::Empty, "still waiting for the bar");
        host_run(&mut l, &mut song, true, 200, 2.0); // reaches 1200
        assert_eq!(l.tracks[1].state(), State::Recording);
        assert_eq!(l.tracks[1].origin(), 1200);
        // Ended at 1.25+ bars (more than a quarter bar late): runs on to 2 bars.
        host_run(&mut l, &mut song, true, 500, 2.0);
        l.func(Func::RecDub);
        host_run(&mut l, &mut song, true, 300, 2.0);
        assert_eq!(l.tracks[1].len(), 800);

        // Transport stops: everything stops, and is cued to come back.
        host_run(&mut l, &mut song, false, 200, 0.0);
        assert!(l.tracks.iter().all(|t| !t.is_running()));
        assert_eq!(l.status.cued.load(Ordering::Relaxed), 0b11);

        // Resumes from a different spot in the song (a jump), in line with it.
        song = 4700;
        host_run(&mut l, &mut song, true, 100, 0.0);
        for t in &l.tracks[..2] {
            assert!(t.is_running());
            let expect = (song - t.origin()).rem_euclid(t.len() as i64);
            assert_eq!(t.status.pos.load(Ordering::Relaxed) as i64, expect);
        }
        // Jump while playing.
        song = 333;
        host_run(&mut l, &mut song, true, 100, 0.0);
        for t in &l.tracks[..2] {
            let expect = (song - t.origin()).rem_euclid(t.len() as i64);
            assert_eq!(t.status.pos.load(Ordering::Relaxed) as i64, expect, "follows the jump");
        }
    }

    /// Switching clocks while loops play doesn't move them.
    #[test]
    fn count_in_clicks_then_records() {
        let mut l = looper();
        l.count_in = 2;
        l.beats_per_bar = 4;
        let mut song = 0;
        host_run(&mut l, &mut song, true, 200, 0.0); // halfway into bar 0
        l.func(Func::RecDub);
        // Rest of bar 0: armed, no clicks yet.
        let mut clicks = 0;
        let mut step = |l: &mut Looper, song: &mut i64, n: usize| {
            for _ in 0..n {
                l.set_host(true, true, *song, 400);
                l.process_frame([0.5, 0.5], &[1.0; MAX_TRACKS]);
                if l.click_pos == 1 {
                    clicks += 1;
                }
                *song += 1;
            }
            l.publish();
        };
        step(&mut l, &mut song, 200);
        assert_eq!(l.tracks[0].state(), State::Empty);
        // Two bars of count-in: 8 clicks, still not recording.
        step(&mut l, &mut song, 800);
        assert_eq!(l.tracks[0].state(), State::Empty);
        assert_eq!(l.status.counting.load(Ordering::Relaxed), 1);
        assert_eq!(l.status.count_beats.load(Ordering::Relaxed), 1);
        // Bar 3 starts: recording.
        step(&mut l, &mut song, 1);
        assert_eq!(clicks, 8);
        assert_eq!(l.tracks[0].state(), State::Recording);
        assert_eq!(l.status.counting.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn free_clock_waits_for_input() {
        let mut l = looper();
        l.trigger = Some(0.1);
        l.func(Func::RecDub);
        run(&mut l, 500, 0.01); // hum below the trigger
        l.publish();
        assert_eq!(l.tracks[0].state(), State::Empty);
        assert_eq!(l.status.listening.load(Ordering::Relaxed), 1);
        run(&mut l, 1000, 0.5); // play
        assert_eq!(l.tracks[0].state(), State::Recording);
        l.func(Func::RecDub);
        assert_eq!(l.tracks[0].len(), 1000, "loop starts on the first note");

        // Pressing Rec again while waiting cancels it.
        l.func(Func::NextTrack);
        l.func(Func::RecDub);
        l.func(Func::RecDub);
        run(&mut l, 100, 0.5);
        assert_eq!(l.tracks[1].state(), State::Empty);
    }

    #[test]
    fn switching_clock_keeps_loops_in_place() {
        let mut l = looper();
        l.func(Func::RecDub);
        run(&mut l, 1000, 1.0);
        l.func(Func::RecDub);
        run(&mut l, 250, 0.0);
        l.publish();
        let before = l.tracks[0].status.pos.load(Ordering::Relaxed);
        l.set_host(true, true, 98765, 400);
        run(&mut l, 1, 0.0);
        l.set_host(true, true, 98766, 400);
        l.publish();
        assert_eq!(l.tracks[0].status.pos.load(Ordering::Relaxed), before + 1);
        assert!(l.tracks[0].is_running());
        l.set_host(false, true, 98766, 400);
        run(&mut l, 10, 0.0);
        l.publish();
        assert_eq!(l.tracks[0].status.pos.load(Ordering::Relaxed), before + 11);
    }

    #[test]
    fn clearing_everything_frees_the_length() {
        let mut l = looper();
        l.func(Func::RecDub);
        run(&mut l, 500, 1.0);
        l.func(Func::RecDub);
        l.func(Func::Clear);
        run(&mut l, 50, 0.0);
        l.publish();
        assert_eq!(l.base_len, 0);
        l.func(Func::RecDub);
        run(&mut l, 777, 1.0);
        l.func(Func::RecDub);
        assert_eq!(l.tracks[0].len(), 777);
    }
}

#[cfg(test)]
mod mem_check {
    #[test]
    #[ignore]
    fn resident_memory_at_48k() {
        let rss = || {
            std::fs::read_to_string("/proc/self/status").unwrap().lines()
                .find(|l| l.starts_with("VmRSS")).unwrap().to_string()
        };
        println!("before: {}", rss());
        let mut l = super::Looper::new();
        l.prepare(48000.0);
        l.memories().iter().for_each(|m| m.service());
        println!("after preparing 8 tracks at 48 kHz: {}", rss());
    }
}
