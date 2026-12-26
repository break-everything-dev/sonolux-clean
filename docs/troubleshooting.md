# Troubleshooting and FAQ

**First, run `sonolux doctor`.** It checks your session, graphics, audio, config, presets and daemon, and prints a fix next to everything it dislikes. Most of this page is the longer version of what it says.

```console
$ sonolux doctor
```

Add `-vv` to any command (or run the daemon in a terminal with `sonolux daemon -vv`) for detailed logs. If the daemon runs as a service, read them with `journalctl --user -u sonolux`.

On Windows, see also {doc}`windows`; the service, X11 and Wayland parts below do not apply there.

## Nothing appears on my desktop

* **Is it running?** `sonolux status`. If it says the daemon is not running, start it: `sonolux service enable` (or just try `sonolux daemon` in a terminal and watch for errors).
* **Is the music playing and audible to Sonolux?** After 10 seconds of silence the layer fades out on purpose. See {doc}`audio`.
* **It did not start at login.** Run `sonolux doctor`; its *Daemon* section says what happened at this login:
  * *the service is waiting for your desktop session to tell systemd its display*: your session reached its systemd target before your desktop said which display it runs on. Sonolux starts by itself once it does. If it never does, your session does not tell systemd at all: run `systemctl --user import-environment WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE` (and see your desktop's or compositor's documentation for doing that at login).
  * *skipped at this login* or *from an older Sonolux*: services from older versions gave up in that situation. Run `sonolux service install`, then `systemctl --user start sonolux`.

  To see what started your session's target early, look at the order in `journalctl --user -b | grep -E 'graphical-session|Wayland Compositor|sonolux'` and at the services that want it: `systemctl --user show graphical-session.target -p WantedBy -p RequiredBy`. A service that wants `graphical-session.target` but is started at login by `default.target` brings the target in before the desktop is up, which can affect other services too.
* **"no display found".** Sonolux needs a graphical session. From a systemd service the session variables must be known to the user manager: `systemctl --user import-environment WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE`, then `systemctl --user restart sonolux`.
* **The visualization is not desktop-ready.** Pinned to an opaque one (such as `cymatics`)? Desktop layers only use desktop-ready visualizations unless `allow_opaque_presets = true`. Check the {doc}`gallery <visualizations/index>`.
* **KDE Plasma and `layer = "background"`.** That layer can be hidden *behind* Plasma's wallpaper. Use `layer = "desktop"` (or the default, `"top"`).
* **It is there but it is a black rectangle.** See the next point.

## The desktop layer is black instead of transparent

* **On X11, transparency needs a compositing manager.** Turn on compositing in your window manager (KWin, Mutter, Xfwm4 and Marco have it built in, usually on by default) or run `picom`. `sonolux doctor` warns "no X11 compositing manager is running" when it finds none.
* Some window managers claim to composite while their compositor failed to start (KWin keeps the compositor "selection" even after it falls back). Check your window manager's compositing settings and any "compositing is not possible" message.
* On Wayland, transparency is always available; if you still see black, run `sonolux doctor` and check the *Graphics* section, and please {doc}`report it <contributing>` with your compositor and GPU.

## Clicks do not go through it

Click-through is the thing Sonolux works hardest at, so this deserves a bug report. Meanwhile:

* Check that `click_through = true` for the instance (it is the default): `sonolux config show`.
* Which layer? On X11 with a tiling window manager (i3, bspwm, awesome, dwm, ...) Sonolux uses an unmanaged window; if clicks are caught, try `x11_window_type = "override-redirect"` or `"normal-below"` in the `[[instance]]`.
* After a window manager restart (`--replace`), Sonolux re-applies click-through automatically; if it does not, `sonolux stop desktop && sonolux start desktop` is worth a try, and we want to hear about it.
* Tested configurations are listed in {doc}`compatibility`. Real input devices and real GPUs were not part of the tests.

## It is on top of my windows (or underneath them)

`layer` decides. `top` (the default) puts it on top of your windows, click-through; `desktop` (same as `bottom`) puts it behind every window, above the wallpaper. `overlay` is above everything, even full-screen apps, and covers the taskbar. To switch while it runs, use `sonolux layer desktop` or `sonolux layer top`, or the *Position* chips on the Instances page of the control panel. To keep the choice, set `layer` in the config. On X11 the window manager decides how to treat the window type; see `x11_window_type` in {doc}`desktop-mode`. "Show desktop" hides the layer on KDE X11 like any window; try `x11_window_type = "desktop"` if that bothers you.

