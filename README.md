# wlayer

A Wayland subtitle overlay. It draws a single translucent bar at the top or bottom
of the screen and streams text into it over a Unix socket — useful for subtitles,
now-playing text, prompts, and other ephemeral status lines.

Built on `wlr-layer-shell`, so it works on wlroots compositors and Hyprland.
Requires no GPU work: all effects are rendered on the CPU into a `wl_shm` buffer.

## Features

- Layer-shell overlay with configurable position, size, margin, radius, and opacity.
- Subtitle queue with per-item duration, pause/resume/flush, and auto-hide.
- Typewriter mode: append text and reveal it character by character, with wrapping,
  scrolling, and `:follow`.
- Optional background effects: `paper` (grain + fibers) and `glass` (highlight,
  sheen, bright rim).
- Optional background blur via `ext_background_effect_v1` (Hyprland 0.57+).
- Multi-output broadcast with `--output all`.

## Build

```sh
cargo build --release
```

Requires a Wayland session and `libwayland` development headers at build time.

## Usage

```sh
# Start the overlay (reads the config, then waits for input)
wlayer

# Send a subtitle
wlayer send "Hello, world"
wlayer send "3s|This one stays for three seconds"

# Stream from stdin
some-command | wlayer send -

# Control playback
wlayer hide
wlayer pause
wlayer resume
wlayer flush
wlayer status

# Broadcast to every output
wlayer --output all
```

Run `wlayer --help` for the full protocol, including typewriter commands
(`:type`, `:speed`, `:done`, `:nl`, `:scroll`, `:follow`).

## Configuration

The config file is `$XDG_CONFIG_HOME/wlayer/config.toml` (usually
`~/.config/wlayer/config.toml`); override it with `WLAYER_CONFIG=/path/to/config.toml`.
Every key is optional. See [`config.example.toml`](config.example.toml) for the full
list and defaults.

## Layout

```
src/
  main.rs      entry point
  app.rs       startup: Wayland setup, event loop
  cli.rs       argument parsing
  config.rs    config file, sizes, colors
  overlay.rs   overlay state machine (queue, typewriter, fade, layout)
  render.rs    CPU pixel rendering and effects
  wayland.rs   protocol handlers and output enumeration
  ipc.rs       Unix-socket server, client commands, broadcast
```

## Previews

`preview.sh` renders style presets and motion demos against a live Hyprland
session (needs `grim`, `hyprctl`, `python3`; `magick` is optional). Build with
`cargo build --release` first.

```sh
./preview.sh                 # all 10 style presets + contact sheet
./preview.sh glass paper     # only matching presets
./preview.sh typewriter      # wlayer-paced character reveal
./preview.sh typewriter push # sender-paced character reveal
./preview.sh stream          # streaming line-by-line append via `send -`
./preview.sh stream push     # same, over one persistent socket
```

The `stream` demos show typewriter mode used as a scrolling log: each line is
appended with `:nl`, the bar grows until `max_height`, then follows the newest
content with a scrollbar. Outputs land in `preview/`.

## Development

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs the same three commands on every push.
