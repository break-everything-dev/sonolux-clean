# Configuration reference

Sonolux reads one TOML file:

```console
$ sonolux config path
~/.config/sonolux/config.toml
```

It is `$XDG_CONFIG_HOME/sonolux/config.toml` (on Windows `%APPDATA%\Sonolux\config.toml`), or whatever `--config PATH` / `SONOLUX_CONFIG` says. **Every setting has a default**, so a missing or empty file is perfectly valid. You only write what you want to change.

```console
$ sonolux config init       # write a commented starting point
$ sonolux config edit       # open it in $EDITOR, then check it
$ sonolux config check      # validate; warns about unknown keys
$ sonolux config show       # the effective settings (file + defaults)
$ sonolux reload            # apply the file to the running daemon
```

`config check` reports unknown keys and unknown visualization parameters as **warnings** (they are ignored) and bad values as **errors**, all of them at once. Numbers must be finite (`nan` and `inf` are refused) and within the ranges below. The daemon, `sonolux run` and `sonolux reload` apply the same checks: a file with errors is refused with the same messages (the daemon does not start, exit status 5) instead of being replaced by the defaults. The control panel's Settings page edits this same file and preserves your comments.

`sonolux reload` applies everything at once, except `fps`, `desktop_fps`, `vsync`, `hidpi`, `idle_poll_hz` and switching `pause_on_fullscreen_app` on: the running visualizer sets up its frame pacing and full-screen watcher once, so `reload` names those keys and they apply at the next start (`systemctl --user restart sonolux`, or `sonolux quit` and start it again). `gpu` is not one of them: when you change it, the visualizer restarts itself in place, keeps its instances and applies it at once. A file with errors is refused by `reload`, and the running configuration is kept.

The file has these parts: `default_instance` at the very top (see {ref}`instances <config-instances>`), `[audio]`, `[analysis]`, `[render]` (with `[render.post]`), `[playlist]`, `[usage]`, any number of `[[instance]]` tables, and `[presets.<id>]` tables. A complete annotated example is at the {ref}`end of this page <full-example>`.

## `[audio]`: where the sound comes from

| Key | Type | Default | Meaning |
|---|---|---|---|
| `backend` | string | `"auto"` | `"auto"` (native PipeWire if it answers, else PulseAudio; on Windows `"wasapi"`), `"pulse"` (PulseAudio or pipewire-pulse), `"pipewire"`, `"wasapi"` (what Windows plays; Windows only), `"fifo"` (raw PCM from a named pipe; not on Windows), `"file"` (an audio file), or `"synthetic"` (built-in test song). |
| `device` | string | unset | The source to capture. Unset means *the monitor of the default output*, i.e. whatever plays on your speakers. `sonolux doctor` shows what it found. |
| `fifo_path` | path | `"/tmp/mpd.fifo"` | The named pipe for `backend = "fifo"`. |
| `fifo_sample_rate` | integer | `44100` | Sample rate of the FIFO data (the pipe carries no header), 8000 to 192000. It must be 16-bit stereo. |
| `file` | path | unset | The audio file for `backend = "file"`. |
| `sample_rate` | integer | `48000` | Requested capture sample rate, 8000 to 192000 Hz. |
| `latency_ms` | integer | `22` | Size of the audio chunks asked for, in ms, 1 to 1000. 22 matches PipeWire's usual quantum; lower asks the whole audio graph to run faster. See {ref}`latency`. |

Details and troubleshooting are in {doc}`audio`.

## `[analysis]`: how audio becomes visuals

| Key | Type | Default | Meaning |
|---|---|---|---|
| `fft_size` | integer | `8192` | FFT window in samples. Must be a power of two from 256 to 16384. Larger gives finer bass and a slightly slower response; the window is shaped so that 8192 still shows a sound about 10 ms after it arrives. |
| `min_freq` | float | `30.0` | Lowest frequency shown, 1 to 96000 Hz. Must be below `max_freq`. |
| `max_freq` | float | `16000.0` | Highest frequency shown, 1 to 96000 Hz. |
| `sensitivity` | float | `1.5` | Gain applied after automatic gain control, 0.01 to 100. Raise it for quiet music. |
| `auto_gain` | boolean | `true` | Keep visuals lively at any volume. |
| `attack` | float | `0.0` | Rise smoothing, 0 to 1 (0 = instant). Anything above 0 delays the picture: 0.35 lags by about 30 ms. |
| `decay` | float | `0.5` | Fall smoothing, 0 to 1 (higher = slower fall). *Smoothing* in the control panel. It does not delay rises. |
| `beat_sensitivity` | float | `0.75` | Beat detector multiplier, 0.05 to 20. Higher finds more beats. |
| `music_time_reactivity` | float | `1.0` | How strongly loud music speeds up motion, 0 to 4. `0` is a plain clock. |
| `silence_threshold_secs` | float | `2.0` | Seconds below the noise floor before the music counts as stopped, 0 to 3600. |

