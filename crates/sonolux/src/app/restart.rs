//! Restarting the visualizer in place, keeping what it shows.
//!
//! Switching between the GPU and software rendering means loading a
//! different OpenGL driver, and recovering from a GPU reset means starting
//! from a clean driver state. Both are only reliable in a fresh process, so
//! the visualizer replaces itself: it snapshots its instances (preset,
//! palette, parameters, opacity, paused), closes everything, and `exec`s its
//! own binary with the same arguments and the snapshot in [`ENV_VAR`]. The
//! process id stays the same (systemd keeps tracking it), and so does the
//! control socket: its descriptor and lock are inherited ([`IPC_FDS_VAR`]),
//! so a client that connects during the restart waits a moment for its
//! answer instead of finding no daemon.
//!
//! Windows cannot replace a process: there a new one starts and this one
//! ends. The new one has another process id and opens its own socket.

#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use serde::{Deserialize, Serialize};
use sonolux_core::config::GpuMode;
use sonolux_core::graphics;

use super::instance::InstanceSnapshot;
use crate::graphics::GraphicsState;

/// Carries the [`Handoff`] (JSON) into the new process image.
pub const ENV_VAR: &str = "SONOLUX_RESTART";

/// Carries the inherited control socket and lock descriptors (`"LISTEN,LOCK"`).
#[cfg(unix)]
pub const IPC_FDS_VAR: &str = "SONOLUX_IPC_FDS";

/// The running binary, even if its file was replaced or removed by an
/// upgrade meanwhile (the snapshot format is that binary's).
#[cfg(unix)]
pub fn self_exe() -> PathBuf {
    "/proc/self/exe".into()
}

/// The running program (Windows does not let anyone replace it meanwhile).
#[cfg(windows)]
pub fn self_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| "sonolux.exe".into())
}

/// Inherited control socket and lock: (listening socket, lock file).
#[cfg(unix)]
pub type IpcFds = (RawFd, RawFd);
/// Nothing is inherited on Windows, so there is no such value.
#[cfg(windows)]
pub type IpcFds = std::convert::Infallible;

/// The same two, owned, on their way to the next image.
#[cfg(unix)]
pub type IpcHandles = (OwnedFd, OwnedFd);
#[cfg(windows)]
pub type IpcHandles = std::convert::Infallible;

/// What survives a restart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Handoff {
    /// Graphics mode and GPU trouble so far.
    pub graphics: GraphicsState,
    /// Running instances, in start order. `None`: the process had not
    /// started any yet, so the new one starts them as usual.
    pub instances: Option<Vec<InstanceSnapshot>>,
    /// Configured instances the user stopped (they stay stopped).
    pub stopped_by_user: Vec<String>,
}

/// Read and remove the handoff and the inherited control socket from the
/// environment (start-up, before any thread exists). A malformed handoff is
/// ignored (the process starts fresh); descriptors that are not open are too.
pub fn take_from_env() -> (Option<Handoff>, Option<IpcFds>) {
    #[cfg(windows)]
    let fds = None;
    #[cfg(unix)]
    let fds = std::env::var(IPC_FDS_VAR)
        .ok()
        .and_then(|v| parse_fds(&v))
        .filter(|(a, b)| is_open(*a) && is_open(*b));
    #[cfg(unix)]
    std::env::remove_var(IPC_FDS_VAR);
    let Ok(json) = std::env::var(ENV_VAR) else { return (None, fds) };
    std::env::remove_var(ENV_VAR);
    match serde_json::from_str(&json) {
        Ok(handoff) => (Some(handoff), fds),
        Err(e) => {
            tracing::warn!("ignoring an unreadable restart state: {e}");
            (None, fds)
        }
    }
}

#[cfg(unix)]
fn parse_fds(value: &str) -> Option<IpcFds> {
    let (a, b) = value.split_once(',')?;
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (a > 2 && b > 2 && a != b).then_some((a, b))
}

