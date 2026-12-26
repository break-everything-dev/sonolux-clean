# Sonolux architecture

Sonolux is an MIT-licensed music visualizer, inspired by GLava, for
Linux (and, as a preview, Windows) that runs as a transparent, click-through layer on the desktop, as an
opaque full-screen "media player" visualizer, or as a normal window, on both X11
and Wayland (KDE Plasma, GNOME, wlroots compositors).

> **Clean room rule.** GLava is GPL-3.0. Do not copy, translate or paraphrase
> GLava source code or shaders. Use only its publicly described *features* as
> inspiration. The same applies to every other project you look at: take ideas,
> never code, unless the code is MIT/Apache/CC0/Unlicense and you record the
> attribution in `THIRD_PARTY.md`.

## Goals (in priority order)

1. Beautiful, musical visualizations: motion that clearly follows the music
   (beats, bass, energy), modern colour and light, no jank.
2. Works everywhere a Linux desktop user is: X11 and Wayland; KDE and GNOME
   first, wlroots compositors too. Click-through must be reliable.
3. Light enough to leave running all day: ~0 % CPU when silent, small RAM.
4. Easy to use three ways: GUI control panel, CLI, background daemon.
5. Maintainable: small focused crates, documented contracts, tests, CI.

## Workspace layout

```
crates/
  sonolux-core/      Pure-Rust shared contracts. No GL, no audio I/O, no windowing.
                     AudioFrame, config schema, preset manifest + library loader,
                     palettes, IPC protocol, XDG paths, playlist logic, usage
                     history (format, local-time grouping).
  sonolux-audio/     Audio capture backends (PulseAudio, PipeWire, FIFO, file,
                     synthetic) and the DSP analyzer that turns samples into
                     AudioFrame (FFT, log bands, smoothing, AGC, beat/tempo).
  sonolux-render/    OpenGL 3.3 renderer: preset runtime (multi-pass, feedback
                     buffers, procedural geometry), audio textures, palettes,
                     post-processing (bloom etc.), transitions, OSD text,
                     headless EGL rendering for `sonolux render` and tests.
  sonolux-platform/  Surfaces and GL contexts: winit backend (X11 + Wayland
                     toplevels, XWayland desktop mode for GNOME), smithay
                     layer-shell backend (KDE/wlroots desktop mode), X11 desktop
                     hints, click-through, output enumeration, environment
                     detection.
  sonolux/           The `sonolux` binary: CLI, daemon, IPC server, app glue,
                     offline render command, service install, `doctor`.
  sonolux-gui/       The `sonolux-gui` control panel (egui), an IPC client.
presets/             Built-in visualizations, one directory each (see below).
presets/_lib/        GLSL library files shared by presets (`#include`).
data/                .desktop files, systemd user unit, icons, AppStream metainfo.
docs/                User docs (Sphinx + MyST) and docs/dev for contributors.
tools/               Dev tooling: test-song generator, review sheets, platform tests.
```

Dependency direction (no cycles):

```
sonolux-core  <-  sonolux-audio
              <-  sonolux-render
              <-  sonolux-platform
sonolux (bin) ->  core, audio, render, platform
sonolux-gui   ->  core (IPC client, preset metadata)
```

`sonolux-render` and `sonolux-platform` never depend on each other: the binary
glues them together. The renderer only needs a `glow::Context` that is current.

## Runtime model

One process runs **one platform backend event loop** on the main thread and can
host **several surfaces** (one per monitor in desktop mode, plus an optional
full-screen window). The daemon is simply this process started with the
instances from the config and the well-known IPC socket.

```
 capture thread --(SPSC ring buffer, f32 interleaved)--> Analyzer (main thread)
                                                            |
                                                       AudioFrame (once per tick)
                                                            v
 IPC thread --(channel + wake)--> App (main thread) --> Renderer per surface --> GL
                                       ^
 Platform backend event loop ----------+ (surface created/resized/closed, draw, keys)