## `[render]`: efficiency and look

| Key | Type | Default | Meaning |
|---|---|---|---|
| `gpu` | string | `"auto"` | What draws the visualization. `"auto"` uses the GPU your desktop uses (on a laptop with two, usually the built-in one; see {ref}`which-gpu`), and falls back to the CPU by itself if it cannot draw. `"software"` always draws on the CPU (Mesa's llvmpipe) and leaves the GPU alone; it has no effect on Windows, which has no such renderer. See {ref}`keep-it-off-the-gpu`. |
| `fps` | integer | `60` | Frame-rate cap for window and full-screen instances, 1 to 360. |
| `desktop_fps` | integer | `30` | Frame-rate cap for desktop-mode instances (the transparent layer), 1 to 360. 30 halves the cost of an always-on layer. |
| `vsync` | boolean | `true` | Wait for the display's vertical sync. |
| `render_scale` | float | `1.0` | Render resolution relative to the surface, 0.1 to 2.0. Lower is cheaper; the result is scaled up. |
| `hidpi` | string | `"auto"` | How many pixels to draw on a high-DPI screen (desktop scale 200% or more): `"full"` draws every pixel, `"logical"` the desktop's size, scaled up by the compositor (a quarter of the work at 200%). `"auto"` is `full` on the GPU and `logical` with software rendering. Wayland with layer-shell (KDE Plasma, sway, Hyprland...) only; applies after a restart. See {ref}`high-dpi`. |
| `silence_timeout` | float | `10.0` | Seconds of silence before fading out and idling, up to 86400. `0` disables idling. |
| `idle_poll_hz` | float | `4.0` | How often to check for sound while idle, 0.1 to 60 per second. |
| `pause_on_fullscreen_app` | boolean | `true` | Pause desktop layers while a full-screen application is focused (X11 and Windows). |
| `palette` | string | `"preset"` | `"preset"` (each visualization's own), `"auto"` (slowly cycling), `"accent"` (desktop accent colour), a colour such as `"#ff8800"` (a palette generated from it), or a palette id such as `"ocean"`. See {doc}`visualizations/palettes`. |
| `transition_secs` | float | `2.0` | Cross-fade length between visualizations, up to 60 seconds. `0` is a cut. |
| `osd` | boolean | `true` | Briefly show the visualization's name when it changes (window and full-screen modes). |

### `[render.post]`: post-processing

Unset values use each visualization's own suggestion. Setting one overrides it for everything.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `bloom` | float | unset | Glow strength, 0 to 4. `0` turns it off; 0.5 to 1 is typical. |
| `vignette` | float | unset | Darkened corners, 0 to 1. Opaque modes only. |
| `grain` | float | unset | Film grain, 0 to 1. |
| `chromatic_aberration` | float | unset | Colour fringing, 0 to 1. |
| `saturation` | float | `1.0` | Saturation multiplier, 0 to 3. `1` is unchanged, `0` is greyscale. |

## `[playlist]`: how visualizations take turns

| Key | Type | Default | Meaning |
|---|---|---|---|
| `presets` | list of strings | `[]` | Visualizations to rotate through. Empty means a curated selection for the instance's mode (one for desktop layers, one for full screen and windows); `["all"]` means every one that suits the instance. |
| `exclude` | list of strings | `[]` | Visualizations never to use. |
| `shuffle` | boolean | `true` | Random order instead of list order. |
| `duration_secs` | float | `60.0` | Seconds per visualization, up to 86400. `0` means only change on request. To leave just one instance on one visualization, keep it instead (its `preset`). |
| `switch_on_beat` | boolean | `true` | When the time is up, wait (a few seconds at most) for a beat so the change lands on the music. |

## `[usage]`: the usage history

| Key | Type | Default | Meaning |
|---|---|---|---|
| `history` | boolean | `true` | Keep a history of the processor time Sonolux used, for `sonolux usage` and the control panel's *Usage* page. It stays on this computer, in `~/.local/state/sonolux/usage.json`, for 8 days. `false` saves nothing. See {ref}`usage-history`. |

(config-instances)=
## `[[instance]]`: what is shown, and where

Write one `[[instance]]` table per visualizer. With none, Sonolux runs a single instance named `desktop` with the defaults below, unless the file says `default_instance = false` (above every table): then nothing starts by itself, and `sonolux start` or the control panel shows a visualizer when you want one. Removing the last instance in the control panel sets that for you. Names must be unique, 1 to 64 characters from letters, digits, `_`, `.` and `-`, starting with a letter or digit.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | `"desktop"` | Name used by the CLI (`sonolux next --instance desktop`). |
| `mode` | string | `"desktop"` | `"desktop"` (transparent, click-through, on top of your windows or on the desktop, see `layer`), `"window"` (a normal resizable window), `"fullscreen"` (opaque) or `"stream"` (no window: a PipeWire video stream that another program shows, such as the {doc}`plasma-wallpaper`; `width` and `height` in pixels set its size, 1920x1080 otherwise). |
| `output` | string | `"all"` | `"all"`, `"primary"`, or a connector name such as `"DP-1"`. See `sonolux list outputs`. |
| `preset` | string | unset | Keep this visualization: the playlist leaves it on. Unset follows the playlist. `sonolux keep` and the control panel's Keep set it for you. |
| `layer` | string | `"top"` | Desktop mode stacking. `"top"` (the default) is on top of your windows, click-through. `"bottom"` is on the desktop: above the wallpaper, behind every window. `"overlay"` is above everything, even full-screen apps, and covers panels such as the taskbar. `"background"` is with the wallpaper. Plain words work too: `"desktop"`, `"below"` and `"behind"` mean `"bottom"`; `"above"` and `"on-top"` mean `"top"`; `"wallpaper"` means `"background"`. See {doc}`desktop-mode`. |
| `anchor` | string | `"bottom"` | Desktop mode placement: `"fill"`, `"top"`, `"bottom"`, `"left"`, `"right"`, `"center"`, `"top-left"`, `"top-right"`, `"bottom-left"`, `"bottom-right"`. |
| `width` | size | `"full"` | Desktop mode. Pixels (`300` or `"300px"`, at most 16384), a percentage (`"35%"`) or `"full"`. Ignored for `top` and `bottom` anchors. |
| `height` | size | `"35%"` | Desktop mode. Same forms as `width`. Ignored for `left` and `right` anchors. |
| `margin` | four integers | `[0, 0, 0, 0]` | Desktop mode margins in pixels, `[top, right, bottom, left]`, each within -10000 to 10000. Applies to anchored edges only. |
| `opacity` | float | `1.0` | Overall opacity, 0 to 1 (desktop mode). |
| `backdrop` | float | `0.0` | Desktop mode: strength, 0 to 1, of a soft dark halo drawn behind the visuals so glowing visualizations stay readable on a light wallpaper. 0 turns it off. See {doc}`desktop-mode`. |
| `background_image` | string | unset | A picture under the visuals: an image file (PNG, JPEG, WebP or JPEG XL; `~/` and `file://` work, and relative paths are relative to the config folder), or `"wallpaper"` for your desktop's own wallpaper (KDE Plasma and GNOME; it follows changes). Works in every mode. A file that changes is shown again within about ten seconds. See {doc}`desktop-mode`. |
| `background_fit` | string | `"cover"` | How the picture fills the visualizer: `"cover"` (fills it, cropping the edges), `"contain"` (the whole picture, with black bars), `"stretch"` (fills it, ignoring the proportions) or `"center"` (actual size). `"fill"` and `"crop"` mean `"cover"`; `"fit"` means `"contain"`. |
| `click_through` | boolean | `true` | Let clicks pass through to whatever is behind (desktop mode). |
| `allow_opaque_presets` | boolean | `false` | Also allow visualizations that are not desktop-ready (they paint an opaque rectangle), in the rotation and from `sonolux set`. Without it, a desktop instance refuses them with an error. |
| `x11_window_type` | string | `"auto"` | X11 only: `"auto"`, `"desktop"`, `"normal-below"`, `"dock"` or `"override-redirect"`. See {doc}`desktop-mode`. |
| `autostart` | boolean | `true` | Start this instance when the daemon starts. |

## `[presets.<id>]`: visualization parameters

Each visualization has its own parameters (speed, number of bars, mirror on or off, ...). Defaults for them go in a table named after the visualization:

```toml
[presets.aurora]
speed = 1.2
scenery = false

[presets.bars]
bars = 96
rounded = true
```

Values are numbers, `true`/`false`, or colours as `"#rrggbb"` strings. The parameters, their ranges and their defaults are listed per visualization in the {doc}`gallery <visualizations/index>`. From the terminal, `sonolux list presets --json` prints them too, and `sonolux param NAME VALUE` changes one live (until the next restart). `sonolux config check` warns about names that do not exist.

(full-example)=
## A complete annotated example

Every key, with its default. This file is checked against the real parser, so it is safe to copy. Delete whatever you do not need:

```{literalinclude} _static/example-config.toml
:language: toml
```
