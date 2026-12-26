# Performance tuning

A visualizer should never make your computer feel slow. Sonolux is built to be thrifty, and when it is not thrifty enough there are four dials. The control panel's *Usage* page and `sonolux usage` show what it actually uses. This page also says plainly what has and has not been measured.

## What it costs, honestly

* **Silent or paused: close to nothing.** When the music stops, Sonolux fades out and stops drawing; it only wakes a few times a second to check whether sound is back. A paused instance draws nothing at all. On sway the idle daemon used about one CPU tick in ten seconds.
* **Playing: it depends on your GPU, your screen and the visualization.** Every visualization is a set of GLSL shaders, and the `cost` label (low, medium, high) in the {doc}`gallery <visualizations/index>` says how demanding each one is.
* **Software rendering costs CPU time, and a lot of it on a big screen.** Without the GPU, every pixel of every frame is computed on the processor (see {ref}`keep-it-off-the-gpu`).
* **What was not measured.** All development testing ran on a machine **without a GPU**, using Mesa's software renderer (llvmpipe), which is far slower than any real graphics card. We therefore have no frame-time or power numbers from real hardware yet, and the memory figure we saw (about 125 MB) is dominated by the software renderer (about 105 MB of it); without OpenGL the daemon itself uses about 17 MB. It is not representative of GPU drivers. If you measure it on your system, we would love to know.

(see-what-it-uses)=
(usage-history)=
## See what it uses

Sonolux keeps a history of the processor time it uses, like a laptop's battery history. The control panel's *Usage* page shows it as a chart, hour by hour over the last 24 hours or day by day over the last 7, split by visualization, with suggestions for using less. On the command line:

```console
$ sonolux usage            # now, the last 24 hours and the last 7 days
$ sonolux usage --hours    # also hour by hour
```

How it is recorded:

* Each visualizer measures its own CPU time, every thread included (with software rendering, Mesa's drawing threads too), from the kernel's per-process clock. It reads the clock at most every 10 seconds, and only when it is awake anyway, to draw a frame or to check for sound. It never wakes up just to measure.
* The figures are kept in 15-minute steps for 8 days in `~/.local/state/sonolux/usage.json` (`$XDG_STATE_HOME`), written every 15 minutes and when Sonolux stops. Several visualizers add up in the same file.
* "Share of the processor" counts all cores together: 25% on a 4-core processor is one core kept busy.
* The split by visualization is an estimate. Each moment's CPU time is shared among the visualizations drawn then: by the pixels drawn with software rendering, by the frames drawn on the GPU (where the processor's part is mostly per frame).
* GPU time is not counted: on the GPU the work happens outside the processor.

**The history stays on your computer.** Sonolux has no network code and sends nothing anywhere. Still, "drawing" figures say roughly when music was playing over the last days, so you decide whether to keep them:

* **Switch it off**: *Keep a usage history* on the *Usage* page, `sonolux config set usage.history false`, or in the config file

  ```toml
  [usage]
  history = false
  ```

  Nothing is saved from then on. `sonolux usage` and the *Usage* page still show the current run, from memory, and say that the history is off.
* **Delete it**: *Delete the saved history* on the *Usage* page, or `sonolux usage --clear`.
* The environment variable `SONOLUX_USAGE_FILE` names another file; empty, it also keeps the history in memory only.

(keep-it-off-the-gpu)=
## Keep it off the GPU

By default Sonolux does not choose a GPU. On screen it draws through your compositor's (Wayland) or X server's connection, so the OpenGL driver uses the GPU your desktop runs on. That includes choices you made for all programs, such as `DRI_PRIME=1` or NVIDIA's PRIME offload variables. This is `gpu = "auto"`.

(which-gpu)=
### Systems with two GPUs

Many laptops have a GPU built into the processor and a dedicated one. In the usual hybrid setup the built-in GPU runs the screen and the desktop, and the dedicated one wakes up only for programs that ask for it, such as games. Sonolux follows the desktop, so it draws on the **built-in GPU** (`sonolux doctor` names it). That is the right choice for a visualizer:

