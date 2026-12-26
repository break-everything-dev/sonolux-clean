//! X11 helpers (pure x11rb, independent of winit's own connection):
//! window-manager detection, desktop-mode hints and click-through, RandR
//! monitors and a watcher thread for occlusion and hotplug.
//!
//! Click-through is an **empty XShape input region** on the client window.
//! Reparenting window managers (KWin, Openbox, Xfwm4) copy the client's input
//! shape onto their frame window; Mutter does not reparent undecorated
//! windows; override-redirect windows are never reparented. The shape is set
//! *before* mapping, and re-applied whenever a window manager (re)parents or
//! maps the window, because some WMs (Openbox) only copy it to their frame
//! on a later ShapeNotify.

pub(crate) mod outputs;
pub(crate) mod watcher;

use sonolux_core::config::{Layer, X11WindowType};
use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::properties::{WmHints, WmHintsState};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask, PropMode, StackMode,
    Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use std::io::ErrorKind;
use std::time::{Duration, Instant};

use x11rb::errors::ConnectError;

use self::outputs::X11Monitor;
use crate::error::PlatformError;

x11rb::atom_manager! {
    /// Atoms used by the platform layer.
    pub(crate) Atoms: AtomsCookie {
        UTF8_STRING,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_NAME,
        _NET_ACTIVE_WINDOW,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_BELOW,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_DEMANDS_ATTENTION,
        _NET_WM_STATE_STICKY,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        _KDE_NET_WM_STATE_SKIP_SWITCHER,
        _NET_WM_DESKTOP,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_USER_TIME,
        _NET_WORKAREA,
        _NET_CURRENT_DESKTOP,
        _NET_WM_BYPASS_COMPOSITOR,
        _COMPTON_SHADOW,
        RESOURCE_MANAGER,
        _SONOLUX_WATCHER_STOP,
        _SONOLUX_WATCH_WINDOW,
    }
}

/// Resolve [`X11WindowType::Auto`] for the window manager named `wm_name`
/// (from `_NET_SUPPORTING_WM_CHECK`; `None` = no EWMH window manager) and a
/// surface on `layer`. Other values are returned unchanged.
///
/// Why, per WM (details in `docs/dev/platform.md`):
/// * **KWin, Xfwm4, Openbox, Marco, Muffin, others**: `NormalBelow`. Their
///   desktops (plasmashell, xfdesktop, pcmanfm, caja, nemo) are themselves
///   `_NET_WM_WINDOW_TYPE_DESKTOP` windows that get raised inside the desktop
///   layer when clicked, hiding a desktop-type visualizer; the "below" layer
///   sits above the desktop layer and below normal windows.
/// * **Mutter / GNOME Shell**: `Desktop` below windows, `Dock` above them.
///   GNOME draws the wallpaper itself (no desktop window), Mutter does not
///   reparent or constrain desktop or dock windows, and a normal full-width
///   window could be auto-maximised. Mutter always keeps desktop windows at
///   the bottom, whatever their state; dock windows sit above normal ones
///   and drop below while a monitor shows a full-screen window, which is
///   just what the `top` layer means.
/// * **Tiling WMs (i3, bspwm, awesome, dwm, xmonad, ...)** and **no WM**:
///   `OverrideRedirect`. Tiling WMs would tile a managed window; with no WM
///   nothing honours EWMH hints.
pub fn resolve_x11_window_type(
    requested: X11WindowType,
    wm_name: Option<&str>,
    layer: Layer,
) -> X11WindowType {
    if requested != X11WindowType::Auto {
        return requested;
    }
    let Some(name) = wm_name else { return X11WindowType::OverrideRedirect };
    let n = name.to_ascii_lowercase();
    const TILING: &[&str] = &[
        "i3",
        "bspwm",
        "awesome",
        "dwm",
        "xmonad",
        "lg3d",
        "herbstluftwm",
        "qtile",
        "spectrwm",
        "leftwm",
        "ratpoison",
        "stumpwm",
        "notion",
    ];
    if n.contains("muffin") || n.contains("marco") || n.contains("metacity") {
        X11WindowType::NormalBelow
    } else if n.contains("mutter") || n.contains("gnome shell") || n.contains("gnome-shell") {
        if above(layer) {
            X11WindowType::Dock
        } else {
            X11WindowType::Desktop
        }
    } else if TILING.iter().any(|t| n == *t || n.starts_with(&format!("{t} "))) {
        X11WindowType::OverrideRedirect
    } else {
        X11WindowType::NormalBelow
    }
}

