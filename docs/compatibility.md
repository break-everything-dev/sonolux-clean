# Compatibility: what was tested, and what was not

Sonolux is brand new, and we would rather tell you exactly what has been tried than promise the moon. Everything below was tested **headlessly in a container with no GPU**: software OpenGL (Mesa llvmpipe), virtual X servers and nested or headless compositors, with injected (fake) mouse clicks and keystrokes. That is a good way to check the logic, and a poor substitute for your actual desktop. Please treat the ✗ and ~ marks as invitations to report back.

**Legend:** ✓ checked and working. ~ partly checked (see the note). ✗ not checked.

## Desktop mode, by environment

| Environment | Opens and is placed correctly | Transparent | On the desktop (behind windows) | On top | Click-through | Window and full screen |
|---|---|---|---|---|---|---|
| X11: Openbox + picom | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| X11: Xfwm4 (its own compositor) | ✓ | ✓ | ✓ | not re-checked [6] | ✓ | ✓ |
| X11: Mutter (GNOME's window manager) | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| X11: KWin (KDE) | ✓ | ~ [1] | ✓ | not re-checked [6] | ✓ | ✓ |
| X11: i3 + picom | ✓ | ✓ | ✓ | not re-checked [6] | ~ [2] | ✓ |
| X11: no window manager + picom | ✓ | ✓ | ✓ | not re-checked [6] | ~ [2] | ✗ |
| Wayland: sway (and wlroots) | ✓ | ✓ | ✓ | ✓ | ~ [3] | ✓ |
| Wayland: KDE Plasma (KWin) | ✓ | ✓ [5] | ✓ [5] | ✓ [5] | ✓ [5] | ~ [5] |
| Wayland: GNOME (Mutter, via XWayland) | ✓ | ✗ [4] | ✓ | ✓ | ~ [3] | ✓ |
| GNOME Shell (the full shell) | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ |
| Hyprland, other wlroots compositors | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ |

1. KWin's OpenGL compositor could not start in the container, so blending with the background could not be observed. Placement, hints, stacking, click-through and occlusion were checked with KWin as the window manager.
2. Without a desktop window behind it there is nothing to receive clicks, so click-through was verified with the layer on the `top` layer above a normal window instead.
3. Click-through was verified with the visualizer on the `top` layer (the default), above a window, with injected clicks reaching the window behind it.
4. There was no way to take screenshots of headless Mutter on Wayland, so what it draws could not be seen.
5. KWin was run nested inside a virtual X display, which made screenshots and real pointer clicks possible. With click-through on, every click reached the window behind the visualizer (3 of 3, in three separate runs); with it off, the visualizer took them all. The visualizer blended translucently over a window, the `bottom` layer ("on the desktop") stayed hidden under windows, the `top` layer was drawn above a window, a full-screen window covered the `top` layer but not `overlay`, "Show Desktop" hid the window and left Sonolux on screen, a switch between virtual desktops with the Slide effect kept the `bottom` layer under the windows, and windows and full screen map correctly (keys were not injected). This ran on KWin 5.27 and on KWin 6.6 (unpacked from Ubuntu 26.04's packages). It is KWin's own Wayland server, but not a full Plasma desktop on real hardware.
6. Both choices were checked on sway, KWin Wayland, GNOME (Mutter) and Openbox, and switching while running on sway and GNOME. Other window managers were checked earlier for the layer behind windows only; "on top" uses the same window hints there but was not tried again.

Versions used: Xvfb 21.1, XWayland 23.2, Mesa 25.2 (llvmpipe), picom 10.2, Openbox 3.6, Xfwm4 4.18, i3 4.23, KWin 5.27 and 6.6 (Wayland), Mutter 46.2, sway 1.9. The per-feature columns (occlusion, hotplug, idle CPU) and the commands to reproduce every run are in the developer document, [`dev/platform.md`](dev/platform.md#compatibility-matrix).

(windows-tested)=
## Windows (preview)

Checked on every change on GitHub's Windows machine, which has no graphics card, no speakers and nobody in front of it: Windows Server 2025 (the same desktop as Windows 11) with Mesa's software OpenGL (`tools/verify-windows.ps1`).

| Part | Status |
|---|---|
| Builds, and all tests of the shared code, drawing included | ✓ |
| The layer on top: placed at the bottom, transparent, clicks reach the window behind it, the focus stays where it was, not in Alt+Tab | ✓ |
| The layer on the desktop, behind the windows | ✓ |
| Full screen, a window, the control panel | ✓ opened and looked at |
| The background visualizer, its commands, start at sign-in | ✓ (the entry was run by hand, not by signing in) |
| Hearing what Windows plays | ✓ tried on the same machine with a virtual sound card: it followed a song and fell silent after it. This one is not repeated on every change |
| Real PCs: graphics cards, speakers and headphones, Windows 10, several monitors, scaling (150% and the like), battery | ✗ not checked yet |

## The KDE Plasma wallpaper

| Part | Status |
|---|---|
| Streams (`mode = "stream"`) through PipeWire with WirePlumber | ✓ frames by node id and by `object.serial`, RGBA at the frame rate, new sizes (renegotiated), pictures, pausing, nobody watching, a consumer that cannot take the format, a node PipeWire removes, a PipeWire restart, streams from the config file, owner and expiry clean-up, and a window that keeps drawing meanwhile (`tools/verify-stream.sh`) |
| Shown by KDE's PipeWire QML module | ✓ KPipeWire 5.27 (Qt 5) and KPipeWire 6.6 (Qt 6, with PipeWire 1.6 and WirePlumber 0.5, unpacked from Ubuntu 26.04's packages) showed the stream in the right place. KPipeWire 6 reads a shared-memory buffer from the start of its file, so Sonolux gives each buffer its own file; `verify-stream.sh` checks that layout |
| The wallpaper's own QML (`main.qml`, `Stream.qml`) | ~ ran on Qt 5 with small stand-ins for Plasma's wallpaper item and command engine: it started the daemon, got the stream, showed it with the picture and closed it again |
| The settings dialog (`config.qml`) | ✗ only checked for syntax (Qt 6 `qmlformat`) |
| A real Plasma 6 session | ✗ not checked yet |

## Audio

| Source | Status |
|---|---|
| PipeWire (native) | ✓ checked against a private PipeWire server with a virtual output; follows the default output when it changes; recovers after the server restarts (`tools/verify-pw-audio.sh`) |
| PulseAudio protocol (pipewire-pulse) | ✓ same checks |
| PulseAudio (standalone) | ✓ checked against a private server |
| MPD-style FIFO | ✓ checked with a real-time writer, a pause and a second writer |
| File and built-in test song | ✓ |
| Real sound cards, Bluetooth, USB audio | ✗ not checked |

## Never verified anywhere

* **Real GPUs** (Intel, AMD, NVIDIA) and their drivers. We have no frame-time or power numbers.
* **Real keyboards and mice**: all input was injected or simulated.
* **HiDPI and fractional scaling.** Integer scaling is implemented; fractional scaling (for example 150 %) is not, so such outputs render at the next integer scale and are scaled down by the compositor.
* **Multi-monitor on X11.** Hotplug logic is covered by unit tests only.
* **KDE Plasma with `plasmashell` running**, and **GNOME Shell with desktop icons (DING)**.
* **Hyprland, Cinnamon, MATE, XFCE with real panels**, and other desktops.

## Known limitations
* On GNOME, "on top" uses a dock-type window, because Mutter always keeps desktop-type windows at the bottom. "On the desktop" keeps the desktop-type window.
* GNOME has no layer-shell protocol, so desktop mode runs through XWayland, and a process that shows desktop layers runs all its windows there, including full-screen ones.
* No fractional scaling yet (see above).
* On KWin X11, "Show Desktop" hides the layer like any window (use `x11_window_type = "desktop"` if you prefer it to stay, at the cost of a stacking quirk with Plasma's desktop).
* On KDE Wayland, `layer = "background"` can be hidden behind Plasma's wallpaper; use `bottom` (or `desktop`).
* On KDE Plasma 6 Wayland, "Show Desktop" leaves Sonolux on screen (checked on KWin 6.6, both layers). On Plasma 5 Wayland it raises Plasma's desktop over the desktop layer until it ends (checked on KWin 5.27); the top layer stays.
* On Wayland, applications cannot be told that a layer is fully covered; hidden layers simply stop receiving frame callbacks (the compositor stops asking for frames), which has the same effect. On X11, full-screen applications are detected and the layer pauses.
* Desktop-ready visualizations are 21 of 39; the rest need an opaque canvas.

If your setup is not in the table, run `sonolux doctor` and tell us what it says, whether it worked or not: <https://github.com/break-everything-dev/sonolux/issues>.