* the built-in GPU uses far less power, and the dedicated one can stay asleep, which matters for battery life and fan noise;
* the frames are already where the desktop needs them; frames drawn on the dedicated GPU would have to be copied across to the built-in one every time;
* the visualizations are light work for any built-in GPU of the last ten years;
* games and other demanding programs keep the dedicated GPU to themselves.

If the laptop is set to let the dedicated GPU run the screen, the desktop and Sonolux use it instead. To make Sonolux alone use the dedicated GPU in hybrid mode, start it with your system's offload variables (`DRI_PRIME=1`, or `__NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia` for NVIDIA's driver); there is rarely a reason to.

On Windows, the system decides which GPU a program uses. To change it for Sonolux, open *Settings > System > Display > Graphics* and add `sonolux.exe`. Drawing on the CPU, below, is for Linux.

If you would rather keep the GPU free for a game or other programs, draw on the CPU instead:

```toml
[render]
gpu = "software"
```

This uses Mesa's llvmpipe, so it costs CPU time. Sonolux then saves where it can:

* **On a high-DPI screen it draws at the desktop's size**, and the compositor scales the picture up: at 200% that is a quarter of the pixels. This is `hidpi = "auto"`; see {ref}`high-dpi`.
* **The glow (bloom) is drawn at a lower resolution**, a quarter of 1080 lines. It looks the same, a touch softer close to bright lines.

Measured on a 4K screen (3840x2160) at 200%, one full-screen desktop visualizer at a time, in CPU time per frame on a 2-core test machine:

| | Before | Now |
|---|---|---|
| Bars, on the desktop | about 870 ms | about 150 ms |
| Edge Glow, on top of everything | about 1100 ms | about 185 ms |

That is still far more than a GPU needs. Pair software rendering with `desktop_fps = 30` (or lower), a smaller `render_scale` and the low-cost visualizations, and watch the result on the {ref}`Usage page <see-what-it-uses>`. Mesa must be installed (Debian and Ubuntu: `libegl-mesa0` and `libgl1-mesa-dri`; Fedora: `mesa-dri-drivers` and `mesa-libEGL`; Arch: `mesa`). If no CPU renderer is available, Sonolux refuses to draw rather than quietly use the GPU: the instance shows `no output`, and `sonolux status` says why.

You can set it in three ways:

* the config file, as above;
* `--gpu auto|software` on any command (or `SONOLUX_GPU`), which wins over the config file, also after `sonolux reload`;
* the control panel: Settings, Performance, *Use the GPU* (on is `auto`, off is `software`).

A change applies at once. The running visualizer restarts itself in place and keeps its instances, visualization, palette, parameters, opacity and pause state. Control commands sent meanwhile wait a moment for their answer. Unlike `fps` and `vsync`, you do not need to restart anything by hand.

The setting covers the visualizer (`sonolux run`, `daemon` and `fullscreen`), the control panel's own window, `sonolux render` (including `--thumbnails`) and what `sonolux doctor` checks.

