//! Implementations of the CLI commands that are not the visualizer itself.

pub mod config_cmd;
pub mod control;
pub mod doctor;
pub mod instance;
#[cfg(unix)]
pub mod login;
pub mod misc;
pub mod render;
pub mod run;
#[cfg_attr(windows, path = "../windows/service.rs")]
pub mod service;
pub mod settings;
pub mod usage;
#[cfg(unix)]
pub mod wallpaper;

use std::path::PathBuf;

use crate::cli::GlobalArgs;

/// Exit status for "the daemon is not running".
pub const EXIT_NOT_RUNNING: u8 = 3;
/// Exit status for "another daemon is already running".
pub const EXIT_ALREADY_RUNNING: u8 = 4;
/// Exit status for "the config file is invalid" (`run`, `daemon`).
pub const EXIT_BAD_CONFIG: u8 = 5;
/// Exit status for "the display server went away" (`run`, `daemon`).
pub const EXIT_DISPLAY_GONE: u8 = 6;
/// Exit status for "nothing can be drawn, not even in software mode"
/// (`run`, `daemon`, `render`).
pub const EXIT_NO_GRAPHICS: u8 = 7;

/// An error that maps to a specific exit status and a friendly message.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ExitError {
    /// Process exit status.
    pub code: u8,
    /// What to tell the user.
    pub message: String,
}

impl ExitError {
    /// Build one.
    pub fn new(code: u8, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// Socket path from `--socket` / `SONOLUX_SOCKET` / the XDG default.
pub fn socket_path(global: &GlobalArgs) -> PathBuf {
    global.socket.clone().unwrap_or_else(sonolux_core::paths::socket_path)
}

/// Config path from `--config` / `SONOLUX_CONFIG` / the XDG default.
pub fn config_path(global: &GlobalArgs) -> PathBuf {
    global.config.clone().unwrap_or_else(sonolux_core::paths::config_file)
}

/// Make a path relative to `$HOME` look like `~/...` for messages.
pub fn pretty_path(path: &std::path::Path) -> String {
    sonolux_core::paths::tilde(path)
}

/// Look for an executable in `$PATH`.
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    #[cfg(windows)]
    return std::env::split_paths(&path).map(|dir| dir.join(format!("{name}.exe"))).find(|f| f.is_file());
    #[cfg(unix)]
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(candidate).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}
