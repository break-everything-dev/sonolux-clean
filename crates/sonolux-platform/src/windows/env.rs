//! What there is to know about a Windows session ([`detect_environment`]),
//! and its monitors.

use sonolux_core::config::X11WindowType;
use sonolux_core::output::OutputInfo;

use super::outputs::query_monitors;
use super::Helper;
use crate::error::PlatformError;
use crate::options::BackendChoice;
use crate::session::{EnvironmentInfo, SessionType};

/// Inspect the session. There is one way to show windows, so this mostly
/// says whether there is a screen at all.
pub fn detect_environment() -> EnvironmentInfo {
    let screen = !query_monitors().is_empty();
    let compositing = Helper::default().compositing();
    let backend = screen.then_some(BackendChoice::Windows);
    let mut notes = Vec::new();
    if screen && !compositing {
        notes.push("the desktop is not composited: desktop surfaces cannot be transparent".into());
    }
    EnvironmentInfo {
        session: if screen { SessionType::Windows } else { SessionType::Unknown },
        desktop: Some("Windows".into()),
        wayland_display: None,
        x11_display: None,
        compositor: None,
        layer_shell: false,
        xdg_decoration: false,
        xwayland: false,
        x11_wm: None,
        x11_compositing: false,
        x11_input_shape: false,
        x11_window_type: X11WindowType::Auto,
        recommended: backend,
        recommended_window: backend,
        notes,
    }
}

/// List the monitors.
pub fn list_outputs() -> Result<Vec<OutputInfo>, PlatformError> {
    let monitors = query_monitors();
    if monitors.is_empty() {
        return Err(PlatformError::NoDisplay);
    }
    Ok(monitors.into_iter().map(|m| m.info).collect())
}
