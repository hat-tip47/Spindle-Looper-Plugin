# Spindle Looper Plugin

A looper pedal as an audio plugin (CLAP and VST3) for Linux, played from your
computer keyboard. Made for playing guitar live through Bitwig Studio:
record a loop, layer over it, and build songs with up to eight tracks of loops
kept in time with each other.

It can run on its own clock like a real pedal, ignoring the host's transport,
or lock to the host's bars and tempo.

## Download

Linux builds (CLAP and VST3) are on the [Releases page](../../releases).
**Windows versions coming soon.**

## Features

- **Up to 8 loop tracks** (5 shown by default), layered and kept in sync. The
  first loop sets the length; every later loop becomes a whole multiple of it.
  Press a little late and the extra is trimmed off; otherwise recording runs on
  to the next whole length.
- **Record / overdub / play / stop** per track, plus **All Play/Stop**.
- **Undo / redo** for every overdub pass (32 deep).
- **Reverse**: play a loop backwards. Overdubs made while reversed come out
  backwards when you switch back.
- **Half speed**: a loop plays an octave down at half speed. Overdub at half
  speed and it comes back an octave up at double speed.
- **Multiply**: stretch a loop by whole repeats of itself while recording on top,
  so a one-bar riff can carry a four-bar melody.
- **Feedback**: older layers fade on each overdub pass, like a tape loop.
- **Fade in / fade out** times for Play/Stop, for smooth song endings.
- **Free or Transport clock**: in Transport mode, recordings start on the next bar
  line, last whole bars, and the loops stop and start with the host.
- **Count-in** (Transport clock): Rec clicks off 1–4 bars at the host's tempo
  (2 by default) before recording starts on the bar line.
- **Wait for input** (Free clock): after Rec, recording starts the moment you
  play, so the loop begins exactly on your first note. The trigger level has
  an input meter beside it.
- Click-free: short crossfades at the loop seam, punch-in/out and start/stop.
- The audio thread never allocates memory.

## Controls

Spindle listens for MIDI notes. The default keys match Bitwig's computer-keyboard
piano, so with that turned on you can play the looper straight from your laptop
keys:

| Key | Note | Action |
|-----|------|--------|
| A | C  | Record / Overdub |
| S | D  | Play / Stop |
| D | E  | Undo |
| F | F  | Redo |
| G | G  | Clear |
| H | A  | Reverse |
| Y | G# | Half Speed |
| E | D# | Multiply |
| T | F# | All Play / Stop |
| U | A# | Previous track |
| J | B  | Next track |

Drag the window's bottom-right corner to make it bigger or smaller: everything
scales to fit. **Fullscreen** (or **F11**) grows the window to fill Bitwig's
window between its top bar and bottom bar, and **Exit Fullscreen** puts it back.

Every key can be changed in the **Keys** section of the window: click a control,
then press the key you want. When the plugin window itself has focus, you can
also type those letters directly, use **1–8** to pick a track, and use the
**up/down arrows** to move between tracks.

Any MIDI controller or foot switch that sends notes works too.

### Key Octave

Only notes in the **Key Octave** work the looper, so the rest of a MIDI keyboard
stays free for playing. It starts at **C1** (MIDI notes 36–47, the lowest octave
of a 61-key keyboard). Use **−** and **+** in the window to move it anywhere from
C-2 to C8. Octaves are named the way Bitwig names them (middle C, note 60, is C3).

- Teaching a key in the **Keys** list also moves the Key Octave to wherever you
  pressed it.
- Tick **Any octave** to let every octave work the looper. This is handy with the
  laptop keyboard, because it keeps working whatever octave Bitwig's keyboard
  piano is set to.
- The window shows the last note received, and says when it was outside the
  Key Octave.

### Using it in Bitwig

Put Spindle on an audio track after your amp or effects. To get keyboard notes
into it, create an instrument track that receives the computer keyboard and
send its notes to Spindle with a Note Receiver. The **Keys** section shows the
last note received, so you can check the routing.

## Building

Requires Rust (stable).

```sh
cargo xtask bundle spindle --release
./install.sh
```

`install.sh` copies the CLAP and VST3 bundles into `~/.clap` and `~/.vst3`. It
swaps the files in with a rename, so it's safe to run while a host has the old
version loaded. Restart the host, or re-add the plugin, to pick up the new one.

Run the tests with:

```sh
cargo test --release --lib
```

### Flatpak hosts

`src/compat.rs` provides a few maths functions so the plugin loads inside the
Flatpak version of Bitwig, whose runtime has an older glibc than a current
desktop. Check a build with
`objdump -T target/bundled/Spindle.clap | grep -o 'GLIBC_2\.[0-9]*' | sort -uV | tail -1`.

## Built with

- [nih-plug](https://github.com/robbert-vdh/nih-plug) and nih_plug_egui
- [crossbeam-queue](https://github.com/crossbeam-rs/crossbeam)

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
