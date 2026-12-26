//! What is known about the running session, on every system.

use std::fmt;

use sonolux_core::config::X11WindowType;

use crate::options::BackendChoice;

/// Kind of graphical session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionType {
    /// A Wayland compositor is reachable.
    Wayland,
    /// Only an X11 server is reachable.
    X11,
    /// The Windows desktop.
    Windows,
    /// Nothing graphical is reachable.
    Unknown,
}

/// What the platform found about the running session (for `sonolux doctor`
/// and backend selection).
#[derive(Debug, Clone, PartialEq)]
pub struct EnvironmentInfo {
    /// Session type, from the reachable display servers (and `XDG_SESSION_TYPE`).
    pub session: SessionType,
    /// `XDG_CURRENT_DESKTOP` (e.g. `KDE`, `GNOME`, `sway`).
    pub desktop: Option<String>,
    /// `WAYLAND_DISPLAY`, if set.
    pub wayland_display: Option<String>,
    /// `DISPLAY`, if set.
    pub x11_display: Option<String>,
    /// Wayland compositor process name (via the socket's peer credentials),
    /// e.g. `kwin_wayland`, `sway`, `gnome-shell`.
    pub compositor: Option<String>,
    /// The compositor offers `zwlr_layer_shell_v1`.
    pub layer_shell: bool,
    /// The compositor offers server-side decorations (`zxdg_decoration_manager_v1`).
    pub xdg_decoration: bool,
    /// An X server is reachable inside a Wayland session (XWayland).
    pub xwayland: bool,
    /// Name of the X11 window manager (`_NET_SUPPORTING_WM_CHECK`), on X11 or XWayland.
    pub x11_wm: Option<String>,
    /// An X11 compositing manager runs (required for transparency on X11).
    pub x11_compositing: bool,
    /// The X server supports input shapes (required for click-through on X11).
    pub x11_input_shape: bool,
    /// What `x11_window_type = "auto"` resolves to with this window manager
    /// for the default layer ("on top").
    pub x11_window_type: X11WindowType,
    /// Backend `auto` picks when desktop surfaces are needed (`None`: desktop
    /// mode is impossible here).
    pub recommended: Option<BackendChoice>,
    /// Backend `auto` picks for window/full-screen only.
    pub recommended_window: Option<BackendChoice>,
    /// Human-readable remarks (missing compositor, etc.).
    pub notes: Vec<String>,
}

impl fmt::Display for EnvironmentInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.session == SessionType::Windows {
            // The rest is about Linux display servers.
            write!(f, "session:            Windows")?;
            for n in &self.notes {
                write!(f, "\nnote: {n}")?;
            }
            return Ok(());
        }
        let opt = |o: &Option<String>| o.clone().unwrap_or_else(|| "-".into());
        let yn = |b: bool| if b { "yes" } else { "no" };
        let be = |b: Option<BackendChoice>| b.map_or_else(|| "unavailable".to_string(), |b| b.to_string());
        writeln!(f, "session:            {:?}", self.session)?;
        writeln!(f, "desktop:            {}", opt(&self.desktop))?;
        writeln!(f, "WAYLAND_DISPLAY:    {}", opt(&self.wayland_display))?;
        writeln!(f, "DISPLAY:            {}", opt(&self.x11_display))?;
        writeln!(f, "compositor:         {}", opt(&self.compositor))?;
        writeln!(f, "layer-shell:        {}", yn(self.layer_shell))?;
        writeln!(f, "xdg-decoration:     {}", yn(self.xdg_decoration))?;
        writeln!(f, "xwayland:           {}", yn(self.xwayland))?;
        writeln!(f, "X11 WM:             {}", opt(&self.x11_wm))?;
        writeln!(f, "X11 compositing:    {}", yn(self.x11_compositing))?;
        writeln!(f, "X11 input shape:    {}", yn(self.x11_input_shape))?;
        writeln!(f, "X11 window type:    {:?}", self.x11_window_type)?;
        writeln!(f, "backend (desktop):  {}", be(self.recommended))?;
        write!(f, "backend (window):   {}", be(self.recommended_window))?;
        for n in &self.notes {
            write!(f, "\nnote: {n}")?;
        }
        Ok(())
    }
}
