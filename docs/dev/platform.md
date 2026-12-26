# Platform layer (`sonolux-platform`)

The platform crate owns everything between the renderer and the display
server: surfaces, OpenGL contexts, frame pacing, input (keys, double-click,
pointer auto-hide), output enumeration and hotplug, and the hints that make a
desktop visualizer behave: **transparent, on top of your windows (or behind them, your choice), on every
workspace, out of taskbars and Alt+Tab, never focused, and click-through**.

Click-through is the feature users notice when it breaks, so it gets the
most attention here: it is implemented the same way everywhere (an **empty
input region**), kept in place when window managers rebuild their frames, and
verified with real injected clicks on six X11 window managers, sway and GNOME
(Mutter) Wayland. See the [compatibility matrix](#compatibility-matrix).

## API in one page

```rust
pub trait AppHandler<E: Send + 'static> {
    fn started(&mut self, proxy: &PlatformProxy<E>) {}                 // once, before surfaces
    fn surface_ready(&mut self, ctx: &mut SurfaceContext<'_>);          // GL current
    fn surface_resized(&mut self, id: SurfaceId, size: Size);           // GL current
    fn surface_closed(&mut self, id: SurfaceId);                        // GL current (if ever ready)
    fn draw(&mut self, ctx: &mut SurfaceContext<'_>, now: Instant) -> DrawResult; // Continue | Idle
    fn key(&mut self, id: SurfaceId, key: Key, proxy: &PlatformProxy<E>) {}
    fn user_event(&mut self, event: E, proxy: &PlatformProxy<E>);
    fn idle_tick(&mut self, now: Instant) -> DrawResult;
    fn occlusion_changed(&mut self, id: SurfaceId, occluded: bool) {}
    fn outputs_changed(&mut self, outputs: &[OutputInfo], proxy: &PlatformProxy<E>) {}
    fn fullscreen_changed(&mut self, id: SurfaceId, fullscreen: bool) {}
}
pub fn run<E, H: AppHandler<E>>(initial: Vec<SurfaceSpec>, opts: PlatformOptions, handler: H)
    -> Result<(), PlatformError>;
pub fn detect_environment() -> EnvironmentInfo;   // also implements Display (for `sonolux doctor`)
pub fn list_outputs() -> Result<Vec<OutputInfo>, PlatformError>;
```

`PlatformProxy<E>` (`Clone + Send`): `send_event`, `create_surface(spec) ->
SurfaceId` (the id is allocated immediately; `surface_ready` follows, or
`surface_closed` if creation fails), `destroy_surface`, `set_fullscreen`,
`wake`, `quit`.

`SurfaceContext` accessors: `id`, `gl` (`&Arc<glow::Context>`), `gl_api`
(always `Gl`: desktop OpenGL 3.3 core), `size` (physical px), `scale`,
`mode`, `transparent`, `output`, `instance`; plus `clear()` (fill with
transparent black, opaque black on opaque surfaces).

Additions to the architecture sketch, all non-breaking: `started` (so the
app can hand a proxy to its IPC thread), `fullscreen_changed`, `GlApi`,
`BackendChoice` (`auto | layer-shell | x11 | wayland`, `FromStr`),
`PlatformOptions::{expect_desktop, exit_when_no_surfaces, x11_gl, ...}`,
`EnvironmentInfo::{recommended, recommended_window, notes, ...}`, and the pure
helpers `desktop_rect` and `resolve_x11_window_type`.

### Contract details the app must know

* **One GL context per surface.** GL objects must not be shared between
  surfaces. The surface's context is current in `surface_ready`, `draw`,
  `surface_resized` and `surface_closed`; drop GL objects in
  `surface_closed` (the context is destroyed right after).
* **Premultiplied alpha.** Transparent (desktop) surfaces are composited as
  premultiplied by every compositor tested (Wayland and X11): write
  `vec4(rgb * a, a)`. Opaque surfaces use an alpha-less config.
* **Idle.** Returning `Idle` from `draw` stops frames for that surface.
  While at least one surface is idle, `idle_tick` runs at `idle_poll_hz`;
  returning `Continue` (or `proxy.wake()`) resumes every idle surface. A
  configure/resize/occlusion change also produces one frame.
* **Every `draw` must leave a complete frame.** Both backends swap after
  every `draw` call, whatever it returns, and the back buffer is undefined
  after a swap (`EGL_BUFFER_DESTROYED`; GLX likewise). Idle surfaces are
  still asked to draw when the platform must present: the first configure
  of a new surface (on Wayland the first buffer maps it), resizes, X11
  `Expose`, occlusion changes and wake-ups. A paused visualizer therefore
  re-presents its frozen picture (the renderer's `Renderer::present`
  re-runs only the final composite of the last frame, so nothing advances),
  and a surface with nothing to show calls `SurfaceContext::clear`.
* **`SurfaceSpec::for_instance`**: desktop = one surface per selected output
  (none if the named output is missing, one compositor-placed surface if the
  output list is unavailable); fullscreen = one per selected output (`"all"`
  really means every monitor; use `"primary"` for one), compositor's choice
  if nothing matches; window = exactly one, on the primary/first match.
* Keys are reported by **keysym** (layout-aware: F is the key labelled F on
  AZERTY/Dvorak). Double-click on a window/full-screen surface toggles
  full-screen inside the platform (the app gets `fullscreen_changed`). The
  pointer is hidden after `cursor_hide_delay` (2 s) without motion over a
  full-screen surface.
* `surface_closed` can arrive for surfaces that never became ready
  (creation failed, output vanished).

## Backend selection

`PlatformOptions.backend = Auto` (rule in `env::resolve`, unit-tested):

| Session | Desktop mode | Window / full-screen |
|---|---|---|
| Wayland + `zwlr_layer_shell_v1` (KDE Plasma, sway, Hyprland, other wlroots) | **layer-shell** backend: layer surface per output | xdg toplevel in the same loop (server-side decorations requested) |
| Wayland without layer-shell (GNOME/Mutter) | **winit forced to X11 → XWayland**: ARGB window, desktop hints, empty input shape | native Wayland through winit (client-side decorations by winit), *unless* desktop surfaces are needed in the same process |
| X11 | **winit X11**: ARGB window, EWMH hints, empty XShape input region | winit X11 window |

* One winit event loop is either X11 or Wayland. On GNOME, a process that
  needs desktop surfaces (any initial spec in desktop mode, or
  `opts.expect_desktop`, which the daemon should set) therefore runs entirely
  on XWayland, including its full-screen windows. A native-Wayland process
  refuses later desktop surfaces with a clear error (`surface_closed`).
* X11 is probed lazily: connecting to `DISPLAY` can start XWayland on demand
  on GNOME, which costs memory for nothing in window-only mode.
* `detect_environment()` names the Wayland compositor from the socket's
  peer process (`SO_PEERCRED` → `/proc/PID/comm`: `kwin_wayland`, `sway`,
  `mutter`/`gnome-shell`) and the X11 WM from `_NET_SUPPORTING_WM_CHECK`.

## Windows: winit backend + `windows/`

One winit event loop and one GL context (WGL) per window, as on X11; the
helper in `src/windows/` has the same functions as the one in `src/x11/`.

* **Desktop surfaces** are borderless popups with `WS_EX_TOOLWINDOW`
  (not in the taskbar or Alt+Tab), `WS_EX_NOACTIVATE` (never focused) and
  `WS_EX_LAYERED | WS_EX_TRANSPARENT` (clicks fall through). winit rewrites
  the styles when it shows a window, so ours go on afterwards.
* **Transparency** is DWM's: per-pixel alpha from an 8-bit alpha channel. Not
  every driver hands its frames over in a way that keeps it (Mesa's do not,
  and some offer it as a setting); the layer would be a black box. Before the
  first desktop surface, `windows/blend.rs` therefore tries it with two
  8-pixel windows in a corner and looks at the screen. If the lower one does
  not show through, each frame is read back and shown with
  `UpdateLayeredWindow`, which works with every driver and costs some
  processor time. `SONOLUX_WINDOWS_LAYER=direct` or `=copy` skips the trial.
* **Layers**: `top` and `overlay` are `HWND_TOPMOST`, `bottom` and
  `background` are `HWND_BOTTOM`. Drawing *behind* the desktop icons would
  need undocumented messages to Explorer, so Sonolux does not.
* **Pausing**: event hooks (`EVENT_SYSTEM_FOREGROUND`, and moves of the
  window in front) tell when a window that covers its whole monitor comes to
  the front. There is no polling.

`tools/verify-windows.ps1` checks all of this on a real desktop, with injected
clicks and screenshots.

## Wayland: layer-shell backend (sctk 0.19 + glutin EGL)

Same sctk / calloop / wayland-client versions as winit 0.30, so the
dependency tree has one copy of each. The sctk state is non-generic (sctk's
delegate macros); protocol callbacks only queue events that a small generic
driver turns into `AppHandler` calls after each dispatch.

Desktop surface setup (verified with `WAYLAND_DEBUG=1` on sway and KWin):

```
get_layer_surface(surface, output, layer=top(2) by default, bottom(1) for "desktop", "sonolux-<instance>")
set_anchor(bottom|left|right)  set_size(0, h)  set_margin(t, r, b, l)
set_exclusive_zone(0)          set_keyboard_interactivity(none)
wl_compositor.create_region() → wl_surface.set_input_region(<empty region>)
commit → configure → ack_configure → EGL surface at the configured size
```

* **Anchors**: `fill` = all edges, size 0×0; `top`/`bottom` = that edge plus
  left|right, width 0 (stretch); `left`/`right` likewise; corners = two
  edges; `center` = no anchor. Margins only apply to anchored edges (protocol
  rule). Percent sizes resolve against the output's logical size and are
  recomputed when the output changes.
* **Layers on KWin** (checked in KWin's source, `LayerShellV1Window::
  belongsToLayer`): `background` → `DesktopLayer`, the same layer as
  Plasma's own desktop window, which paints the wallpaper, so a background
  layer surface can end up *hidden behind the wallpaper*; `bottom` →
  `BelowLayer`, above Plasma's desktop and below normal windows; `top` →
  `AboveLayer`; `overlay` → `OverlayLayer`. Hence `bottom` ("on the desktop") rather than
  `background`. The default is `top` ("on top"). On sway/wlroots
  `background` sits with swaybg; `bottom` is again the safe choice behind
  windows. The exclusive zone is 0, so the strip keeps clear of panels.
* **Frame pacing**: a `wl_surface.frame` callback is requested *before*
  each swap (same commit); EGL swap interval is 0 so `eglSwapBuffers` never
  blocks. A hidden surface gets no callbacks and costs nothing. The fps cap
  is a per-surface timer with a small slack (≤ 2 ms) so a 60 Hz display at
  a 60 fps cap is not halved by jitter. A configure always forces one frame.
* **Idle**: no frame request after `Idle`; the loop then sleeps in
  `calloop::dispatch(timeout)` until the next idle tick (≈0 % CPU,
  measured: 1 CPU tick in 10 s on sway).
* **Scale**: integer `wl_surface.set_buffer_scale` from sctk's preferred
  scale; layer surfaces start at their output's scale. Fractional scaling
  (`wp_fractional_scale_v1` + viewporter) is not implemented yet: on a
  1.5× output we render at 2× and the compositor scales down.
  `PlatformOptions::buffer_scale` (`render.hidpi`) can make it 1 instead:
  the buffer has the logical size and the compositor scales it up. With
  `LogicalIfSoftware` (`hidpi = "auto"`) the driver decides from
  `GL_RENDERER` of its first context (`Surf::buffer_scale`), resizing that
  first surface before its first frame. `SurfaceContext::scale` reports the
  buffer scale, not the output's.
* **Toplevels** ask for server-side decorations (`xdg-decoration`); KWin and
  sway grant them. Compositors without the protocol get an undecorated
  window (GNOME does not use this backend).
* **Keyboard**: our own `wl_keyboard` handling with a dlopened libxkbcommon
  (`xkbcommon-dl`, like winit) for layout-correct keysyms; US key positions
  if libxkbcommon is missing. No key repeat (not needed for shortcuts).
* **Pointer**: sctk `ThemedPointer` (cursor-shape protocol or the cursor
  theme). Auto-hide uses `wl_pointer.set_cursor(serial, NULL)`.
* **Hotplug**: `outputs_changed` on new/updated/removed outputs; desktop
  surfaces on a removed output are closed (the compositor's `closed` event
  is handled too).

## X11 (and XWayland): winit backend + x11rb helpers

winit creates the window (with the ARGB visual chosen by glutin); a separate
x11rb connection sets everything winit does not, **before** the window is
mapped, so the WM sees the final state when it first manages it:

| Property | Value | Why |
|---|---|---|
| visual | 32-bit ARGB (`glutin` transparent config) | per-pixel alpha under a compositor |
| `_NET_WM_WINDOW_TYPE` | per WM (table below) | stacking and decoration policy |
| `_NET_WM_STATE` | `BELOW` (layer background/bottom) or `ABOVE` (top/overlay), `STICKY`, `SKIP_TASKBAR`, `SKIP_PAGER`, `_KDE_NET_WM_STATE_SKIP_SWITCHER` | stay below windows, every workspace, no taskbar/pager/switcher entry |
| `_NET_WM_DESKTOP` | `0xFFFFFFFF` | all workspaces (Openbox expresses sticky this way) |
| `WM_HINTS` | `input = False` (and no `WM_TAKE_FOCUS`) | never focused; KWin also keeps it out of Alt+Tab |
| `_NET_WM_USER_TIME` | 0 | do not activate on map |
| `_MOTIF_WM_HINTS` | no decorations | |
| `_NET_WM_BYPASS_COMPOSITOR` | 2 (desktop), 1 (full-screen windows) | keep compositing for alpha; allow unredirect for full-screen |
| `_COMPTON_SHADOW` | 0 | no picom shadow around the visualizer |
| XShape **input** region | empty (`ShapeRectangles(SET, INPUT, [])`) | click-through |

Window size and position come from `desktop_rect` on the monitor's RandR
rectangle (logical sizes × `Xft.dpi/96`). Windows are mapped through winit
(`set_visible`): winit unmaps any window it believes hidden when a
VisibilityNotify arrives, so mapping behind its back does not stick.

### Window type per window manager (`x11_window_type = "auto"`)

| WM (`_NET_SUPPORTING_WM_CHECK`) | Type | Reason |
|---|---|---|
| KWin | normal + `BELOW` | Plasma's desktop (plasmashell) is itself a `DESKTOP` window; KWin raises it inside the desktop layer when you click the desktop, hiding a desktop-type visualizer. The "below" layer is above the desktop layer. |
| Xfwm4, Openbox, Marco, Muffin, Metacity, unknown stacking WMs | normal + `BELOW` | same issue with xfdesktop, pcmanfm, caja, nemo desktop windows |
| Mutter / GNOME Shell | `DOCK` + `ABOVE` for top/overlay; `DESKTOP` for background/bottom | Mutter always keeps desktop-type windows at the very bottom, so "on top" needs a dock window, which Mutter keeps above normal windows and drops below full-screen ones. GNOME draws its wallpaper itself (no desktop window); Mutter neither reparents nor constrains desktop windows; a normal window the size of the screen could be auto-maximised. Mutter puts override-redirect windows in its *top* layer, so that is never used there. |
| i3, bspwm, awesome, dwm, xmonad, herbstluftwm, qtile, ... | override-redirect | a tiling WM would tile a managed window (i3 does not special-case `DESKTOP`) |
| none (no EWMH WM) | override-redirect | nothing would honour EWMH hints |

Override-redirect windows are restacked by us: lowered for background/bottom,
raised for top/overlay (after mapping and again after the first frame,
because winit's map also raises on its own connection).

### Click-through on X11: the Openbox lesson

An empty input region on the *client* window is not enough on reparenting
WMs: the pointer then hits the WM's *frame* window, which keeps a full input
region, and the click is eaten. KWin, Openbox and Xfwm4 copy the client's
input shape onto the frame, but **when** differs: verified on Openbox 3.6.1,
the frame only picks it up on a later `ShapeNotify`, not when it manages the
window, so the first test run had *zero* clicks getting through. The
fix is event-driven and also covers WM restarts (`--replace` rebuilds every
frame): the watcher thread selects `StructureNotify` on every click-through
window and **re-applies the empty input region on each `ReparentNotify` and
`MapNotify`** (a timed re-application covers the case where the watcher
could not start).

### Watcher thread (occlusion, hotplug, input shape)

A thread with its own x11rb connection blocks in `wait_for_event` (no
polling) and reports:

* the active window's rectangle when it is full-screen
  (`_NET_ACTIVE_WINDOW` + its `_NET_WM_STATE_FULLSCREEN` and geometry);
  desktop surfaces whose monitor contains its centre get
  `occlusion_changed(true)`, and the app may idle;
* RandR screen/output/CRTC changes → new monitor list → `outputs_changed`,
  desktop windows moved/resized, surfaces on removed monitors closed;
* the input-shape re-application above.

It stops on a client message to its control window.

### X servers that reset (bare Xvfb)

An X server resets itself when its last client disconnects (Xvfb, Xephyr
and a bare Xorg do, unless started with `-noreset`), and for a moment it
then accepts connections only to drop them during setup. On a server with
no window manager, the short-lived connections of `list_outputs()` and
backend detection were enough to trigger this, and window mode failed at
random ("no display server found", or winit's "Failed to open connection
to X server"; about one run in three in the sandbox, whatever
`XDG_RUNTIME_DIR` was). Two defences: connections dropped during setup
are retried for up to 1 s, and the detection connection stays open and
becomes the backend's helper connection, so the server always has a
client while winit opens its own.

### OpenGL version (both backends)

Every surface gets its own **desktop OpenGL 3.3 core** context; nothing
else is tried. The renderer's shaders are GLSL 3.30, so an OpenGL ES
context (which some ARM boards and VMs offer instead) could only produce a
blank surface, with the real reason buried in a log. Config selection
therefore only accepts configs that support desktop GL, and context
creation fails with "OpenGL 3.3 core profile is required (OpenGL ES-only
drivers are not supported)": the surface is closed (`surface_closed`)
and the error is logged at `error` level. See {doc}`graphics` for how the
app reacts (fall-back to software rendering).

### GL, vsync and frame pacing on X11

EGL first; if EGL offers no ARGB visual the backend switches to GLX
(`X11GlApi::Auto`; Mesa 25 EGL on Xvfb did offer one). The fps cap uses
`ControlFlow::WaitUntil`. With `vsync = true` only the first window or
full-screen surface swaps with interval 1 (several blocking swaps per tick
would divide the frame rate); desktop surfaces never block (the compositor
syncs them).

### XWayland on GNOME

Verified on Mutter 46 headless: auto-selection picks XWayland for desktop
mode and native Wayland for windows; the XWayland RandR monitor names match
the Wayland connector names (`Meta-0`), and specs also fall back to matching
by position. Mutter manages the window without a frame (its input region is
read from the X11 input shape, see `meta_window_x11_update_input_region`), and
injected clicks pass through it to a Wayland window behind.

## Compatibility matrix

✓ verified here, ~ partially verified (see note), ✗ not verified.
All runs are headless in the sandbox (Mesa llvmpipe, no GPU):
Xvfb 21.1.12, Xwayland 23.2.6, Mesa 25.2.8, picom 10.2, Openbox 3.6.1,
Xfwm4 4.18, i3 4.23, KWin 5.27.11 (X11 and Wayland), Mutter 46.2, sway 1.9.

| Environment | Maps, size, output | Transparent | Below windows / layer | Sticky, no taskbar, no focus | Click-through (+ control) | Top layer click-through | Window / full-screen, keys, double-click, pointer hide | Occlusion | Hotplug | Idle CPU |
|---|---|---|---|---|---|---|---|---|---|---|
| X11 Openbox + picom | ✓ | ✓ | ✓ (normal+below) | ✓ | ✓ 4/4, control 0 | ✓ 3/3 | ✓ | ✓ | ✗ | ~ |
| X11 Xfwm4 (own compositor) | ✓ | ✓ | ✓ | ✓ | ✓ 4/4, control 0 | ✓ 3/3 | ✓ | ✓ | ✗ | ~ |
| X11 Mutter | ✓ | ✓ | ✓ (desktop type) | ✓ | ✓ 4/4, control 0 | ✓ 3/3 | ✓ | ✓ | ✗ | ~ |
| X11 KWin | ✓ | ~ [1] | ✓ (normal+below) | ✓ (+ skip switcher) | ✓ 4/4, control 0 | ✓ 3/3 | ✓ | ✓ | ✗ | ~ |
| X11 i3 + picom | ✓ | ✓ | ✓ (override-redirect, lowered) | n/a | ~ [2] | ✓ 3/3 | ✓ | ✗ | ✗ | ~ |
| X11, no WM + picom | ✓ | ✓ | ✓ (override-redirect, lowered) | n/a | ~ [2] | ✓ 3/3 | ✗ | ✗ | ✗ | ~ |
| Wayland sway (wlroots) | ✓ | ✓ | ✓ (bottom under toplevel; top above) | ✓ (layer: no focus, no taskbar) | ~ [3] | ✓ 3/3, control 0 | ✓ (SSD granted) | implicit [4] | ✓ add + remove | ✓ ~0 % |
| Wayland KWin | ✓ configure + empty input region (protocol trace) | ✓ [6] (blended over a window) | ✓ [6] (bottom hidden under a window; top above) | ✓ (protocol) | ~ [3] | ✓ 3/3, control 0 [6] | ~ window + full-screen map, SSD granted; keys not injected | implicit [4] | ✗ | ✗ |
| Wayland GNOME (Mutter) via XWayland | ✓ auto-selects XWayland; names match | ✗ [5] | ✓ (desktop type, managed, unframed) | ✓ | ~ [3] | ✓ 3/3, control 0 | ✓ native Wayland window: F, F11, Esc, double-click, digits | ✗ | ✗ | ✗ |
| GNOME Shell (full shell) | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ |
| Hyprland, other compositors | ✗ (same protocols as sway) | | | | | | | | | |

Notes:

1. KWin's X11 OpenGL compositor does not start in the sandbox ("Creating
   the OpenGL rendering failed"; a plain non-GL ARGB test window is not
   blended either), so ARGB blending could not be observed. Hints,
   stacking, click-through and occlusion were verified with KWin as the WM.
2. Without a desktop window there is nothing below the bottom-layer overlay
   to log clicks except the root window; click-through was verified with the
   overlay on the top layer above a normal window instead.
3. The bottom layer sits *below* windows on Wayland, so click-through was
   verified with the overlay on the `top` layer over a toplevel, which is
   the stronger case.
4. Compositors stop frame callbacks for hidden surfaces; the app is simply
   not asked to draw. No `occlusion_changed` event on Wayland.
5. No screenshot path for headless Mutter Wayland in the sandbox (KWin: see 6).
6. KWin restricts `org_kde_kwin_fake_input` to whitelisted clients and its
   virtual backend has no input devices, so `scripts/verify-kwin-input.sh`
   runs KWin *nested* in an Xvfb window (its windowed X11 backend) and clicks
   into that window with xdotool; KWin turns those events into real
   `wl_pointer` input. Verified with both the `ring` example and the real
   `sonolux` binary (`bars`): 3/3 clicks reach a full-output toplevel through
   a `top`-layer overlay with click-through on, 0/2 with it off (negative
   control), in three consecutive runs; the default `bottom` layer stays
   hidden under the toplevel (pixel check) and the `top` layer is drawn above
   it. The nested setup exercises KWin's Wayland server and layer-shell
   implementation, not its DRM backend or a full Plasma shell.

"Idle CPU ~" on X11: idle ticks run at the poll rate and the loop waits in
`ControlFlow::WaitUntil`; measured only on sway (1 tick in 10 s). RSS in the
sandbox (~105 MB) is dominated by llvmpipe's JIT and is not representative
of hardware drivers.

Not verified anywhere: real GPUs and real input devices, HiDPI and fractional
scaling, multi-monitor X11 (RandR hotplug code path is exercised only via
unit tests and startup), Plasma with plasmashell running, GNOME Shell with
the Desktop Icons (DING) extension, Hyprland, Cinnamon/MATE.

## How to reproduce

```sh
cargo build -p sonolux-platform --examples
crates/sonolux-platform/scripts/verify-x11.sh openbox      # or xfwm4, mutter, i3, none
dbus-run-session -- crates/sonolux-platform/scripts/verify-x11.sh kwin
crates/sonolux-platform/scripts/verify-sway.sh
crates/sonolux-platform/scripts/verify-gnome.sh            # Mutter headless + XWayland
crates/sonolux-platform/scripts/verify-kwin-wayland.sh     # protocol level: layer surface, decorations, modes
crates/sonolux-platform/scripts/verify-kwin-input.sh       # real clicks, full screen, Show Desktop: KWin nested in Xvfb + xdotool (needs cargo build -p sonolux too)
tools/verify-layers.sh                                      # sway, real binary: on top, click-through, live switching (20 checks)
tools/verify-login-wait.sh                                  # daemon --wait-for-display: a login where the session target comes before the display (Wayland and X11; private D-Bus bus, examples/fake_systemd.rs for the user manager)
```

Each script starts its own servers on a random display / private
`XDG_RUNTIME_DIR`, prints `PASS`/`FAIL` lines and kills everything it
started. Tools: `examples/ring.rs` (renderer-independent demo: soft gradient
ring with premultiplied alpha, logs `EVENT ...` lines; `--mode`, `--layer`,
`--anchor`, `--x11-type`, `--backend`, `--idle-after`, ...),
`examples/platform_info.rs`, `examples/x11_click_logger.rs` (`desktop` makes it
a `DESKTOP`-type window, like desktop icons), `examples/wl_click_logger.rs`,
`examples/wl_virtual_pointer.rs` (keeps a wlroots virtual pointer so
`swaymsg seat - cursor ...` produces real pointer events).

Sandbox notes: `kwin_wayland` has a file capability that cannot be exec'd in
the container; a copy without it runs (`cp /usr/bin/kwin_wayland
/tmp/x/kwin_wayland`). Mutter's RemoteDesktop session belongs to the D-Bus
connection that created it, so input injection needs one long-lived
connection (`verify-gnome.sh` embeds a small Python/Gio helper). It also runs the real `sonolux` binary: "on top" is a dock window above a normal window with clicks passing through, `sonolux layer desktop` moves it below, and `sonolux layer top` brings the dock back.

## Known limitations

* GNOME has no layer-shell: desktop mode needs XWayland, and a process
  hosting desktop surfaces runs all its surfaces on XWayland.
* No fractional scaling yet (integer buffer scale).
* KWin X11 "Peek at desktop" / "Show desktop" hides normal+below windows like
  any other window; pick `x11_window_type = "desktop"` if that matters more
  than the plasmashell raise issue.
* KWin Wayland types layer surfaces by namespace (`dock`, `desktop`,
  `on-screen-display` ...; anything else is an ordinary window), and
  Plasma 6's Show Desktop hides ordinary windows (Dim Inactive dims them
  too). On KWin 6 (layer-shell version 4 or later) desktop surfaces are
  therefore typed: `desktop` on the `bottom` and `background` layers, `dock`
  on `top` and `overlay`. Not `dock` under the windows: the Slide effect
  draws docks above every window while it switches virtual desktops, while a
  `desktop` slides with the wallpaper. Nor `desktop` above them, which would
  slide away with the wallpaper. KWin 6 still stacks both by layer, and since
  Sonolux takes no focus, Alt+Tab skips it and Show Desktop's attempt to
  focus it changes nothing. KWin 5.27 stacks typed surfaces by type,
  so it keeps `sonolux-<instance>`; its Show Desktop raises the desktop over
  the `bottom` layer instead (`doctor` notes it). See
  `wayland/namespace.rs`; `scripts/verify-kwin-input.sh` toggles Show Desktop
  through a KWin script (`workspace.slotToggleShowDesktop()`, what Meta+D runs)
  with a background-layer stand-in desktop that takes focus on demand, as
  plasmashell's does (KWin gives Show Desktop up when it cannot focus one),
  and films a switch between two virtual desktops with Slide and Dim Inactive
  on. KWin turns animations off on a software renderer, so the script sets
  `KWIN_EFFECTS_FORCE_ANIMATIONS=1` and a private `kwinrc`.
  KWin 6.6.4 was tested by unpacking Ubuntu 26.04's `kwin-wayland` and its
  dependencies (`apt-get download` with a private index, no system change)
  and running it with its own loader: `KWIN=/path/to/wrapper
  scripts/verify-kwin-input.sh`.
* `background` layer on KDE Wayland can be hidden behind Plasma's wallpaper
  (by design of KWin's layering); keep `bottom`.
* X11 compositing detection trusts `_NET_WM_CM_S<n>` ownership; KWin keeps it
  even when its compositor failed to start.
* Occlusion is only reported on X11 (Wayland pauses implicitly), and on
  XWayland only for X11 full-screen applications.