```

* **Audio** is captured on its own thread and pushed into a lock-free ring
  buffer. Analysis runs on the main thread at most once per rendered tick, so
  multiple surfaces share one analysis.
* **Rendering** happens on the main thread. The platform makes the right GL
  surface current and calls the app's `draw`. The app returns whether it wants
  more frames (`Continue`) or can idle (`Idle`).
* **Idle**: when audio has been silent for `render.silence_timeout` seconds the
  app fades out, then returns `Idle`; the platform stops scheduling frames and
  polls at `render.idle_poll_hz` (default 4 Hz) so CPU stays near zero. Sound
  returning wakes it.
* **Occlusion**: on Wayland compositors stop sending frame callbacks for hidden
  surfaces, which pauses us naturally. On X11 the platform reports
  full-screen-app-focused / fully-obscured so the app can pause.
* **IPC** runs on its own thread (blocking Unix socket, JSON lines), forwards
  requests to the main thread through the platform proxy and waits for the
  reply.
* **Background pictures** (`background_image`) are decoded on helper threads
  (`crates/sonolux/src/background.rs`), shared by every renderer that shows
  them, and composited under the visuals in the renderer's final pass.
* **Waiting for the session** (`daemon --wait-for-display`, the systemd unit;
  `crates/sonolux/src/session_wait.rs`): before anything else, a daemon with
  no `WAYLAND_DISPLAY`/`DISPLAY` subscribes to the systemd user manager over
  D-Bus and re-reads its `Environment` on every `JobRemoved` (systemd sends no
  signal when its environment changes); once a display is there it
  `exec`s itself with the missing variables, keeping its pid. It also follows
  `NameOwnerChanged` of `org.freedesktop.systemd1`: the manager going away
  is an error (systemd's restart logic takes over).
* **Streams** (`mode = "stream"`, the KDE Plasma wallpaper) have no surface.
  A PipeWire thread (`crates/sonolux/src/stream.rs`) owns the driver video
  streams and sends `Tick` events while a consumer is connected. On each tick
  the main thread (`app/platform_glue/streams.rs`) reconciles every stream like
  a window, with the same `reconcile_renderer`, but into a list of operations,
  and sends them with the frame to draw to the stream render thread
  (`app/platform_glue/stream_render.rs`). That thread owns one `OfflineRenderer`
  per stream, with EGL contexts that are only ever current on it, so window
  contexts (EGL or GLX) on the main thread are never disturbed. It reads each
  frame back and hands it to the PipeWire thread, which copies it into the
  stream's shared-memory buffers. One draw per stream is in flight at a time.
* **Usage history** (`crates/sonolux/src/app/usage.rs`, format in
  `sonolux_core::usage`): `UsageMeter` lives in `AppState`. The frame loop
  calls `frame()` for each frame drawn (preset, size, software or not) and
  `tick()` from `housekeeping`, so it rides on wake-ups the loop has anyway.
  At most every 10 s it reads `CLOCK_PROCESS_CPUTIME_ID` (all threads,
  llvmpipe's included) and records a sample into 15-minute UTC slots, sharing
  the CPU time among presets by pixels (software rendering) or frames (GPU).
  When a sample opens a new slot, and on drop (quit, restart in place), it
  merges its pending slots into `$XDG_STATE_HOME/sonolux/usage.json` under a
  non-blocking `flock` on `usage.lock` and an atomic rename, so concurrent
  visualizers add up. The `usage` request, `sonolux usage` and the GUI's
  Usage page read it; `sonolux_core::usage::view` groups slots into local
  hours and days (15 minutes divides every time-zone offset).
* **High-DPI with software rendering**: the native Wayland driver picks each
  surface's buffer scale through `PlatformOptions::buffer_scale`
  (`render.hidpi`). With `auto` it reads `GL_RENDERER` from the first
  context and, if it is a CPU renderer, uses buffer scale 1: the compositor
  scales the picture up and the renderer draws a quarter of the pixels at
  scale 2. `Renderer::set_software` also starts the bloom pyramid at 270
  lines instead of 540 (one level fewer, so the glow reaches as far).

## Two systems, one codebase

Presets, analysis, renderer, daemon, CLI and control panel are the same code on
Linux and Windows. Where the systems differ there are two files with the same
interface, and `cfg` picks one, so the callers do not know:

| What | Linux | Windows |
|---|---|---|
| Folders, start-up entry, accent colour, wallpaper | `sonolux-core/src/paths.rs`, `sonolux/src/{accent,background}.rs`, `commands/service.rs` | `sonolux-core/src/windows.rs`, `sonolux/src/windows/{accent,service}.rs` |
| Control socket | `std`'s Unix sockets | the same sockets through `uds_windows` (`sonolux_core::ipc::{UnixListener, UnixStream}`) |
| Sound | `sonolux-audio/src/capture/{pipewire,pulse,fifo}.rs` | `capture/wasapi.rs` |
| Windows and layers | `sonolux-platform/src/{wayland,x11}/` | `sonolux-platform/src/windows/` |
| OpenGL without a window | `sonolux-render/src/headless_egl.rs` | `headless_wgl.rs` |
| Ending in order, file chooser, picture streams | `app/signals.rs`, `commands/misc.rs`, `stream.rs` | `sonolux/src/windows/{signals,dialog,stream}.rs` |

`use sonolux_platform::...` never names a system. New code goes into the shared
files unless it calls the system, and what one system lacks says so in plain
words instead of disappearing. Windows cannot replace a running process, so a
restart in place (`app/restart.rs`) starts a new one there, and has no CPU
renderer to fall back on (`sonolux_core::graphics::SOFTWARE_AVAILABLE`).

You do not need Windows to check most of it: with the Rust target
`x86_64-pc-windows-gnu` and mingw-w64 installed,

```sh
cargo clippy --target x86_64-pc-windows-gnu --workspace --lib --bins --tests
```

finds what does not compile. CI builds, tests and tries it on a real Windows
desktop (`tools/verify-windows.ps1`).

## Contracts

The authoritative definitions live in `crates/sonolux-core` (read the rustdoc).
Summary of the ones other crates build on:

### AudioFrame (`sonolux_core::audio`)

Produced by `sonolux_audio::Analyzer::update(dt)`, consumed by the renderer.

| Field | Meaning |
|---|---|
| `spectrum[SPECTRUM_BINS]` | Mono magnitude, log-frequency axis (~30 Hz to ~16 kHz), smoothed, auto-gain-normalised to 0..1 |
| `spectrum_left/right` | Same per channel |
| `peaks` | Falling peak-hold caps (0..1) |
| `waveform_left/right[WAVEFORM_SAMPLES]` | Latest samples, -1..1, gain-normalised, zero-crossing-aligned for stable display |
| `features.bass/low_mid/mid/high_mid/treble` | Band energies 0..1 |
| `features.energy` | Overall loudness 0..1 (AGC-normalised) |
| `features.beat` | 1.0 on a detected beat, decays to 0 (~250 ms) |
| `features.beat_count` | Increments per beat |
| `features.onset` | Spectral-flux onset strength 0..1 |
| `features.bpm` | Tempo estimate (0 if unknown) |
| `features.music_time` | Seconds that run faster when music is energetic (use for motion) |
| `features.silence` | 0 = playing, ramps to 1 after sustained silence |

### Renderer API (`sonolux_render`)

```rust
let mut r = Renderer::new(gl: Arc<glow::Context>, library: Arc<PresetLibrary>, settings: RenderSettings)?;
r.set_preset("aurora", Transition::Crossfade(Duration::from_secs(2)))?;
r.set_param("speed", ParamValue::Float(1.2))?;
r.render(&audio_frame, &FrameInfo { time, delta, width, height, opacity, transparent }, target_fbo: Option<glow::Framebuffer>)?;
r.current_preset() -> &str
// Palettes: PaletteSelector::{Preset, Named(id), Auto, Accent(Rgb)}. The app reads the desktop
// accent colour (XDG portal `org.freedesktop.appearance accent-color`, falling back to KDE
// kdeglobals / GNOME gsettings) and passes it as Accent(rgb).
// Note: uOutputResolution is the preset's output size after `render_scale`, not the surface size.
// Headless (EGL surfaceless / pbuffer) for `sonolux render`, thumbnails and tests:
let mut off = OfflineRenderer::new(width, height, library, settings)?;
off.render_frame(&audio_frame, &frame_info)? -> RgbaImage
```

### Platform API (`sonolux_platform`)

```rust
pub trait AppHandler<E: Send + 'static> {
    fn surface_ready(&mut self, ctx: &mut SurfaceContext<'_>);      // GL current; create renderer
    fn surface_resized(&mut self, id: SurfaceId, size: Size);
    fn surface_closed(&mut self, id: SurfaceId);
    fn draw(&mut self, ctx: &mut SurfaceContext<'_>, now: Instant) -> DrawResult; // Continue | Idle
    fn key(&mut self, id: SurfaceId, key: Key, proxy: &PlatformProxy<E>);
    fn user_event(&mut self, event: E, proxy: &PlatformProxy<E>);  // IPC requests etc.
    fn idle_tick(&mut self, now: Instant) -> DrawResult;             // low-rate poll while idle
}
pub fn run<E, H: AppHandler<E>>(initial: Vec<SurfaceSpec>, opts: PlatformOptions, handler: H) -> Result<()>;
PlatformProxy<E>: Clone + Send — send_event(E), create_surface(SurfaceSpec), destroy_surface(id), wake(), quit()
pub fn detect_environment() -> EnvironmentInfo;  // session type, compositor, layer-shell, xwayland
pub fn list_outputs() -> Result<Vec<OutputInfo>>;
```

Backend selection (`PlatformOptions.backend = auto`):

| Session | Desktop mode | Window / full-screen |
|---|---|---|
| Wayland + `zwlr_layer_shell_v1` (KDE, sway, Hyprland, ...) | layer-shell surface, layer `top` (default) or `bottom` ("desktop"), empty input region | xdg toplevel (same backend) |
| Wayland without layer-shell (GNOME/Mutter) | X11 window through XWayland (dock type for top, desktop type for bottom; input shape empty) | native Wayland toplevel |
| X11 | ARGB window, `_NET_WM_STATE_ABOVE` or `BELOW`, `STICKY`, `SKIP_TASKBAR/SKIP_PAGER`, no input focus, XShape input region empty (click-through), optional override-redirect | normal X11 window |

Click-through is implemented by an **empty input region**, never by window
type tricks: Wayland `wl_surface.set_input_region(empty)`, X11
`XShapeCombineRectangles(ShapeInput, none)`. That is what makes it reliable.

### IPC (`sonolux_core::ipc`)

Unix socket `$XDG_RUNTIME_DIR/sonolux/sonolux.sock` (fallback
`/tmp/sonolux-$UID/sonolux.sock`, mode 0700 directory). Newline-delimited JSON.
Each request `{"v":1,"id":N,"request":{...}}` gets one response
`{"v":1,"id":N,"response":{...}}`. A client may send `Subscribe` and then
receives `{"v":1,"event":{...}}` lines. Versioned; unknown fields ignored.

### Config (`sonolux_core::config`)

`$XDG_CONFIG_HOME/sonolux/config.toml`. Every field has a default, so an empty
or missing file is valid. CLI flags override config. See `config.rs` docs and
`docs/configuration.md`.

## Presets (visualizations)

A preset is a directory `presets/<id>/` with `preset.toml` and GLSL files. Built-in
presets are embedded into the binary; users can add or override presets in
`$XDG_DATA_HOME/sonolux/presets/<id>/`. Full reference: `docs/dev/presets.md`.

## Performance budget

| State | CPU (process, one modern core) | RSS |
|---|---|---|
| Silent / idle | < 0.5 % | < 60 MB |
| Desktop overlay, typical preset, 60 fps | < 4 % (CPU side; GPU work excluded) | < 80 MB |

Levers: FPS cap (default 60), `render_scale` (render at lower resolution and
upscale), `render.hidpi` (logical-size buffers on high-DPI screens), bloom at
reduced resolution (at most 540 lines, 270 with software rendering),
persistent GL objects (no per-frame allocation), analysis only once per tick,
idle when silent. `sonolux usage` reports what a real session costs.

## Engineering rules

* Rust stable, edition 2021, `cargo fmt`, `cargo clippy --all-targets -- -D warnings`.
* Library crates: `thiserror` errors, no `unwrap()`/`expect()` outside tests and
  provably-infallible spots (comment why). Binaries: `anyhow` with context.
* Logging with `tracing`; no `println!` in libraries.
* Public items documented (`#![warn(missing_docs)]` in library crates).
* Unit tests next to code; integration tests in `crates/*/tests`.
* No new dependency without a reason; every dependency must be MIT-compatible
  (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode). MPL-2.0 is fine for unmodified
  dependencies, also at runtime (its terms are per file: `symphonia` and
  `option-ext` are used as published, and their source is on crates.io); list
  it. No GPL. Release binaries ship every dependency's licence notice:
  `tools/third_party_licenses.py` generates `THIRD_PARTY_LICENSES.txt`, which
  `tools/install.sh` installs.
* Conventional commits (`feat(render): ...`, `fix(platform): ...`).
