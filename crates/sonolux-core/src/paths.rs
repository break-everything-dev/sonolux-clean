//! The folders Sonolux uses: XDG locations on Linux, `%APPDATA%\Sonolux` and
//! `%LOCALAPPDATA%\Sonolux` on Windows.
//!
//! Environment overrides (useful for tests and packaging):
//! `SONOLUX_CONFIG` (config file), `SONOLUX_SOCKET` (IPC socket path).

use std::path::{Path, PathBuf};

#[cfg(unix)]
const APP: &str = "sonolux";
#[cfg(windows)]
const APP: &str = "Sonolux";

#[cfg(unix)]
fn project_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", APP)
}

/// The user's home folder, if known.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    #[cfg(windows)]
    let home = directories::BaseDirs::new().map(|d| d.home_dir().to_owned());
    home
}

/// `path` for people: `~/...` when it is under the home folder.
pub fn tilde(path: &Path) -> String {
    match home_dir().and_then(|h| path.strip_prefix(h).ok().map(Path::to_owned)) {
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

fn home() -> PathBuf {
    home_dir().unwrap_or_else(std::env::temp_dir)
}

/// `%APPDATA%\Sonolux`: what follows the user from computer to computer.
#[cfg(windows)]
fn roaming() -> PathBuf {
    from_env("APPDATA")
        .or_else(|| directories::BaseDirs::new().map(|d| d.config_dir().to_owned()))
        .unwrap_or_else(|| home().join("AppData/Roaming"))
        .join(APP)
}

/// `%LOCALAPPDATA%\Sonolux`: what belongs to this computer.
#[cfg(windows)]
fn local() -> PathBuf {
    from_env("LOCALAPPDATA")
        .or_else(|| directories::BaseDirs::new().map(|d| d.data_local_dir().to_owned()))
        .unwrap_or_else(|| home().join("AppData/Local"))
        .join(APP)
}

/// Windows sets these variables to the user's folders; tests and portable
/// set-ups point them elsewhere.
#[cfg(windows)]
fn from_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// `$XDG_CONFIG_HOME/sonolux`; `%APPDATA%\Sonolux` on Windows.
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    return roaming();
    #[cfg(unix)]
    project_dirs().map_or_else(|| home().join(".config").join(APP), |d| d.config_dir().to_owned())
}

/// The config file (`SONOLUX_CONFIG` or `$XDG_CONFIG_HOME/sonolux/config.toml`).
pub fn config_file() -> PathBuf {
    std::env::var_os("SONOLUX_CONFIG").map_or_else(|| config_dir().join("config.toml"), PathBuf::from)
}

/// `$XDG_DATA_HOME/sonolux`; `%APPDATA%\Sonolux` on Windows.
pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    return roaming();
    #[cfg(unix)]
    project_dirs().map_or_else(|| home().join(".local/share").join(APP), |d| d.data_dir().to_owned())
}

/// Directory for user presets: `$XDG_DATA_HOME/sonolux/presets`.
pub fn user_presets_dir() -> PathBuf {
    data_dir().join("presets")
}

/// `$XDG_CACHE_HOME/sonolux` (thumbnails, compiled-shader cache).
pub fn cache_dir() -> PathBuf {
    #[cfg(windows)]
    return local().join("cache");
    #[cfg(unix)]
    project_dirs().map_or_else(|| home().join(".cache").join(APP), |d| d.cache_dir().to_owned())
}

/// `$XDG_STATE_HOME/sonolux` (usage history).
pub fn state_dir() -> PathBuf {
    #[cfg(windows)]
    return local();
    #[cfg(unix)]
    project_dirs()
        .and_then(|d| d.state_dir().map(ToOwned::to_owned))
        .unwrap_or_else(|| home().join(".local/state").join(APP))
}

/// The usage history: `$XDG_STATE_HOME/sonolux/usage.json`.
pub fn usage_file() -> PathBuf {
    state_dir().join("usage.json")
}

/// The effective user id of this process (0 on Windows, which has none).
#[cfg(windows)]
pub fn current_uid() -> u32 {
    0
}

/// The effective user id of this process.
#[cfg(unix)]
pub fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The folder of the control socket. `%LOCALAPPDATA%` is private to the user.
#[cfg(windows)]
pub fn runtime_dir() -> PathBuf {
    local()
}

/// Per-user runtime directory: `$XDG_RUNTIME_DIR/sonolux`, or
/// `/tmp/sonolux-$UID` when `XDG_RUNTIME_DIR` is unset. The daemon refuses
/// to use the fallback unless it is a directory owned by this user (see
/// `sonolux::app::ipc_server`), so another user cannot squat it.
#[cfg(unix)]
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join(APP),
        _ => PathBuf::from(format!("/tmp/{APP}-{}", current_uid())),
    }
}

/// The daemon's IPC socket (`SONOLUX_SOCKET` or `<runtime_dir>/sonolux.sock`).
pub fn socket_path() -> PathBuf {
    std::env::var_os("SONOLUX_SOCKET").map_or_else(|| runtime_dir().join("sonolux.sock"), PathBuf::from)
}

/// `$XDG_CONFIG_HOME`, ignoring an empty or relative value as the XDG spec
/// requires (`~/.config` then).
#[cfg(unix)]
fn xdg_config_home() -> PathBuf {
    directories::BaseDirs::new().map_or_else(|| home().join(".config"), |d| d.config_dir().to_owned())
}

/// Where the systemd user unit is installed.
#[cfg(unix)]
pub fn systemd_user_unit() -> PathBuf {
    xdg_config_home().join("systemd/user/sonolux.service")
}

/// Where the XDG autostart entry is installed (for sessions without systemd).
#[cfg(unix)]
pub fn autostart_entry() -> PathBuf {
    xdg_config_home().join("autostart/sonolux.desktop")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_under_home_are_shortened() {
        let sep = std::path::MAIN_SEPARATOR;
        let home = home_dir().unwrap();
        assert_eq!(tilde(&home.join("music")), format!("~{sep}music"));
        let elsewhere = home.with_file_name("someone-else").join("x");
        assert_eq!(tilde(&elsewhere), elsewhere.display().to_string());
    }
}
