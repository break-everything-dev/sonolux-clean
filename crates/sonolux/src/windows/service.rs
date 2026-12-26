//! `sonolux service` on Windows: start Sonolux when the user signs in, with
//! an entry in the user's own list of start-up programs (the one that
//! Settings and the Task Manager show).

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use sonolux_core::ipc::{Client, Request, Response};
use sonolux_core::windows::{autostart, set_autostart};

use super::{pretty_path, socket_path};
use crate::cli::{GlobalArgs, ServiceAction};

/// What Windows runs at sign-in. The control panel starts the visualizer
/// without a console window flashing up; without it, `sonolux` does.
fn start_command() -> Result<OsString> {
    let exe = std::env::current_exe().context("cannot find the sonolux program")?;
    let panel = exe.with_file_name("sonolux-gui.exe");
    let (program, args) =
        if panel.is_file() { (panel, "--start-visualizer") } else { (exe, "daemon --detach") };
    let mut command = OsString::from("\"");
    command.push(program);
    command.push("\" ");
    command.push(args);
    Ok(command)
}

fn daemon_pid(global: &GlobalArgs) -> Option<u32> {
    match Client::connect(&socket_path(global)).ok()?.request(Request::Status).ok()? {
        Response::Status(st) => Some(st.pid),
        _ => None,
    }
}

/// Service state for `sonolux service status --json`.
#[derive(Debug, Serialize)]
pub struct ServiceStatus {
    /// Starts at sign-in.
    pub autostart_enabled: bool,
    /// What Windows runs then.
    pub command: Option<String>,
    /// Pid of the daemon answering on the socket.
    pub daemon_pid: Option<u32>,
    /// Socket path.
    pub socket: PathBuf,
}

/// Collect the state.
pub fn collect_status(global: &GlobalArgs) -> ServiceStatus {
    let command = autostart().map(|c| c.to_string_lossy().into_owned());
    ServiceStatus {
        autostart_enabled: command.is_some(),
        command,
        daemon_pid: daemon_pid(global),
        socket: socket_path(global),
    }
}

/// There is no service manager to restart it.
pub fn runs_under_systemd() -> bool {
    false
}

/// The commands that restart the visualizer.
pub fn restart_command(_under_systemd: bool) -> &'static str {
    "sonolux quit\n  sonolux daemon --detach"
}

/// Run a `service` action.
pub fn run(global: &GlobalArgs, action: &ServiceAction) -> Result<()> {
    let say = |text: &str| {
        if !global.quiet {
            println!("{text}");
        }
    };
    match action {
        ServiceAction::Install(_) => {
            set_autostart(Some(&start_command()?)).context("cannot change the start-up programs")?;
            say("Sonolux will start when you sign in.");
        }
        ServiceAction::Enable { no_start, .. } => {
            set_autostart(Some(&start_command()?)).context("cannot change the start-up programs")?;
            if *no_start {
                say("Sonolux will start when you sign in.");
                return Ok(());
            }
            if daemon_pid(global).is_none() {
                let status = Command::new(std::env::current_exe()?)
                    .args(["--quiet", "daemon", "--detach"])
                    .stdin(Stdio::null())
                    .status()
                    .context("cannot start the daemon")?;
                if !status.success() {
                    bail!(
                        "Sonolux will start when you sign in, but it did not start now; see `sonolux doctor`"
                    );
                }
            }
            say("Sonolux is running and will start whenever you sign in.");
        }
        ServiceAction::Disable(_) | ServiceAction::Uninstall(_) => {
            set_autostart(None).context("cannot change the start-up programs")?;
            if let Ok(mut client) = Client::connect(&socket_path(global)) {
                let _ = client.request(Request::Quit);
            }
            say("Sonolux will no longer start when you sign in.");
        }
        ServiceAction::Status(_) => status(global)?,
    }
    Ok(())
}

fn status(global: &GlobalArgs) -> Result<()> {
    let st = collect_status(global);
    if global.json {
        println!("{}", serde_json::to_string_pretty(&st)?);
        return Ok(());
    }
    match &st.command {
        Some(command) => println!("\u{2713} starts when you sign in: {command}"),
        None => println!("\u{b7} does not start when you sign in (`sonolux service enable`)"),
    }
    match st.daemon_pid {
        Some(pid) => println!("\u{2713} running, pid {pid}"),
        None => println!("\u{b7} not running (socket {})", pretty_path(&st.socket)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_is_quoted() {
        let command = start_command().unwrap().into_string().unwrap();
        assert!(command.starts_with('"') && command[1..].contains(".exe\" "), "{command}");
    }
}
