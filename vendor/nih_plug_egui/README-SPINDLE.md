# Modified copy of nih_plug_egui

This is `nih_plug_egui` from [nih-plug](https://github.com/robbert-vdh/nih-plug)
(commit de42101), ISC licensed (see LICENSE-nih-plug), with two small changes
for Spindle's Fullscreen button:

- `EguiState::set_requested_size` is public, so the plugin can resize its own window.
- The editor remembers the host's X11 parent window (`EguiState::parent_window`),
  so the plugin can find and move the window it sits in.