## GNOME

* GNOME has no layer-shell, so Sonolux's desktop layer runs through **XWayland**. That is automatic; `sonolux doctor` shows `backend: x11 for the desktop`. If you disabled XWayland, desktop mode cannot work, but windows and full screen still do.
* Full-screen windows from the same process also run on XWayland on GNOME. This is expected.
* Global shortcuts: GNOME runs commands with a short `PATH`. If `sonolux next` does nothing from a shortcut, use the absolute path. See {doc}`background`.
* Full GNOME Shell sessions, and the *Desktop Icons* (DING) extension, are not yet verified.

## KDE Plasma

* On Wayland, use `layer = "top"` or `"desktop"` and `anchor`/`height` as you like; `background` can end up behind the wallpaper.
* On X11, KWin's compositor must be on for transparency.
* If the visualizer covers your desktop icons or widgets, that is the layering at work (it is above the wallpaper layer). Use `layer = "desktop"` to put it behind your windows instead. Clicks still go through, but you can make it smaller with `height`, move it with `anchor`, or lower `opacity`.
* **Shortcuts**: System Settings, Keyboard, Shortcuts, add a command. See {doc}`background`.
* A real Plasma session was not available during testing; reports are very welcome.

## The control panel says "Sonolux isn't running"

The panel talks to the daemon. Press **Start Sonolux**, or run `sonolux daemon`. If it still fails, the panel will say "Run `sonolux doctor` in a terminal to see why". Another cause is a daemon started with a custom `--socket` or `SONOLUX_SOCKET`: pass the same to the panel (`sonolux-gui --socket PATH`).

## "Sonolux is already running" (exit code 4)

Only one daemon runs per user. `sonolux status` shows it; `sonolux quit` stops it. If systemd runs it, use `systemctl --user stop sonolux`. A stale socket from a crashed daemon is removed automatically the next time you start one.

## `sonolux next` says the daemon is not running (exit code 3)

You need a daemon, or a `sonolux run` in a terminal, for control commands. Start one with `sonolux service enable`.

## My config does nothing

* `sonolux config check` finds typos (unknown keys are warned about and ignored) and bad values.
* Then `sonolux reload`, or restart the service.
* Is it the file you think? `sonolux config path` says which one is read. `--config` and `SONOLUX_CONFIG` override it.
* A setting for a visualization goes under `[presets.<id>]` and must use that visualization's parameter names. `sonolux config check` warns when it does not know a name.

## It uses too much CPU or GPU

First see how much and on what: the control panel's *Usage* page, or `sonolux usage`, shows the processor time hour by hour and by visualization ({ref}`see-what-it-uses`). Then see {doc}`performance`. The short version: `fps = 30`, `render_scale = 0.75`, and a lighter playlist. If `sonolux doctor` reports `llvmpipe`, rendering is happening on the CPU: either you chose `gpu = "software"` or your GPU's OpenGL driver is missing (see {ref}`gpu-fallback`). To keep the load off the GPU on purpose, set `render.gpu = "software"` and lower `desktop_fps`; see {ref}`keep-it-off-the-gpu`.

## It says "no output", or `sonolux run` exits with status 7

Sonolux needs OpenGL 3.3 core. OpenGL ES is not supported. If the GPU cannot draw, Sonolux switches to the CPU by itself (see below). Exit status 7 means that nothing can draw, not even on the CPU: `sonolux run` and `sonolux render` stop with it, and so does the daemon when OpenGL cannot start at all (the systemd service tries again a few times, in case a driver update was under way, then gives up). A running daemon whose windows or layers cannot draw keeps going instead: those instances show the state `no output` in `sonolux status`, with a line under the table saying why. The Graphics section of `sonolux doctor` says what fails and how to fix it: usually, install Mesa (`libegl-mesa0`, `libgl1-mesa-dri` on Debian and Ubuntu) or your GPU's drivers. If you set `gpu = "software"`, Mesa's CPU renderer must be installed too.

(gpu-fallback)=
## `sonolux status` says it draws on the CPU

Look at the Graphics line:

```console
$ sonolux status
Graphics  software (fallback) · llvmpipe (LLVM 20.1.2, 256 bits)
          the GPU failed (...); drawing on the CPU until it works again
```

