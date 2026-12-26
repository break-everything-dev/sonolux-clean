//! Session detection ([`detect_environment`]), backend resolution and
//! [`list_outputs`].

use std::os::fd::AsRawFd;

use smithay_client_toolkit::reexports::client::globals::{registry_queue_init, GlobalListContents};
use smithay_client_toolkit::reexports::client::protocol::wl_registry;
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, QueueHandle};
use sonolux_core::config::{Layer, X11WindowType};
use sonolux_core::output::OutputInfo;

use crate::error::PlatformError;
use crate::options::BackendChoice;
use crate::session::{EnvironmentInfo, SessionType};
use crate::x11::{resolve_x11_window_type, X11Helper};

/// Result of talking to the Wayland compositor.
#[derive(Debug, Clone, Default)]
pub(crate) struct WaylandProbe {
    pub(crate) layer_shell: bool,
    pub(crate) xdg_decoration: bool,
    pub(crate) compositor: Option<String>,
    /// KWin 5 with layer-shell (see `wayland::namespace`).
    pub(crate) kwin_5: bool,
}

struct ProbeState;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ProbeState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Connect to `$WAYLAND_DISPLAY` and list the interesting globals.
pub(crate) fn probe_wayland() -> Option<WaylandProbe> {
    std::env::var_os("WAYLAND_DISPLAY")?;
    let conn = Connection::connect_to_env().ok()?;
    let (globals, _queue) = registry_queue_init::<ProbeState>(&conn).ok()?;
    let has = |iface: &str| globals.contents().with_list(|l| l.iter().any(|g| g.interface == iface));
    let compositor = peer_process_name(&conn);
    let list: Vec<(String, u32)> =
        globals.contents().with_list(|l| l.iter().map(|g| (g.interface.clone(), g.version)).collect());
    let kind = crate::wayland::namespace::Compositor::detect(
        compositor.as_deref(),
        list.iter().map(|(i, v)| (i.as_str(), *v)),
    );
    Some(WaylandProbe {
        layer_shell: has("zwlr_layer_shell_v1"),
        xdg_decoration: has("zxdg_decoration_manager_v1"),
        compositor,
        kwin_5: kind.is_kwin_5(),
    })
}

/// Name of the process at the other end of the Wayland socket.
pub(crate) fn peer_process_name(conn: &Connection) -> Option<String> {
    let fd = conn.backend().poll_fd().as_raw_fd();
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `fd` is the connection's live socket; `cred`/`len` are valid
    // out-parameters of the size passed.
    let rc = unsafe {
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &raw mut len)
    };
    if rc != 0 || cred.pid <= 0 {
        return None;
    }
    let comm = std::fs::read_to_string(format!("/proc/{}/comm", cred.pid)).ok()?;
    Some(comm.trim().to_string()).filter(|s| !s.is_empty())
}

/// Result of talking to the X server.
#[derive(Debug, Clone, Default)]
pub(crate) struct X11Probe {
    pub(crate) wm: Option<String>,
    pub(crate) compositing: bool,
    pub(crate) input_shape: bool,
}

/// Connect to `$DISPLAY`. Note: on GNOME this may start XWayland on demand.
pub(crate) fn probe_x11() -> Option<X11Probe> {
    std::env::var_os("DISPLAY")?;
    let x = X11Helper::connect(None).ok()?;
    Some(X11Probe { wm: x.wm_name(), compositing: x.compositing(), input_shape: x.has_input_shape() })
}

/// What `auto` (or an explicit choice) resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resolved {
    LayerShell,
    WinitX11,
    WinitWayland,
}

impl Resolved {
    pub(crate) fn as_choice(self) -> BackendChoice {
        match self {
            Self::LayerShell => BackendChoice::LayerShell,
            Self::WinitX11 => BackendChoice::X11,
            Self::WinitWayland => BackendChoice::Wayland,
        }
    }
}

/// Pure backend-selection rule (see the table in `docs/dev/platform.md`).
/// `x11` is called lazily: probing X11 can start XWayland on GNOME.
pub(crate) fn resolve(
    choice: BackendChoice,
    needs_desktop: bool,
    wayland: Option<&WaylandProbe>,
    x11: impl FnOnce() -> bool,
) -> Result<Resolved, PlatformError> {
    match choice {
        BackendChoice::LayerShell => match wayland {
            Some(_) => Ok(Resolved::LayerShell),
            None => Err(PlatformError::Unsupported("layer-shell backend needs a Wayland session".into())),
        },
        BackendChoice::Wayland => match wayland {
            Some(_) => Ok(Resolved::WinitWayland),
            None => Err(PlatformError::Unsupported("wayland backend needs a Wayland session".into())),
        },
        BackendChoice::X11 => {
            if x11() {
                Ok(Resolved::WinitX11)
            } else {
                Err(PlatformError::NoDisplay)
            }
        }
        BackendChoice::Windows => Err(PlatformError::Unsupported("the windows backend needs Windows".into())),
        BackendChoice::Auto => match wayland {
            Some(w) if w.layer_shell => Ok(Resolved::LayerShell),
            Some(_) if needs_desktop => {
                if x11() {
                    Ok(Resolved::WinitX11)
                } else {
                    Err(PlatformError::Unsupported(
                        "desktop mode on a Wayland compositor without layer-shell needs XWayland \
                         (DISPLAY), which is not available"
                            .into(),
                    ))
                }
            }
            Some(_) => Ok(Resolved::WinitWayland),
            None if x11() => Ok(Resolved::WinitX11),
            None => Err(PlatformError::NoDisplay),
        },
    }
}

