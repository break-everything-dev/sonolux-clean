//! Monitors, from Windows itself (the command line lists them without an
//! event loop).

use sonolux_core::output::OutputInfo;
use sonolux_core::windows::{from_wide, wide};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW,
    DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::spec::Rect;

/// A monitor: what users see of it, and its place in physical pixels.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Monitor {
    pub(crate) info: OutputInfo,
    /// The whole monitor.
    pub(crate) px: Rect,
    /// Without the taskbar.
    pub(crate) work: Rect,
}

/// The name without the `\\.\` that Windows (and winit) put in front.
pub(crate) fn short_name(device: &str) -> &str {
    device.trim_start_matches(r"\\.\")
}

pub(super) fn rect(r: RECT) -> Rect {
    Rect::new(r.left, r.top, (r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
}

/// Every monitor in use, the main one first.
pub(crate) fn query_monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector passed below, which outlives the
        // enumeration; Windows calls this on the same thread.
        unsafe { &mut *(list as *mut Vec<HMONITOR>) }.push(monitor);
        1
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: no clipping, and `collect` gets the pointer it expects.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            (&raw mut handles) as LPARAM,
        );
    }
    let mut out: Vec<Monitor> = handles.into_iter().filter_map(describe).collect();
    out.sort_by_key(|m| (!m.info.primary, m.px.x, m.px.y));
    out
}

fn describe(monitor: HMONITOR) -> Option<Monitor> {
    // SAFETY: plain data that may be all zeros.
    let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let base: *mut MONITORINFO = (&raw mut info).cast();
    // SAFETY: `cbSize` says which of the two structures this is.
    if unsafe { GetMonitorInfoW(monitor, base) } == 0 {
        return None;
    }
    let device = from_wide(&info.szDevice).to_string_lossy().into_owned();
    let (mut dpi, mut dpi_y) = (96, 96);
    // SAFETY: writes two numbers into live locals.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) };
    let scale = (f64::from(dpi) / 96.0).clamp(0.5, 8.0);
    let (px, work) = (rect(info.monitorInfo.rcMonitor), rect(info.monitorInfo.rcWork));
    let logical = |v: i32| (f64::from(v) / scale).round() as i32;
    Some(Monitor {
        info: OutputInfo {
            name: short_name(&device).to_owned(),
            description: model(&device),
            x: logical(px.x),
            y: logical(px.y),
            width: px.width,
            height: px.height,
            scale,
            refresh_mhz: refresh_hz(&device).saturating_mul(1000),
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        },
        px,
        work,
    })
}

/// What is plugged in ("DELL U2720Q", often just "Generic PnP Monitor").
fn model(device: &str) -> String {
    // SAFETY: plain data that may be all zeros.
    let mut d: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
    d.cb = size_of::<DISPLAY_DEVICEW>() as u32;
    // SAFETY: the name is zero-terminated and `cb` is the structure's size.
    let ok = unsafe { EnumDisplayDevicesW(wide(device).as_ptr(), 0, &mut d, 0) };
    if ok == 0 {
        return String::new();
    }
    from_wide(&d.DeviceString).to_string_lossy().into_owned()
}

fn refresh_hz(device: &str) -> u32 {
    // SAFETY: plain data that may be all zeros.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = size_of::<DEVMODEW>() as u16;
    // SAFETY: the name is zero-terminated and `dmSize` is the structure's size.
    let ok = unsafe { EnumDisplaySettingsW(wide(device).as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) };
    // 0 and 1 mean "the default", whatever that is.
    if ok != 0 && mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_short() {
        assert_eq!(short_name(r"\\.\DISPLAY1"), "DISPLAY1");
        assert_eq!(short_name("DISPLAY1"), "DISPLAY1");
    }

    #[test]
    fn monitors_make_sense() {
        // (A session without a desktop has none.)
        for m in query_monitors() {
            assert!(m.px.width > 0 && m.px.height > 0 && !m.info.name.is_empty(), "{m:?}");
            assert!(m.work.width <= m.px.width && m.work.height <= m.px.height, "{m:?}");
        }
    }
}
