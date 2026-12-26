# Graphics modes and GPU recovery

This page describes how `render.gpu` works inside Sonolux, and how the visualizer falls back to the CPU and comes back. For the user's view, see {doc}`../performance` and {doc}`../troubleshooting`.

## Modes

`render.gpu` is `auto` (default) or `software`. `--gpu` / `SONOLUX_GPU` overrides the config, also after a reload.

* **auto**: Sonolux never picks a device. On screen it draws through the compositor's (Wayland) or X server's connection, so the driver uses the desktop's GPU, including `DRI_PRIME` and NVIDIA PRIME offload variables.
* **software**: Mesa's llvmpipe. The environment is set in `crates/sonolux-core/src/graphics.rs`: `LIBGL_ALWAYS_SOFTWARE=1`, `GALLIUM_DRIVER=llvmpipe`, `__GLX_VENDOR_LIBRARY_NAME=mesa` and `__EGL_VENDOR_LIBRARY_FILENAMES=<Mesa's glvnd vendor file>`. Previous values are saved in `SONOLUX_SAVED_GL_ENV` and restored when going back to auto. This happens before any thread exists, because the environment cannot be changed safely later.
* If no CPU renderer exists, the app refuses to draw (exit status 7, kind `no_graphics`) instead of quietly using the GPU.

On-screen modes (`run`, `daemon`, `fullscreen`) follow the compositor. `render`, thumbnails and the doctor's render check are headless: they use the driver's default device (Mesa's surfaceless platform, else the first EGL device) and still honour `render.gpu`. `daemon --headless` is a test mode with no graphics.

Windows has no CPU renderer, so only `auto` exists there: `software` is ignored with a warning, and nothing falls back.

## Restart in place

The driver's choice cannot be changed in a running process, so a mode change re-executes the program (`crates/sonolux/src/app/restart.rs`). The running state (instances, visualization, palette, parameters, opacity, pause state) is serialised as JSON into `SONOLUX_RESTART`, then `/proc/self/exe` is exec'd with the same arguments. The process id stays the same, so systemd keeps tracking it. The new image starts with the new mode's OpenGL environment. The control socket stays open: its listening descriptor and its lock are inherited (`SONOLUX_IPC_FDS`), so a client that connects during the restart waits in the listen backlog and is answered by the new image. Subscribers see their stream close (no `shutting_down` event is sent) and `sonolux events` reconnects. A quit (signal or `sonolux quit`) that arrives while a restart is pending wins over it. `sonolux render` uses the same mechanism (without instances) to fall back to the CPU.

## Detecting failure

* `crates/sonolux-platform/src/gl.rs` asks for **robust** OpenGL contexts and checks `glGetGraphicsResetStatus` and `EGL_CONTEXT_LOST`.
* `AppHandler` has two callbacks: `surface_failed` (a surface or renderer could not be created) and `graphics_lost` (a reset or lost context).
* `sonolux_platform::with_probe_context` runs a closure with a throw-away context.

## Policy

The policy lives in `crates/sonolux/src/graphics.rs` and `crates/sonolux/src/app/platform_glue.rs`.

* In auto mode, a failure restarts the process in software mode. The configured setting stays `auto`; the status shows `software (fallback)`.
* A reset restarts in place on a clean driver. Three resets within ten minutes switch to software, with later retries of the GPU that wait longer each time. On the CPU already, three losses end `sonolux run` with status 7 (a daemon stays up and reports the problem). The loss history survives restarts.
* While on the CPU because of a failure, a background probe runs in a separate short-lived process (`sonolux probe-graphics --backend …`, connecting like the visualizer's backend) after 30 s, 1, 2 and 5 min, then every 10 min, and a few seconds after a device appears or disappears in `/dev/dri`. Each failed return to the GPU starts the back-off further along; after three, only a change in `/dev/dri` triggers a probe. Failed returns are forgotten once the GPU has kept drawing for ten minutes. A probe in flight is killed and reaped when the visualizer restarts or quits.
* A start-up after a restart keeps a fall-back (software with a GPU problem) until a probe finds the GPU working, but never keeps software that was only chosen: `auto` after `software` always goes back to the GPU.
* A surface that cannot draw while other surfaces do is that surface's problem: a window or full-screen instance ends as if closed, a desktop instance stays listed as `no output` with its `problem`. Only when nothing draws does `run` exit with status 7.

## Tools

* `sonolux probe-graphics [--backend NAME] [--transparent] [--headless]` is a hidden command that prints JSON about what a context would run on. Doctor uses it, in a child process, so a crashing driver cannot take doctor down.
* `SONOLUX_DEBUG_GPU=DIR` is a test hook. This machine's renderer then counts as a GPU. `DIR/fail` makes the GPU path fail. Touching `DIR/reset` simulates a reset. Probes run every 2 seconds.
* `tools/verify-gpu-modes.sh` is the end-to-end check (headless sway and Xvfb, 51 checks): software mode, switching both ways in place (the socket answering throughout, `sonolux events` following), quick changes back and forth, fall-back, recovery, a window that cannot draw, resets, no leftover probe processes, three resets on the CPU (exit 7), a broken driver, no OpenGL at all (exit 7), `render`, `probe-graphics`, `doctor` and X11.
