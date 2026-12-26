//! Monitor enumeration through RandR (1.5 monitors, falling back to the
//! whole screen).

use sonolux_core::output::OutputInfo;
use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window};

use crate::error::PlatformError;
use crate::spec::Rect;

/// The name the winit backend uses on every system (see `crate::native`).
pub(crate) use X11Monitor as Monitor;

/// A monitor's name for people: here, the one the X server gives.
pub(crate) fn short_name(name: &str) -> &str {
    name
}

/// A monitor with its exact pixel rectangle on the X screen (X11 has no
/// logical coordinates; `info.x/y` are pixels divided by the scale).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct X11Monitor {
    pub(crate) info: OutputInfo,
    pub(crate) px: Rect,
}

/// Enumerate monitors on the screen whose root is `root`.
pub(crate) fn query_monitors(conn: &impl Connection, root: Window) -> Result<Vec<X11Monitor>, PlatformError> {
    let scale = xft_scale(conn, root);
    let has_randr = conn.extension_information(randr::X11_EXTENSION_NAME).ok().flatten().is_some();
    let version = if has_randr {
        conn.randr_query_version(1, 5)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|v| (v.major_version, v.minor_version))
    } else {
        None
    };
    if version.is_some_and(|v| v >= (1, 5)) {
        match randr_monitors(conn, root, scale) {
            Ok(m) if !m.is_empty() => return Ok(m),
            Ok(_) => {}
            Err(e) => tracing::debug!("RandR monitors unavailable: {e}"),
        }
    }
    // No RandR 1.5: the whole screen is one monitor.
    let geo = conn.get_geometry(root).map_err(PlatformError::x11)?.reply().map_err(PlatformError::x11)?;
    let px = Rect::new(0, 0, u32::from(geo.width), u32::from(geo.height));
    Ok(vec![X11Monitor { info: info_from_px("screen", px, scale, 0, true), px }])
}

fn randr_monitors(
    conn: &impl Connection,
    root: Window,
    scale: f64,
) -> Result<Vec<X11Monitor>, PlatformError> {
    let monitors = conn
        .randr_get_monitors(root, true)
        .map_err(PlatformError::x11)?
        .reply()
        .map_err(PlatformError::x11)?;
    let resources = conn.randr_get_screen_resources_current(root).ok().and_then(|c| c.reply().ok());
    let mut out = Vec::with_capacity(monitors.monitors.len());
    for m in &monitors.monitors {
        let name = conn
            .get_atom_name(m.name)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| String::from_utf8_lossy(&r.name).into_owned())
            .unwrap_or_else(|| format!("monitor-{}", out.len()));
        let refresh = m.outputs.first().and_then(|&o| refresh_mhz(conn, o, resources.as_ref())).unwrap_or(0);
        let px = Rect::new(i32::from(m.x), i32::from(m.y), u32::from(m.width), u32::from(m.height));
        out.push(X11Monitor { info: info_from_px(&name, px, scale, refresh, m.primary), px });
    }
    // RandR may report no primary; the contract says one output is primary.
    if !out.iter().any(|m| m.info.primary) {
        if let Some(first) = out.first_mut() {
            first.info.primary = true;
        }
    }
    Ok(out)
}

fn refresh_mhz(
    conn: &impl Connection,
    output: randr::Output,
    resources: Option<&randr::GetScreenResourcesCurrentReply>,
) -> Option<u32> {
    let resources = resources?;
    let info = conn.randr_get_output_info(output, resources.config_timestamp).ok()?.reply().ok()?;
    if info.crtc == x11rb::NONE {
        return None;
    }
    let crtc = conn.randr_get_crtc_info(info.crtc, resources.config_timestamp).ok()?.reply().ok()?;
    let mode = resources.modes.iter().find(|m| m.id == crtc.mode)?;
    let total = u64::from(mode.htotal) * u64::from(mode.vtotal);
    if total == 0 {
        return None;
    }
    u32::try_from(u64::from(mode.dot_clock) * 1000 / total).ok()
}

fn info_from_px(name: &str, px: Rect, scale: f64, refresh_mhz: u32, primary: bool) -> OutputInfo {
    OutputInfo {
        name: name.to_string(),
        description: String::new(),
        x: (f64::from(px.x) / scale).round() as i32,
        y: (f64::from(px.y) / scale).round() as i32,
        width: px.width,
        height: px.height,
        scale,
        refresh_mhz,
        primary,
    }
}

/// The desktop's scale from `Xft.dpi` (96 dpi = 1.0), the setting GNOME, KDE
/// and Xfce write for HiDPI on X11. 1.0 when unset.
pub(crate) fn xft_scale(conn: &impl Connection, root: Window) -> f64 {
    let Some(atom) = conn
        .intern_atom(true, b"RESOURCE_MANAGER")
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.atom)
        .filter(|&a| a != x11rb::NONE)
    else {
        return 1.0;
    };
    let Some(reply) =
        conn.get_property(false, root, atom, AtomEnum::STRING, 0, 1 << 16).ok().and_then(|c| c.reply().ok())
    else {
        return 1.0;
    };
    parse_xft_dpi(&String::from_utf8_lossy(&reply.value)).map_or(1.0, |dpi| (dpi / 96.0).clamp(0.5, 4.0))
}

fn parse_xft_dpi(resources: &str) -> Option<f64> {
    resources.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "Xft.dpi").then(|| value.trim().parse::<f64>().ok()).flatten().filter(|d| *d > 0.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xft_dpi_parsing() {
        assert_eq!(parse_xft_dpi("Xft.antialias:\t1\nXft.dpi:\t192\n"), Some(192.0));
        assert_eq!(parse_xft_dpi("Xft.dpi: 120.5"), Some(120.5));
        assert_eq!(parse_xft_dpi("Xcursor.size: 24"), None);
        assert_eq!(parse_xft_dpi("Xft.dpi: bogus"), None);
    }

    #[test]
    fn logical_position_from_pixels() {
        let i = info_from_px("DP-1", Rect::new(3840, 0, 3840, 2160), 2.0, 60_000, false);
        assert_eq!((i.x, i.y, i.width, i.height), (1920, 0, 3840, 2160));
    }
}