/// Inspect the session: display servers, compositor, protocols, window
/// manager, and which backend `auto` would use. Never fails; unreachable
/// servers simply show up as absent.
pub fn detect_environment() -> EnvironmentInfo {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let wayland = probe_wayland();
    let x11 = probe_x11();
    let session = match (&wayland, &x11) {
        (Some(_), _) => SessionType::Wayland,
        (None, Some(_)) => SessionType::X11,
        (None, None) => SessionType::Unknown,
    };
    let mut notes = Vec::new();
    let x11_ok = x11.is_some();
    let recommended =
        resolve(BackendChoice::Auto, true, wayland.as_ref(), || x11_ok).ok().map(Resolved::as_choice);
    let recommended_window =
        resolve(BackendChoice::Auto, false, wayland.as_ref(), || x11_ok).ok().map(Resolved::as_choice);
    let x = x11.clone().unwrap_or_default();
    let x11_window_type = resolve_x11_window_type(X11WindowType::Auto, x.wm.as_deref(), Layer::default());
    if recommended == Some(BackendChoice::X11) {
        if !x.compositing {
            notes.push(
                "no X11 compositing manager is running: desktop mode cannot be transparent \
                 (start picom, or enable compositing in your window manager)"
                    .into(),
            );
        }
        if !x.input_shape {
            notes.push("the X server lacks input shapes: click-through will not work".into());
        }
        if session == SessionType::Wayland {
            notes.push("no layer-shell on this compositor: desktop mode uses an XWayland window".into());
        }
    }
    if recommended == Some(BackendChoice::LayerShell) && wayland.as_ref().is_some_and(|w| w.kwin_5) {
        // Seen on KWin 5.27; KWin 6 hides windows instead and leaves Sonolux
        // alone (see wayland::namespace).
        notes.push(
            "KWin 5: \"Show Desktop\" raises Plasma's desktop over visualizers on the desktop \
             (layer = \"desktop\") until it ends"
                .into(),
        );
    }
    if recommended.is_none() && session != SessionType::Unknown {
        notes.push("desktop mode is not possible in this session".into());
    }
    EnvironmentInfo {
        session,
        desktop: env("XDG_CURRENT_DESKTOP"),
        wayland_display: env("WAYLAND_DISPLAY"),
        x11_display: env("DISPLAY"),
        compositor: wayland.as_ref().and_then(|w| w.compositor.clone()),
        layer_shell: wayland.as_ref().is_some_and(|w| w.layer_shell),
        xdg_decoration: wayland.as_ref().is_some_and(|w| w.xdg_decoration),
        xwayland: wayland.is_some() && x11_ok,
        x11_wm: x.wm,
        x11_compositing: x.compositing,
        x11_input_shape: x.input_shape,
        x11_window_type,
        recommended,
        recommended_window,
        notes,
    }
}

/// List the outputs (monitors) of the session: Wayland outputs in a Wayland
/// session, RandR monitors on X11.
pub fn list_outputs() -> Result<Vec<OutputInfo>, PlatformError> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match crate::wayland::outputs::list() {
            Ok(list) => return Ok(list),
            Err(e) if std::env::var_os("DISPLAY").is_some() => {
                tracing::debug!("Wayland output listing failed ({e}); trying X11");
            }
            Err(e) => return Err(e),
        }
    }
    if std::env::var_os("DISPLAY").is_some() {
        let x = X11Helper::connect(None)?;
        return Ok(crate::x11::outputs::query_monitors(&x.conn, x.root)?
            .into_iter()
            .map(|m| m.info)
            .collect());
    }
    Err(PlatformError::NoDisplay)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wl(layer_shell: bool) -> WaylandProbe {
        WaylandProbe { layer_shell, ..WaylandProbe::default() }
    }

    #[test]
    fn auto_selection_table() {
        use Resolved::*;
        let auto = BackendChoice::Auto;
        // KDE / sway / Hyprland: layer-shell for everything.
        assert_eq!(resolve(auto, true, Some(&wl(true)), || true).unwrap(), LayerShell);
        assert_eq!(resolve(auto, false, Some(&wl(true)), || true).unwrap(), LayerShell);
        // GNOME: XWayland for desktop, native Wayland otherwise.
        assert_eq!(resolve(auto, true, Some(&wl(false)), || true).unwrap(), WinitX11);
        assert_eq!(
            resolve(auto, false, Some(&wl(false)), || panic!("must not probe X11")).unwrap(),
            WinitWayland
        );
        assert!(resolve(auto, true, Some(&wl(false)), || false).is_err());
        // X11 session.
        assert_eq!(resolve(auto, true, None, || true).unwrap(), WinitX11);
        assert!(matches!(resolve(auto, true, None, || false), Err(PlatformError::NoDisplay)));
    }

    #[test]
    fn explicit_choices() {
        assert_eq!(resolve(BackendChoice::X11, false, Some(&wl(true)), || true).unwrap(), Resolved::WinitX11);
        assert!(resolve(BackendChoice::LayerShell, true, None, || true).is_err());
        assert_eq!(
            resolve(BackendChoice::Wayland, true, Some(&wl(true)), || true).unwrap(),
            Resolved::WinitWayland
        );
    }
}
