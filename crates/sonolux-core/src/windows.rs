//! What Sonolux asks Windows for: the user's folders, the time zone, the
//! accent colour, the wallpaper, the theme and starting at sign-in.
//!
//! Everything here is a thin, checked wrapper around one or two system
//! calls. The other systems have their own ways, next to their callers.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, FILETIME, HANDLE, SYSTEMTIME};
use windows_sys::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
};
use windows_sys::Win32::System::IO::CancelIoEx;
use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETDESKWALLPAPER};

use crate::palette::Rgb;

/// Programs that start at sign-in, for this user.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Which of them the user switched off in Settings or the Task Manager.
const APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// Our entry in [`RUN_KEY`].
const RUN_VALUE: &str = "Sonolux";
/// `CREATE_NO_WINDOW`: a console program started with this flag does not
/// flash a console window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `s` as the zero-terminated UTF-16 that system calls take.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// End what other threads are waiting for on `socket`: unlike on Linux,
/// shutting a socket down does not wake them.
pub fn cancel_io(socket: &impl std::os::windows::io::AsRawSocket) {
    // SAFETY: a live socket (borrowed); no request in particular means all.
    unsafe { CancelIoEx(socket.as_raw_socket() as HANDLE, std::ptr::null()) };
}

/// Text up to the first zero.
pub fn from_wide(s: &[u16]) -> OsString {
    OsString::from_wide(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

/// 100 ns steps between 1601 (FILETIME) and 1970 (Unix time).
const EPOCH_DIFFERENCE: i64 = 116_444_736_000_000_000;

fn ticks(t: FILETIME) -> i64 {
    (i64::from(t.dwHighDateTime) << 32) | i64::from(t.dwLowDateTime)
}

/// Offset of the local time zone from UTC at Unix time `unix`, seconds, with
/// the daylight saving rules of that date.
pub fn local_offset(unix: i64) -> Option<i64> {
    let at = unix.checked_mul(10_000_000)?.checked_add(EPOCH_DIFFERENCE).filter(|t| *t >= 0)?;
    let utc = FILETIME { dwLowDateTime: at as u32, dwHighDateTime: (at >> 32) as u32 };
    let zero = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let (mut utc_parts, mut local_parts) = (zero, zero);
    let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: every pointer is to a live local of the type the call expects;
    // a null zone means "the current one".
    let ok = unsafe {
        FileTimeToSystemTime(&utc, &mut utc_parts) != 0
            && SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc_parts, &mut local_parts) != 0
            && SystemTimeToFileTime(&local_parts, &mut local) != 0
    };
    // Milliseconds are lost on the way: round to whole minutes.
    ok.then(|| (ticks(local) - at + 300_000_000).div_euclid(600_000_000) * 60)
}

/// Processor time this process has used, all threads, seconds.
pub fn process_cpu_secs() -> Option<f64> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the pseudo handle is always valid and the pointers are to live locals.
    let ok =
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    (ok != 0).then(|| (ticks(kernel) + ticks(user)) as f64 * 1e-7)
}

/// Read a value of the user's registry into `data`; its length in bytes.
fn registry_get(key: &str, value: &str, types: u32, data: &mut [u8]) -> Option<usize> {
    let mut len = u32::try_from(data.len()).ok()?;
    // SAFETY: the names are zero-terminated and `len` is the size of `data`.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(value).as_ptr(),
            types,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut len,
        )
    };
    (result == ERROR_SUCCESS).then_some(len as usize)
}

fn registry_dword(key: &str, value: &str) -> Option<u32> {
    let mut data = [0u8; 4];
    (registry_get(key, value, RRF_RT_REG_DWORD, &mut data)? == 4).then(|| u32::from_le_bytes(data))
}

/// The accent colour (Settings > Personalisation > Colours).
pub fn accent_color() -> Option<Rgb> {
    let abgr = registry_dword(r"Software\Microsoft\Windows\DWM", "AccentColor")?;
    let channel = |shift: u32| ((abgr >> shift) & 0xff) as f32 / 255.0;
    Some(Rgb([channel(0), channel(8), channel(16)]))
}

/// Whether programs should be light (Settings > Personalisation > Colours).
pub fn apps_use_light_theme() -> Option<bool> {
    let key = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    registry_dword(key, "AppsUseLightTheme").map(|v| v != 0)
}

/// The desktop's wallpaper; `None` for a plain colour.
pub fn wallpaper() -> Option<PathBuf> {
    let mut path = [0u16; 1024];
    // SAFETY: the buffer has the length given, in characters.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETDESKWALLPAPER, path.len() as u32, path.as_mut_ptr().cast(), 0)
    };
    let path = PathBuf::from(from_wide(&path));
    (ok != 0 && !path.as_os_str().is_empty()).then_some(path)
}

/// The command that starts Sonolux at sign-in, if there is one and the user
/// has not switched it off in Settings or the Task Manager.
pub fn autostart() -> Option<OsString> {
    let mut approved = [0u8; 12];
    // An odd first byte means switched off.
    let off = registry_get(APPROVED_KEY, RUN_VALUE, RRF_RT_REG_BINARY, &mut approved).is_some_and(|n| n > 0)
        && approved[0] & 1 != 0;
    if off {
        return None;
    }
    let mut data = vec![0u8; 4096];
    let len = registry_get(RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, &mut data)?;
    let text: Vec<u16> =
        data[..len].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    Some(from_wide(&text)).filter(|t| !t.is_empty())
}

/// Start `command` at every sign-in (`None`: stop doing so).
pub fn set_autostart(command: Option<&OsStr>) -> std::io::Result<()> {
    let remove = |key: &str| {
        // SAFETY: the names are zero-terminated.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(RUN_VALUE).as_ptr()) }
    };
    // An earlier "switched off" would win over the new entry.
    remove(APPROVED_KEY);
    let result = match command {
        Some(command) => {
            let text = wide(command);
            let bytes = u32::try_from(text.len() * 2).map_err(std::io::Error::other)?;
            // SAFETY: the names and the text are zero-terminated; `bytes` is
            // the text's size with its zero.
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    wide(RUN_KEY).as_ptr(),
                    wide(RUN_VALUE).as_ptr(),
                    REG_SZ,
                    text.as_ptr().cast(),
                    bytes,
                )
            }
        }
        None => match remove(RUN_KEY) {
            ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
            other => other,
        },
    };
    match result {
        ERROR_SUCCESS => Ok(()),
        code => Err(std::io::Error::from_raw_os_error(code as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_survives_the_round_trip() {
        assert_eq!(from_wide(&wide("Ünïcödé \u{1f3b5}")), OsString::from("Ünïcödé \u{1f3b5}"));
        assert_eq!(from_wide(&[]), OsString::new());
    }

    #[test]
    fn the_zone_offset_is_whole_minutes_within_a_day() {
        for unix in [0, 1_700_000_000, 1_720_000_000, 4_000_000_000] {
            let offset = local_offset(unix).unwrap();
            assert!(offset % 60 == 0 && offset.abs() <= 14 * 3600, "{offset}");
        }
        for hostile in [i64::MIN, i64::MAX, -20_000_000_000] {
            assert_eq!(local_offset(hostile), None);
        }
    }

    #[test]
    fn processor_time_moves_forward() {
        let before = process_cpu_secs().unwrap();
        let mut x = 0u64;
        for i in 0..20_000_000u64 {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(i));
        }
        assert!(process_cpu_secs().unwrap() >= before && x != 1);
    }
}