* **`software (render.gpu = software)`**: you asked for this. Set `gpu = "auto"` (or switch on *Use the GPU* in the control panel) to use the GPU again.
* **`software (fallback)`**: `gpu` is `auto`, but the GPU could not draw (no OpenGL context, a broken or missing driver). The visualizer restarted itself on the CPU and kept going. The setting stays `auto`. While it is on the CPU, Sonolux checks in the background whether the GPU works again: after 30 seconds, 1, 2 and 5 minutes, then every 10 minutes (if the GPU has failed again each time it was tried, only when a graphics device appears or disappears in `/dev/dri`), and a few seconds after such a device change. When the GPU works, it switches back by itself. The line under it says what failed.
* **`software (no GPU in use)`**: `gpu` is `auto`, but the driver only offers a CPU renderer. This is normal in a virtual machine. On a real machine, install your GPU's driver.

If the GPU resets (a hang, or a driver crash), Sonolux notices instead of leaving a frozen or garbled picture, and restarts in place. If the GPU resets three times within ten minutes, it moves to the CPU and tries the GPU again later, waiting longer each time.

`sonolux render` does the same: if the GPU cannot render, it prints "sonolux: the GPU cannot render (...); rendering on the CPU instead" and carries on.

## Scary-looking messages that are harmless

Sonolux hides what it can, but a few messages come from graphics libraries and look worse than they are. If the visualizer draws, you can ignore them:

* `libEGL warning: DRI3 error: Could not get DRI3 device` and similar `libEGL warning` lines: Mesa probes for a GPU and then falls back to software rendering. Sonolux silences these by setting `EGL_LOG_LEVEL=fatal` unless you set it yourself (use `EGL_LOG_LEVEL=warning` to see them). If they matter to you, `sonolux doctor` says whether rendering is hardware or software.
* `MESA: error: ZINK: vkCreateInstance failed` or `failed to load driver: zink`: Mesa tried its Vulkan-based driver on a machine without Vulkan, then used another. Printed by Mesa, not by Sonolux; `MESA_LOADER_DRIVER_OVERRIDE=` is not needed.
* `Failed to initialize arboard clipboard` (control panel, Wayland session without Xwayland): only pasting into the panel's text fields is affected. The panel hides this message.
* `error setting XSETTINGS` and `XRandR reported that the display's 0mm in size` on X11 (no desktop settings daemon, or a virtual screen): harmless.

## Advanced: forcing a backend

`SONOLUX_BACKEND` overrides the display backend choice. Values: `auto` (default), `layer-shell`, `x11`, `wayland`. This is a diagnostic tool, for example `SONOLUX_BACKEND=x11 sonolux daemon` to force XWayland where the default does not work for you. `SONOLUX_BIN` tells the control panel where the `sonolux` program is, and `RUST_LOG` sets log filters.

## FAQ

**Does it work with Spotify, YouTube, games, VLC, MPD?** Yes: by default it listens to the output, not to a player. MPD can also feed it directly via a FIFO ({doc}`audio`).

**Does it support NVIDIA / AMD / Intel?** Sonolux uses standard OpenGL through Mesa or the vendor's driver. It was developed and tested without a GPU (software rendering), so we cannot yet vouch for any particular card. Reports welcome.

**Does it work on X11 and Wayland?** Both, on KDE, GNOME and wlroots compositors; see the honest table in {doc}`compatibility`.

**Will it block my mouse or keyboard?** The desktop layer never takes keyboard focus and passes mouse clicks through. Full-screen and window modes are normal windows and do take input (keys: {doc}`fullscreen-mode`).

**Can I use it as an animated wallpaper?** Sort of: a desktop instance with `layer = "desktop"` and `anchor = "fill"` covers the whole screen behind your windows. (With the default, `layer = "top"`, it would cover your windows.) Remember it is an overlay on top of the real wallpaper, and desktop-ready visualizations keep their background transparent.

**Can I run two at once?** Yes: add more `[[instance]]` tables, one per monitor or position ({doc}`desktop-mode`).

**Can it export video?** `sonolux render` writes PNG, GIF, MP4 and WebM files from any audio file; see {doc}`cli`.

**Is it a GLava fork?** No. It is a clean-room rewrite inspired by GLava's public feature set, sharing no code or shaders. GLava is GPL-3.0; Sonolux is MIT.

**How do I get rid of it?** `tools/install.sh --uninstall` stops it and removes it; {ref}`uninstalling` lists what stays behind and how to remove that too.
