# Installation

Sonolux is not in any distribution's package repositories yet, so for now you build it from source. (On Windows? {doc}`windows` has its own page, and a build to download.) It is a normal Rust project and the helper script `tools/install.sh` does the whole dance for you.

```{note}
Building takes a few minutes the first time (Rust compiles every dependency). Later builds are much faster.
```

## 1. Install Rust

You need Rust **1.89 or newer**. Distribution packages are often older (Ubuntu 24.04's is 1.75), so the easy way is [rustup](https://rustup.rs):

```console
$ curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Open a new terminal afterwards so that `cargo` is on your `PATH`, and check with `cargo --version`.

## 2. Install the build dependencies

Sonolux links against the sound servers' client libraries and the display libraries. Pick your distribution:


### Debian, Ubuntu, Linux Mint, Pop!_OS

```console
$ sudo apt install build-essential pkg-config libclang-dev git \
    libpulse-dev libpipewire-0.3-dev libspa-0.2-dev \
    libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libx11-dev libx11-xcb-dev libxcb1-dev libxcb-shape0-dev \
    libxcb-xfixes0-dev libxcb-randr0-dev \
    libegl1-mesa-dev libgl1-mesa-dev libfontconfig1-dev
```

This is the list the project itself builds with (Ubuntu 24.04).

### Fedora

This list is built and tested on every change, on the newest Fedora.

```console
$ sudo dnf install gcc gcc-c++ make pkgconf-pkg-config clang-devel git \
    pulseaudio-libs-devel pipewire-devel \
    wayland-devel libxkbcommon-devel libxkbcommon-x11-devel \
    libX11-devel libxcb-devel \
    mesa-libEGL-devel mesa-libGL-devel fontconfig-devel
```

### Arch Linux and Manjaro

Arch packages ship their headers, so you only need the libraries themselves:

```console
$ sudo pacman -S --needed base-devel clang git \
    libpulse pipewire wayland libxkbcommon libxkbcommon-x11 \
    libx11 libxcb mesa libglvnd fontconfig
```

### openSUSE (Tumbleweed and Leap)

```console
$ sudo zypper install gcc gcc-c++ make pkg-config clang-devel git \
    libpulse-devel pipewire-devel \
    wayland-devel libxkbcommon-devel libxkbcommon-x11-devel \
    libX11-devel libxcb-devel \
    Mesa-libEGL-devel Mesa-libGL-devel fontconfig-devel
```

```{warning}
The Debian/Ubuntu and Fedora lists are built and tested on every change (Ubuntu 24.04 and the newest Fedora). The Arch and openSUSE names are translations of the same libraries and were **not** tried on those systems. If your build stops with a "package not found" or "cannot find -l..." message, install the matching `-devel` package and please [tell us](https://github.com/break-everything-dev/sonolux/issues) so we can fix this page.
```

### What you need at run time

* **A sound server**: PipeWire (with or without `pipewire-pulse`) or PulseAudio. MPD users can use its FIFO output instead; see {doc}`audio`.
* **OpenGL**: Mesa or your GPU's driver, giving OpenGL 3.3 core (OpenGL ES is not supported). Software rendering works but is slow, and Mesa is also what Sonolux falls back on if your GPU cannot draw; see {doc}`performance`.
* **A Wayland or X11 session.** For the transparent desktop layer on X11 you also need a compositing manager (see {doc}`desktop-mode`).
* **ffmpeg** (optional): only needed for `sonolux render` to write `.mp4`, `.webm` or `.gif` videos.

## 3. Build and install

```console
$ git clone https://github.com/break-everything-dev/sonolux.git
$ cd sonolux
$ tools/install.sh
```

It first checks that Rust and the development libraries the build needs are installed, and names the packages to install if something is missing (`tools/install.sh --check` runs only this check). Then it builds release binaries and installs under `~/.local`:

| What | Where (under the prefix) |
|---|---|
| `sonolux` and `sonolux-gui` | `bin/` |
| Desktop entries (app menu) | `share/applications/` |
| Icons | `share/icons/hicolor/` |
| AppStream metadata | `share/metainfo/` |
| systemd user unit | `share/systemd/user/` (per-user prefix) or `lib/systemd/user/` (system prefix) |
| Man pages (`man sonolux`, `man sonolux-render`, ...) | `share/man/man1/` |
| Bash, Zsh and Fish completions | `share/bash-completion/`, `share/zsh/site-functions/`, `share/fish/vendor_completions.d/` |
| Gallery thumbnails | `share/sonolux/thumbnails/` |
| Licence files | `share/doc/sonolux/` |

Make sure `~/.local/bin` is on your `PATH` (most distributions add it automatically once the directory exists; log out and in again if `sonolux` is not found). Then check your setup:

```console
$ sonolux --version
$ sonolux doctor
```

`sonolux doctor` inspects your session, graphics, audio, config and daemon, and tells you what to do about anything that looks off. It is the first thing to run when something is wrong.

### Install options

```console
$ tools/install.sh --help
```

| Option | Meaning |
|---|---|
| `--prefix DIR` | Install under `DIR` instead of `~/.local`. Also settable with `PREFIX`. For a system-wide install, build as yourself, then copy as root: `cargo build --release --locked -p sonolux -p sonolux-gui` followed by `sudo tools/install.sh --prefix /usr/local --no-build`. |
| `--destdir DIR` | Stage the files below `DIR` instead of the real filesystem, for packagers. Also settable with `DESTDIR`. |
| `--no-build` | Do not run `cargo`; use binaries you built already (in `target/release`). |
| `--bin-dir DIR` | Take the binaries from `DIR` (implies `--no-build`). |
| `--no-man`, `--no-completions` | Skip those parts. |
| `-n`, `--dry-run` | Print what would happen and change nothing. |
| `--notices FILE` | Install `FILE` as the third-party licence notices instead of generating them. |
| `--skip-notices` | Stage a package without the licence notices (see below). |
| `--uninstall` | Stop Sonolux, switch off its start at login, remove everything the script installed, and say what is left. |
| `--purge` | With `--uninstall`: also delete the log, the cached thumbnails and the usage history. |

### Packagers

The script is written for packaging: build once, then stage with your prefix.

```console
$ cargo build --release --locked -p sonolux -p sonolux-gui
$ PREFIX=/usr DESTDIR="$pkgdir" tools/install.sh --no-build
```

The systemd unit is rendered with the final binary path (`/usr/bin/sonolux`), without the `DESTDIR`.

**The licence notices are part of the package.** The programs link a few hundred Rust crates whose licences require their notices to travel with binary copies. The script generates them with `python3` and `cargo` on every run and installs them as `share/doc/sonolux/THIRD_PARTY_LICENSES.txt`. If it cannot (no Python, or a build sandbox without the crates' sources), staging a package stops with an error. Generate the file where the crates are available and hand it over:

```console
$ python3 tools/third_party_licenses.py > notices.txt
$ PREFIX=/usr DESTDIR="$pkgdir" tools/install.sh --no-build --notices notices.txt
```

`--skip-notices` is for packages that ship the notices in another way.

### Build by hand

If you prefer not to use the script:

```console
$ cargo build --release -p sonolux -p sonolux-gui
$ ./target/release/sonolux doctor
```

The two programs are `target/release/sonolux` (the command line, daemon and renderer) and `target/release/sonolux-gui` (the control panel). Keep them in the same directory (or both on your `PATH`) so that `sonolux gui` and the GUI's "Start Sonolux" button can find each other.

## Updating

Pull the new sources and run `tools/install.sh` again. If Sonolux is running, restart it so it picks up the new binary:

```console
$ git pull
$ tools/install.sh
$ systemctl --user restart sonolux      # if you use the systemd service
```

(Without systemd: `sonolux quit`, then start it again.)

(uninstalling)=
## Uninstalling

If Plasma uses the Sonolux wallpaper, choose another wallpaper first. Then, from the source folder:

```console
$ tools/install.sh --uninstall
```

This stops Sonolux, switches off its start at login (the systemd service or the autostart entry, however you switched it on), and removes everything `tools/install.sh` installed. `--dry-run` shows what it would do. If you installed with another `--prefix`, pass the same one here. If you installed as root, for example into `/usr/local`, run `sonolux service uninstall` as each user first: root cannot reach the users' sessions.

Files that belong to you or that Sonolux wrote while it ran are left in place, and the script lists the ones it finds:

| Left in place | What it is | Remove it with |
|---|---|---|
| `~/.config/sonolux/` | Your settings, and the control panel's | `rm -r ~/.config/sonolux` |
| `~/.local/share/sonolux/presets/` | Visualizations you added | `rm -r ~/.local/share/sonolux` |
| `~/.cache/sonolux/` | The daemon's log (`daemon.log`, `daemon.log.old`) and thumbnails you rendered | `tools/install.sh --uninstall --purge` |
| `~/.local/state/sonolux/` | The usage history ({ref}`usage-history`) | `tools/install.sh --uninstall --purge` |
| `target/` in the source folder | The build (several gigabytes) | delete the source folder |
| `~/.cargo`, `~/.rustup`, the `-dev` / `-devel` packages | What you installed to build Sonolux; other programs may need them too | `rustup self uninstall`, your package manager |

If you added the Plasma wallpaper with `sonolux wallpaper install` from a package or another prefix, `sonolux wallpaper uninstall` removes it; run that before you remove the programs.

These are the default places. If you set `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME` or `XDG_STATE_HOME`, look there. Sonolux writes nothing else outside its runtime socket, which disappears when you log out.