/// The names the winit backend uses on every system (see `crate::native`).
pub(crate) use X11Helper as Helper;
/// A window id.
pub(crate) type NativeWindow = u32;

/// An x11rb connection used next to winit's for things winit does not do.
pub(crate) struct X11Helper {
    pub(crate) conn: RustConnection,
    pub(crate) root: Window,
    pub(crate) screen: usize,
    pub(crate) atoms: Atoms,
    input_shape: bool,
}

impl std::fmt::Debug for X11Helper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11Helper").field("root", &self.root).field("screen", &self.screen).finish()
    }
}

/// How long a connection that the X server drops during setup is retried.
const CONNECT_RETRY: Duration = Duration::from_secs(1);

/// Connect to `$DISPLAY` (or `display`), riding out a server reset.
///
/// An X server resets itself when its last client disconnects (Xvfb,
/// Xephyr and a bare Xorg do, unless started with `-noreset`), and for a
/// moment afterwards it accepts connections only to drop them during setup.
/// Our own short-lived probe connections (`list_outputs`, backend
/// detection) can cause exactly that on a server with no window manager,
/// which made window mode fail at random under a bare Xvfb. A dropped setup
/// is therefore retried for up to [`CONNECT_RETRY`]; a missing server or a
/// malformed `DISPLAY` fails at once.
pub(crate) fn connect_display(display: Option<&str>) -> Result<(RustConnection, usize), ConnectError> {
    let deadline = Instant::now() + CONNECT_RETRY;
    loop {
        match x11rb::connect(display) {
            Err(ConnectError::IoError(e)) if is_reset(e.kind()) && Instant::now() < deadline => {
                tracing::debug!("X connection dropped during setup ({e}); retrying");
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

/// Errors seen while a resetting X server drops new connections.
fn is_reset(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::UnexpectedEof
            | ErrorKind::BrokenPipe
    )
}

impl X11Helper {
    /// Connect to `$DISPLAY` (or `display`).
    pub(crate) fn connect(display: Option<&str>) -> Result<Self, PlatformError> {
        let (conn, screen) = connect_display(display).map_err(PlatformError::x11)?;
        let root =
            conn.setup().roots.get(screen).map(|s| s.root).ok_or_else(|| PlatformError::x11("no screen"))?;
        let atoms = Atoms::new(&conn).map_err(PlatformError::x11)?.reply().map_err(PlatformError::x11)?;
        // Input shapes need SHAPE >= 1.1.
        let input_shape = conn.extension_information(shape::X11_EXTENSION_NAME).ok().flatten().is_some()
            && conn
                .shape_query_version()
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 1));
        Ok(Self { conn, root, screen, atoms, input_shape })
    }

    /// The monitors, empty when the server cannot say.
    pub(crate) fn monitors(&self) -> Vec<X11Monitor> {
        outputs::query_monitors(&self.conn, self.root).unwrap_or_default()
    }

    /// Whether the server supports input shapes (needed for click-through).
    pub(crate) fn has_input_shape(&self) -> bool {
        self.input_shape
    }

    /// Name of the EWMH window manager, if one is running.
    pub(crate) fn wm_name(&self) -> Option<String> {
        wm_name(&self.conn, self.root, &self.atoms)
    }

    /// Whether a compositing manager owns `_NET_WM_CM_S<screen>` (needed for
    /// ARGB transparency).
    pub(crate) fn compositing(&self) -> bool {
        let name = format!("_NET_WM_CM_S{}", self.screen);
        let Ok(Ok(atom)) = self.conn.intern_atom(false, name.as_bytes()).map(|c| c.reply()) else {
            return false;
        };
        self.conn
            .get_selection_owner(atom.atom)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.owner != x11rb::NONE)
    }

    /// Set every desktop-mode property on an **unmapped** window.
    /// `layer` `background`/`bottom` keep it below normal windows
    /// (`_NET_WM_STATE_BELOW`), `top`/`overlay` above them (`_NET_WM_STATE_ABOVE`).
    pub(crate) fn prepare_desktop(
        &self,
        win: Window,
        kind: X11WindowType,
        layer: Layer,
        click_through: bool,
    ) -> Result<(), PlatformError> {
        let a = &self.atoms;
        let c = &self.conn;
        let wtype = match kind {
            X11WindowType::Desktop | X11WindowType::OverrideRedirect => a._NET_WM_WINDOW_TYPE_DESKTOP,
            X11WindowType::Dock => a._NET_WM_WINDOW_TYPE_DOCK,
            X11WindowType::NormalBelow | X11WindowType::Auto => a._NET_WM_WINDOW_TYPE_NORMAL,
        };
        c.change_property32(PropMode::REPLACE, win, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[wtype])
            .map_err(PlatformError::x11)?;
        // EWMH: a client may set _NET_WM_STATE before mapping; the WM reads it
        // when it manages the window.
        let states = self.desktop_states(layer);
        c.change_property32(PropMode::REPLACE, win, a._NET_WM_STATE, AtomEnum::ATOM, &states)
            .map_err(PlatformError::x11)?;
        c.change_property32(PropMode::REPLACE, win, a._NET_WM_DESKTOP, AtomEnum::CARDINAL, &[0xFFFF_FFFF])
            .map_err(PlatformError::x11)?;
        // 0 = "do not focus this window when it is mapped".
        c.change_property32(PropMode::REPLACE, win, a._NET_WM_USER_TIME, AtomEnum::CARDINAL, &[0])
            .map_err(PlatformError::x11)?;
        // 2 = never unredirect: we need compositing for per-pixel alpha.
        c.change_property32(PropMode::REPLACE, win, a._NET_WM_BYPASS_COMPOSITOR, AtomEnum::CARDINAL, &[2])
            .map_err(PlatformError::x11)?;
        // picom/compton: no shadow around the visualizer.
        c.change_property32(PropMode::REPLACE, win, a._COMPTON_SHADOW, AtomEnum::CARDINAL, &[0])
            .map_err(PlatformError::x11)?;
        // ICCCM: input=false and no WM_TAKE_FOCUS => the WM never gives us
        // keyboard focus, and KWin keeps us out of Alt+Tab.
        let mut hints = WmHints::new();
        hints.input = Some(false);
        hints.initial_state = Some(WmHintsState::Normal);
        hints.set(c, win).map_err(PlatformError::x11)?;
        if click_through {
            self.set_click_through(win)?;
        }
        c.flush().map_err(PlatformError::x11)?;
        Ok(())
    }

    fn desktop_states(&self, layer: Layer) -> [u32; 5] {
        let a = &self.atoms;
        [
            if above(layer) { a._NET_WM_STATE_ABOVE } else { a._NET_WM_STATE_BELOW },
            a._NET_WM_STATE_STICKY,
            a._NET_WM_STATE_SKIP_TASKBAR,
            a._NET_WM_STATE_SKIP_PAGER,
            a._KDE_NET_WM_STATE_SKIP_SWITCHER,
        ]
    }

    /// The EWMH work area of the current desktop (the screen minus panels
    /// and docks), in root pixels, if the window manager publishes one.
    pub(crate) fn work_area(&self, _monitor: &X11Monitor) -> Option<crate::spec::Rect> {
        let a = &self.atoms;
        let card = |prop, len| {
            self.conn
                .get_property(false, self.root, prop, AtomEnum::CARDINAL, 0, len)
                .ok()?
                .reply()
                .ok()?
                .value32()
                .map(Iterator::collect::<Vec<u32>>)
        };
        let desktop = card(a._NET_CURRENT_DESKTOP, 1).and_then(|v| v.first().copied()).unwrap_or(0) as usize;
        let areas = card(a._NET_WORKAREA, 4 * 64)?;
        let r = areas.chunks_exact(4).nth(desktop).or_else(|| areas.chunks_exact(4).next())?;
        let (x, y) = (i32::try_from(r[0]).ok()?, i32::try_from(r[1]).ok()?);
        (r[2] > 0 && r[3] > 0).then(|| crate::spec::Rect::new(x, y, r[2], r[3]))
    }

    /// Empty input region: the X server delivers pointer events to whatever
    /// is below, as if the window were not there.
    pub(crate) fn set_click_through(&self, win: Window) -> Result<(), PlatformError> {
        if !self.input_shape {
            return Err(PlatformError::Unsupported(
                "X server lacks SHAPE 1.1 input shapes; click-through unavailable".into(),
            ));
        }
        self.conn
            .shape_rectangles(
                shape::SO::SET,
                shape::SK::INPUT,
                x11rb::protocol::xproto::ClipOrdering::UNSORTED,
                win,
                0,
                0,
                &[],
            )
            .map_err(PlatformError::x11)?;
        self.conn.flush().map_err(PlatformError::x11)
    }

    /// Restack an unmanaged (override-redirect) window ourselves: to the
    /// bottom for `background`/`bottom`, to the top for `top`/`overlay`.
    /// (Managed windows are stacked by the WM from `_NET_WM_STATE`.)
    pub(crate) fn restack(&self, win: Window, layer: Layer) -> Result<(), PlatformError> {
        let mode = if above(layer) { StackMode::ABOVE } else { StackMode::BELOW };
        self.conn
            .configure_window(win, &ConfigureWindowAux::new().stack_mode(mode))
            .map_err(PlatformError::x11)?;
        self.conn.flush().map_err(PlatformError::x11)
    }

    /// Ask the WM (again) for the desktop states, for WMs that ignore the
    /// initial property. Harmless when the states are already set.
    pub(crate) fn reassert_desktop_state(&self, win: Window, layer: Layer) -> Result<(), PlatformError> {
        let a = &self.atoms;
        let states = self.desktop_states(layer);
        for pair in states.chunks(2) {
            let data = [1, pair[0], pair.get(1).copied().unwrap_or(0), 1, 0];
            self.send_root_message(win, a._NET_WM_STATE, data)?;
        }
        self.send_root_message(win, a._NET_WM_DESKTOP, [0xFFFF_FFFF, 1, 0, 0, 0])?;
        // KWin's focus-stealing prevention flags windows whose map-and-raise
        // it refused; a visualizer never needs attention.
        self.send_root_message(win, a._NET_WM_STATE, [0, a._NET_WM_STATE_DEMANDS_ATTENTION, 0, 1, 0])?;
        self.conn.flush().map_err(PlatformError::x11)
    }

    /// `_NET_WM_BYPASS_COMPOSITOR`: 1 = please unredirect (full-screen), 0 = no preference.
    pub(crate) fn set_bypass_compositor(&self, win: Window, value: u32) -> Result<(), PlatformError> {
        let a = &self.atoms;
        self.conn
            .change_property32(
                PropMode::REPLACE,
                win,
                a._NET_WM_BYPASS_COMPOSITOR,
                AtomEnum::CARDINAL,
                &[value],
            )
            .map_err(PlatformError::x11)?;
        self.conn.flush().map_err(PlatformError::x11)
    }

    fn send_root_message(&self, win: Window, kind: u32, data: [u32; 5]) -> Result<(), PlatformError> {
        let ev = ClientMessageEvent::new(32, win, kind, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn.send_event(false, self.root, mask, ev).map_err(PlatformError::x11)?;
        Ok(())
    }

    /// Hand `win` to the watcher thread. With `click_through` it keeps the
    /// input region empty: it re-applies it whenever the window is
    /// reparented or mapped by a (possibly restarted) window manager (some
    /// WMs, Openbox, only copy a client's input shape to their frame on a
    /// later ShapeNotify). With `keep_on_top` (an override-redirect window
    /// on an "above" layer, which no window manager stacks) it raises the
    /// window again whenever another top-level window is mapped or restacked.
    pub(crate) fn watch_window(&self, ctl: Window, win: Window, click_through: bool, keep_on_top: bool) {
        let flags = u32::from(click_through) | (u32::from(keep_on_top) << 1);
        let ev = ClientMessageEvent::new(32, ctl, self.atoms._SONOLUX_WATCH_WINDOW, [win, flags, 0, 0, 0]);
        if self.conn.send_event(false, ctl, EventMask::NO_EVENT, ev).is_ok() {
            let _ = self.conn.flush();
        }
    }

    /// Wake the watcher thread blocked on its own connection so it exits.
    pub(crate) fn stop_watcher(&self, ctl: Window) {
        let ev = ClientMessageEvent::new(32, ctl, self.atoms._SONOLUX_WATCHER_STOP, [0; 5]);
        // An empty mask delivers the event to the window's creator (the watcher).
        if self.conn.send_event(false, ctl, EventMask::NO_EVENT, ev).is_ok() {
            let _ = self.conn.flush();
        }
    }
}

/// Whether a layer stacks above normal windows.
pub(crate) fn above(layer: Layer) -> bool {
    matches!(layer, Layer::Top | Layer::Overlay)
}

/// Read the EWMH window manager name (`_NET_SUPPORTING_WM_CHECK` →
/// `_NET_WM_NAME`), verifying the check window points to itself.
pub(crate) fn wm_name(conn: &impl Connection, root: Window, atoms: &Atoms) -> Option<String> {
    let check = get_window_prop(conn, root, atoms._NET_SUPPORTING_WM_CHECK)?;
    if get_window_prop(conn, check, atoms._NET_SUPPORTING_WM_CHECK) != Some(check) {
        return None; // stale property left by a dead WM
    }
    let reply =
        conn.get_property(false, check, atoms._NET_WM_NAME, atoms.UTF8_STRING, 0, 256).ok()?.reply().ok()?;
    let name = String::from_utf8_lossy(&reply.value).trim_end_matches('\0').to_string();
    Some(if name.is_empty() { "unknown".into() } else { name })
}

fn get_window_prop(conn: &impl Connection, win: Window, prop: u32) -> Option<Window> {
    conn.get_property(false, win, prop, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?.value32()?.next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dropped_setups_are_retried() {
        assert!(is_reset(ErrorKind::ConnectionReset));
        assert!(is_reset(ErrorKind::UnexpectedEof));
        assert!(!is_reset(ErrorKind::NotFound), "no server: fail at once");
        assert!(!is_reset(ErrorKind::PermissionDenied));
        let start = Instant::now();
        assert!(connect_display(Some("not a display")).is_err());
        assert!(start.elapsed() < CONNECT_RETRY, "a malformed DISPLAY is not retried");
    }

    #[test]
    fn auto_window_type_per_wm() {
        use X11WindowType::*;
        let r = |n: Option<&str>| resolve_x11_window_type(Auto, n, Layer::Bottom);
        assert_eq!(r(Some("KWin")), NormalBelow);
        assert_eq!(r(Some("GNOME Shell")), Desktop);
        assert_eq!(r(Some("Mutter")), Desktop);
        // Mutter keeps desktop windows at the bottom: on top means a dock.
        for layer in [Layer::Top, Layer::Overlay] {
            assert_eq!(resolve_x11_window_type(Auto, Some("GNOME Shell"), layer), Dock);
        }
        assert_eq!(resolve_x11_window_type(Auto, Some("KWin"), Layer::Top), NormalBelow);
        assert_eq!(resolve_x11_window_type(Auto, Some("i3"), Layer::Top), OverrideRedirect);
        assert_eq!(r(Some("Mutter (Muffin)")), NormalBelow);
        assert_eq!(r(Some("Xfwm4")), NormalBelow);
        assert_eq!(r(Some("Openbox")), NormalBelow);
        assert_eq!(r(Some("i3")), OverrideRedirect);
        assert_eq!(r(Some("bspwm")), OverrideRedirect);
        assert_eq!(r(Some("LG3D")), OverrideRedirect);
        assert_eq!(r(None), OverrideRedirect);
        assert_eq!(r(Some("SomethingNew")), NormalBelow);
        assert_eq!(resolve_x11_window_type(Dock, Some("KWin"), Layer::Bottom), Dock, "explicit choice wins");
    }
}
