# Sonolux

*Sonolux, from Latin* sonus *"sound" +* lux *"light": sound made light.*

<p align="center">
  <img src="docs/_static/hero.webp" alt="Eight Sonolux visualizations playing side by side: aurora, pulse ring, galaxy, synthwave horizon, neon skyline, wax lamp, mandala and cymatics" width="100%">
</p>

Your music has been playing in the dark this whole time. Sonolux fixes that.

It turns whatever you are listening to into light: a **transparent layer on your desktop** that floats on top of your windows (click-through) or behind them on the desktop, and never steals a click, a **full-screen show** for parties and movie nights, or a modest window to keep an eye on while you work. It runs on Linux, on **X11 and Wayland**, on **KDE Plasma and GNOME** (and sway-like compositors), with a [preview for **Windows**](docs/windows.md), and it tries hard to behave like a polite houseguest: it falls asleep when the music stops, and you can put it on a diet with a couple of settings.

Sonolux is inspired by [GLava](https://github.com/jarcode-foss/glava), the beloved desktop visualizer, and written from the ground up under the MIT licence.

> **Status: early preview (0.1).** It builds, it dances, and it has been tested a lot, but only in a lab with no real GPU. See [Honest limitations](#honest-limitations) before you bet your movie night on it.

## Highlights

- **A desktop layer that does not get in the way.** Transparent, on top of your windows (click-through) or behind them on the desktop, on every workspace, out of Alt+Tab, never takes focus, and **click-through**: clicks go to whatever is behind it.
- **Your KDE Plasma wallpaper**, if you like: pick "Sonolux" in Plasma's wallpaper settings, with a picture under the visuals if you want one (streamed through PipeWire; see the docs for what was tested).
- **Full-screen mode** in the spirit of the old Windows Media Player and Winamp visualizers: colourful, always moving, speeding up and slowing down with the music.
- **39 visualizations**: 7 classics (bars, waveform, radial, ...), 5 retro psychedelics, and 27 brand-new scenes (auroras, galaxies, wax lamps, neon cities, cymatics, ferrofluid, ...), among them four that live only round the edges of the screen, for films and games. 21 of them are desktop-ready.
- **20 colour palettes**, or follow your desktop's accent colour, or let them drift.
- **A small GUI, a friendly CLI and a background service.** Click, type, or bind `sonolux next` to a key.
- **Built to be light.** It idles when the music stops, pausing draws nothing, and `fps`, `render_scale` and a cost label per visualization let you tune the rest (real-GPU numbers are still to come, see below). A **usage history**, like a laptop's battery history, shows how much of your processor it used, hour by hour and by visualization (`sonolux usage`, or the control panel's Usage page). It is kept [on your computer only](docs/performance.md#usage-history), and you can switch it off.
- **Your choice of GPU or CPU.** Draws on the GPU your desktop uses (on a hybrid laptop, the power-saving built-in one), falls back to the CPU by itself if it fails, and can be told to stay off the GPU (`render.gpu = "software"`).
- **Hear everything.** Follows your default output via PipeWire or PulseAudio, or reads an MPD FIFO. Left and right are kept apart, so visualizations can follow a sound from one speaker to the other.
- **Write your own.** A visualization is a folder with a TOML file and a GLSL shader. Hot reload included.

## Quick start

(This is for Linux. On **Windows**, [download and unpack the preview](docs/windows.md#get-it).)

You need a recent [Rust](https://rustup.rs) (1.89+) and a few development libraries; the [installation page](docs/installation.md) has exact package names for Debian/Ubuntu, Fedora, Arch and openSUSE. On Debian or Ubuntu:

```sh
sudo apt install build-essential pkg-config libclang-dev git \
  libpulse-dev libpipewire-0.3-dev libspa-0.2-dev libwayland-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libx11-xcb-dev \
  libxcb1-dev libxcb-shape0-dev libxcb-xfixes0-dev libxcb-randr0-dev \
  libegl1-mesa-dev libgl1-mesa-dev libfontconfig1-dev

git clone https://github.com/break-everything-dev/sonolux.git
cd sonolux
tools/install.sh            # checks the packages, builds, installs into ~/.local (--help for options)

sonolux doctor              # checks your session, graphics and audio
sonolux service enable      # starts the desktop visualizer now and at every login
```

**The first build compiles a few hundred crates.** Expect roughly 5 to 10 minutes on a laptop, and longer on 2 cores; later builds are much faster. If you already built (`cargo build --release`) and only want to install again, `tools/install.sh --no-build` skips the compile.

Play some music. That is it. (Not seeing anything? `sonolux doctor` has opinions, and the [troubleshooting page](docs/troubleshooting.md) has more.)

To remove it again, run `tools/install.sh --uninstall`: it stops Sonolux, switches off its start at login and removes the programs. Your settings, your own visualizations, the log and the usage history stay in your home folder; [Uninstalling](docs/installation.md#uninstalling) lists them and how to remove them.

## Three ways to use it

| | How | Try |
|---|---|---|
| **The control panel** | A small window with a gallery, colours, instances, usage history and settings | `sonolux-gui` |
| **The command line** | Every action and setting is one command, great for keyboard shortcuts and scripts | `sonolux next`, `sonolux set aurora`, `sonolux palette ocean`, `sonolux config set render.fps 30` |
| **The background service** | Starts with your session and sits there looking pretty | `sonolux service enable` |

```sh
sonolux fullscreen                      # party time (Esc to close)
sonolux run --mode window --preset bars # try one in a window
sonolux list presets                    # see what is on the menu
sonolux render --preset aurora --audio song.flac --duration 8 --out aurora.mp4   # no screen needed
```

## Documentation

The manual is built with Sphinx (sources in [`docs/`](docs/), ready for Read the Docs):

- [Installation](docs/installation.md) and [Getting started](docs/getting-started.md)
- [Using the control panel](docs/gui.md) and [the command line](docs/cli.md)
- [Running in the background](docs/background.md), including keyboard shortcuts for KDE and GNOME
- [On Windows](docs/windows.md): the preview, and what differs
- [Desktop mode](docs/desktop-mode.md), [the KDE Plasma wallpaper](docs/plasma-wallpaper.md) and [full-screen mode](docs/fullscreen-mode.md)
- [The gallery of all 39 visualizations](docs/visualizations/index.md) with every parameter
- [Configuration reference](docs/configuration.md), [audio setup](docs/audio.md) and [performance tuning](docs/performance.md)
- [Writing your own visualizations](docs/custom-presets.md)
- [Compatibility: what was tested, and what was not](docs/compatibility.md)
- For contributors: [architecture](docs/dev/ARCHITECTURE.md), [presets](docs/dev/presets.md), [audio](docs/dev/audio.md), [platform layer](docs/dev/platform.md) and [CONTRIBUTING.md](CONTRIBUTING.md)

To build the manual yourself: `python3 -m venv .venv && .venv/bin/pip install -r docs/requirements.txt && .venv/bin/sphinx-build -W -b html docs docs/_build/html`.

## Honest limitations

We would rather you hear it from us. Everything so far was tested in a **headless container with no GPU** (Mesa's software renderer), with simulated mouse and keyboard input.

- **No real GPU has run Sonolux yet.** We have no frame-time, power or memory numbers from real graphics hardware. Software rendering works but is slow.
- **Verified** (with injected clicks and keys): the transparent, click-through desktop layer, both "on top" and "on the desktop", on X11 with Openbox, Xfwm4, Mutter, KWin and i3, on sway, on KDE's KWin Wayland (run nested in a virtual X display so real pointer clicks could be sent), and on GNOME's Mutter through XWayland ("on top" and "on the desktop" were checked on sway, KWin Wayland, GNOME (Mutter) and Openbox, and switching while running on sway and GNOME); window and full-screen modes with keys and double-click; PipeWire, PulseAudio and MPD FIFO capture.
- **Partly verified:** KWin on X11 (transparency could not be observed).
- **Not verified:** real KDE Plasma and GNOME Shell sessions (including GNOME's desktop-icons extension), Hyprland, Cinnamon, MATE, HiDPI (drawing at the logical size with software rendering was checked on sway at scale 2) and fractional scaling (not implemented yet), multi-monitor on X11, real input devices and sound cards.
- **Windows is a preview**, tested on a cloud machine without a graphics card or speakers. No real PC has run it yet.
- **GNOME has no layer-shell**, so desktop mode there runs through XWayland.
- On X11 you need a **compositing manager** for transparency (KWin, Mutter, Xfwm4 and picom all do it).
- The Arch and openSUSE package names on the installation page were translated from the Debian ones and not tried on those systems. The Debian/Ubuntu and Fedora lists are built in CI.

The full table is on the [compatibility page](docs/compatibility.md) (and in [`docs/dev/platform.md`](docs/dev/platform.md#compatibility-matrix) with the commands to reproduce it). If you try Sonolux on real hardware, **please tell us what happened**, good or bad: [open an issue](https://github.com/break-everything-dev/sonolux/issues).

## Credits

- Sonolux is inspired by **[GLava](https://github.com/jarcode-foss/glava)** and its authors. Sonolux is a **clean-room** project: no GLava code or shaders were used, only its publicly described feature set was an inspiration. GLava is GPL-3.0; Sonolux is MIT.
- Fonts: **Inter** (on-screen display) and **Manrope** (control panel), both under the [SIL Open Font License 1.1](https://openfontlicense.org), plus egui's built-in fallback fonts in the control panel (**Ubuntu Light**, **Hack**, **Noto Emoji**, **emoji-icon-font**). Details and licences in [`THIRD_PARTY.md`](THIRD_PARTY.md).
- Built with a lot of wonderful open-source Rust crates; their licences are checked against [`deny.toml`](deny.toml).
- Some shader helpers follow MIT-licensed code by **Inigo Quilez**, **Mark Jarzynski** and **Marc Olano**, and some shaders implement published techniques (ACES tone curve, Gray-Scott, stable fluids...); all are credited in [`THIRD_PARTY.md`](THIRD_PARTY.md).
- Sonolux is an independent project. It is not affiliated with GLava, with any product or service it mentions (Windows Media Player, Winamp, VLC, Spotify, YouTube...), or with other businesses and products called Sonolux, such as the record label. All trademarks belong to their owners.

## Licence

[MIT](LICENSE). Use it, change it, share it. Fonts keep their own licences, see [`THIRD_PARTY.md`](THIRD_PARTY.md).
