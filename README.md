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
- Click-free: short crossfades at the loop seam, punch-in/out and start/stop.
- The audio thread never allocates memory.

## Controls

Spindle listens for MIDI notes and reacts to the note name in any octave. The
default keys match Bitwig's computer-keyboard piano, so with that turned on you
can play the looper straight from your laptop keys:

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

Every key can be changed in the **Keys** section of the window: click a control,
then press the key you want. When the plugin window itself has focus, you can
also type those letters directly, use **1–8** to pick a track, and use the
**up/down arrows** to move between tracks.

Any MIDI controller or foot switch that sends notes works too.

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