#[cfg(unix)]
fn is_open(fd: RawFd) -> bool {
    // SAFETY: F_GETFD only queries the descriptor's flags.
    unsafe { libc::fcntl(fd, libc::F_GETFD) != -1 }
}

/// Replace this process with a fresh copy of itself carrying `handoff`.
/// Returns only if that failed.
///
/// The new image starts with the OpenGL environment of the mode it will run
/// in (start-up would set it too, but this way nothing in the new process
/// ever sees the old one).
pub fn exec(handoff: &Handoff, ipc: Option<IpcHandles>) -> anyhow::Error {
    let json = match serde_json::to_string(handoff) {
        Ok(json) => json,
        Err(e) => return anyhow::anyhow!("cannot restart Sonolux: {e}"),
    };
    let mut args = std::env::args_os();
    #[cfg_attr(windows, allow(unused_variables))]
    let arg0 = args.next().unwrap_or_else(|| "sonolux".into());
    let mut cmd = Command::new(self_exe());
    #[cfg(unix)]
    cmd.arg0(arg0);
    cmd.args(args).env(ENV_VAR, json);
    let get = |k: &str| std::env::var(k).ok();
    let changes = match handoff.graphics.active {
        GpuMode::Software => graphics::software_env_changes(get, graphics::mesa_egl_vendor_file().as_deref()),
        GpuMode::Auto => graphics::default_env_changes(get),
    };
    for (key, value) in changes {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
    #[cfg(windows)]
    {
        let _: Option<IpcHandles> = ipc;
        match cmd.spawn() {
            Ok(_) => std::process::exit(0),
            Err(e) => anyhow::anyhow!("cannot restart Sonolux: {e}"),
        }
    }
    #[cfg(unix)]
    exec_in_place(cmd, ipc)
}

/// Become `cmd`, which inherits the control socket.
#[cfg(unix)]
fn exec_in_place(mut cmd: Command, ipc: Option<IpcHandles>) -> anyhow::Error {
    cmd.env_remove(IPC_FDS_VAR);
    if let Some((listener, lock)) = &ipc {
        for fd in [listener.as_raw_fd(), lock.as_raw_fd()] {
            // SAFETY: clearing FD_CLOEXEC on descriptors we own, so the next
            // image inherits them.
            unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        }
        cmd.env(IPC_FDS_VAR, format!("{},{}", listener.as_raw_fd(), lock.as_raw_fd()));
    }
    let err = cmd.exec();
    drop(ipc);
    anyhow::anyhow!("cannot restart Sonolux: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonolux_core::config::InstanceConfig;

    #[test]
    fn handoff_round_trips_through_json() {
        let handoff = Handoff {
            graphics: GraphicsState {
                active: GpuMode::Software,
                gpu_problem: Some("no GPU".into()),
                ..GraphicsState::default()
            },
            instances: Some(vec![InstanceSnapshot {
                cfg: InstanceConfig {
                    name: "desktop".into(),
                    preset: Some("bars".into()),
                    ..InstanceConfig::default()
                },
                from_config: true,
                preset: "bars".into(),
                palette: "ocean".into(),
                opacity: 0.5,
                paused: true,
                session_params: Default::default(),
                layer_override: Some(sonolux_core::config::Layer::Bottom),
                config_layer: Some(sonolux_core::config::Layer::Top),
                preset_chosen: true,
                config_preset: None,
                stream_owner: Some(4242),
                stream_expire: Some(120),
            }]),
            stopped_by_user: vec!["window".into()],
        };
        let json = serde_json::to_string(&handoff).unwrap();
        assert_eq!(serde_json::from_str::<Handoff>(&json).unwrap(), handoff);
    }

    #[cfg(unix)]
    #[test]
    fn inherited_descriptors_are_checked() {
        assert_eq!(parse_fds("7,9"), Some((7, 9)));
        for bad in ["", "7", "7,7", "1,9", "x,9", "-3,9"] {
            assert_eq!(parse_fds(bad), None, "{bad}");
        }
        assert!(!is_open(987_654));
    }
}