**Headless commands.** On-screen modes follow the compositor. `sonolux render`, thumbnails and the doctor's render check draw with nothing on screen, so there is no compositor to follow. They use the driver's default device (Mesa's surfaceless platform, or else the first EGL device), and still honour `gpu`. (`sonolux daemon --headless` is a test mode with no graphics at all.)

With `auto`, you do not have to do anything if the GPU fails: see {ref}`the fall-back <gpu-fallback>` in the troubleshooting page.

## The four dials

All are in the `[render]` section of {doc}`your config <configuration>` and take effect after `sonolux reload` (`fps`, `desktop_fps`, `vsync` and `hidpi` need a restart; `sonolux reload` says so).

### 1. `fps`: how often it draws

Desktop layers are capped at `desktop_fps` (default 30), and windows and full screen at `fps` (default 60). Halving the rate halves the GPU work, and most visualizations still look smooth:

```toml
[render]
desktop_fps = 30   # the transparent desktop layer
fps = 30           # windows and full screen
```

Both are caps: the visualizer does not draw faster than this. With `vsync = true` (the default) frames are also paced to your display.

### 2. `render_scale`: how many pixels it draws

The visualizer renders at a fraction of the surface's resolution and scales the result up. Glowing, soft visuals hide this well:

```toml
[render]
render_scale = 0.5      # a quarter of the pixels
```

Range 0.1 to 2.0. Try 0.75 first. Values above 1 render more pixels than the screen has, which only makes sense on a very fast GPU.

(high-dpi)=
#### High-DPI screens

At a desktop scale of 200%, a screen has four times the pixels of its "logical" size. A graphics card draws them easily, but software rendering pays for every one. `hidpi` chooses:

```toml
[render]
hidpi = "auto"      # every pixel on the GPU; the logical size with software rendering
# hidpi = "full"    # always every pixel: sharpest
# hidpi = "logical" # always the logical size, scaled up by the compositor
```

`logical` also saves GPU power on a laptop; soft, glowing visuals hide the difference well. It applies on Wayland compositors with layer-shell (KDE Plasma, sway, Hyprland and others); X11 windows and GNOME's always draw every pixel. Like `fps`, it applies after a restart.

### 3. Idle: how fast it falls asleep

```toml
[render]
silence_timeout = 10.0   # seconds of silence before fading out and idling (0 = never)
idle_poll_hz = 4.0       # how often to check for sound while idle
```

Lower `silence_timeout` if you want the desktop to go quiet sooner. Raising `idle_poll_hz` makes it wake faster at a tiny cost.

### 4. Choose lighter visualizations

* **Smaller layer.** A desktop strip of `height = "20%"` has a fraction of the pixels of a full screen. See {doc}`desktop-mode`.
* **Pick by cost.** The 14 *low*-cost visualizations that are also desktop-ready are `bars`, `circle`, `graph`, `pulse-ring`, `hyperspace`, `wax-lamp`, `mandala`, `mirror-bars`, `phosphor`, `polygon-shards`, `radial`, `ridgeline`, `waterfall` and `wave`:

  ```toml
  [playlist]
  presets = ["bars", "pulse-ring", "mandala", "wax-lamp", "wave"]
  ```

* **Exclude the heavy ones.** The most demanding are the `high` ones, mostly simulations and ray marching. Keep them out of your rotation on modest hardware:

  ```toml
  [playlist]
  exclude = ["ferrofluid", "ink", "liquid-chrome", "reaction-diffusion", "ripples", "synthwave-horizon"]
  ```


## Other things that help

* **Pause when you are busy.** `sonolux pause` (bind it to a key, see {doc}`background`) draws nothing at all. On X11, `pause_on_fullscreen_app = true` (the default) pauses desktop layers whenever a full-screen game or video is focused.
* **Latency.** `audio.latency_ms` is 22 by default, which PipeWire turns into a 1024-sample period (about 47 wakeups a second per audio thread). A lower value such as 15 is rounded down to a 512-sample period, which doubles the wakeups and makes the whole audio system wake more often; `43` halves them again, at the price of a slightly steppier display.
* **Post-processing.** Bloom, grain and chromatic aberration are extra work on every frame. `bloom = 0` in `[render.post]` removes the glow.
* **Many monitors, many layers.** Each monitor with a layer is another surface to draw. Restrict an instance to one monitor with `output = "DP-1"`.
* **Software rendering?** If `sonolux doctor` says `llvmpipe`, you have no GPU driver for OpenGL: install your GPU's Mesa or proprietary driver. If you want it on purpose, see {ref}`keep-it-off-the-gpu`. Until then use `fps = 20`, `render_scale = 0.4` and the low-cost visualizations.
* **Very large screens.** The glow is drawn from at most 540 lines (a quarter of the screen at most), so on a 4K or high-DPI screen it costs about what it costs at 1080p.

## Check what it is doing

```console
$ sonolux usage           # processor time now and over the last day and week
$ sonolux status          # the FPS column is the measured frame rate
$ top -p $(pgrep -x sonolux)
```
