//! Running the `sonolux` command, login autostart, and the GUI's own preferences.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;

use sonolux_core::paths;

use crate::theme::Appearance;

/// A background task the UI started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// `sonolux daemon --detach`.
    StartDaemon,
    /// `sonolux service enable`.
    EnableAutostart,
    /// `sonolux service disable`.
    DisableAutostart,
}

impl Task {
    /// Arguments for the `sonolux` command.
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::StartDaemon => &["daemon", "--detach"],
            Self::EnableAutostart => &["service", "enable"],
            Self::DisableAutostart => &["service", "disable"],
        }
    }

    /// What it does, for messages ("start Sonolux").
    pub fn label(self) -> &'static str {
        match self {
            Self::StartDaemon => "start Sonolux",
            Self::EnableAutostart => "turn on start at login",
            Self::DisableAutostart => "turn off start at login",
        }
    }
}

/// Outcome of a [`Task`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskResult {
    /// Which task.
    pub task: Task,
    /// `Err` holds a message for humans.
    pub result: Result<(), String>,
}

/// The `sonolux` executable: `$SONOLUX_BIN`, else next to this program, else `$PATH`.
pub fn sonolux_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("SONOLUX_BIN") {
        return PathBuf::from(bin);
    }
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(format!("sonolux{}", std::env::consts::EXE_SUFFIX))));
    match sibling {
        Some(path) if path.is_file() => path,
        _ => PathBuf::from("sonolux"),
    }
}

/// Run `task` on a background thread; the result arrives on `done`, then `notify` is called.
/// A custom daemon `socket` is passed on with `--socket`.
pub fn spawn_task(
    task: Task,
    socket: Option<PathBuf>,
    done: Sender<TaskResult>,
    notify: impl Fn() + Send + 'static,
) {
    let spawned = std::thread::Builder::new().name("sonolux-task".into()).spawn(move || {
        let result = run_task(task, socket);
        let _ = done.send(TaskResult { task, result });
        notify();
    });
    if let Err(e) = spawned {
        tracing::error!("cannot start a thread for {}: {e}", task.label());
    }
}

/// Start the visualizer and wait until it answers.
pub fn start_daemon(socket: Option<PathBuf>) -> Result<(), String> {
    run_task(Task::StartDaemon, socket)
}

fn run_task(task: Task, socket: Option<PathBuf>) -> Result<(), String> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if let Some(socket) = socket {
        args.push("--socket".into());
        args.push(socket.into());
    }
    args.extend(task.args().iter().map(Into::into));
    run_with(&sonolux_bin(), &args)
}

/// Programs started from the panel (the sonolux command, the file opener)
/// get the user's own graphics environment, not the one this panel set up
/// for itself (`render.gpu = "software"`), and follow the config file rather
/// than a `--gpu` the panel was started with.
fn plain_env(cmd: &mut Command) -> &mut Command {
    for (key, value) in sonolux_core::graphics::default_env_changes(|k| std::env::var(k).ok()) {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
    // No console window for them, not even for a moment.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(cmd, sonolux_core::windows::CREATE_NO_WINDOW);
    cmd.env_remove("SONOLUX_GPU")
}

fn run_with<S: AsRef<std::ffi::OsStr>>(bin: &Path, args: &[S]) -> Result<(), String> {
    let output = plain_env(&mut Command::new(bin))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "The sonolux command wasn't found. Check that Sonolux is installed.".to_owned()
            }
            _ => format!("Couldn't run {}: {e}", bin.display()),
        })?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        Err(if last.is_empty() { format!("sonolux exited with {}", output.status) } else { last.to_owned() })
    }
}

/// Is Sonolux in the user's list of start-up programs?
#[cfg(windows)]
pub fn autostart_enabled() -> bool {
    sonolux_core::windows::autostart().is_some()
}

/// Is Sonolux set to start at login (systemd user unit enabled, or an XDG autostart entry)?
#[cfg(unix)]
pub fn autostart_enabled() -> bool {
    let unit = paths::systemd_user_unit();
    let wants = |target: &str| {
        unit.parent().is_some_and(|dir| dir.join(format!("{target}.wants")).join("sonolux.service").exists())
    };
    wants("default.target") || wants("graphical-session.target") || paths::autostart_entry().exists()
}

/// Open a file or folder with the desktop's default application.
pub fn open_path(path: &Path) {
    let target = if path.exists() { path } else { path.parent().unwrap_or(path) };
    let opener = if cfg!(windows) { "explorer" } else { "xdg-open" };
    if let Err(e) = plain_env(&mut Command::new(opener))
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        tracing::warn!("{opener} {}: {e}", target.display());
    }
}

/// The page of the Windows settings where the user picks an app's GPU.
#[cfg(windows)]
pub fn open_graphics_settings() {
    if let Err(e) = Command::new("explorer").arg("ms-settings:display-advancedgraphics").spawn() {
        tracing::warn!("cannot open the Windows settings: {e}");
    }
}

/// What a file chooser answered: the file, `None` when cancelled, or a message.
pub type Picked = Result<Option<String>, String>;

/// Ask the user for a picture with `sonolux pick-image` (the desktop's own
/// file chooser) on a background thread. `done` gets the chosen file (as
/// `~/...` under the home folder), `None` when the user cancelled, or a
/// message; then `notify` is called.
pub fn spawn_pick_image(done: Sender<Result<Option<String>, String>>, notify: impl Fn() + Send + 'static) {
    let spawned = std::thread::Builder::new().name("sonolux-pick".into()).spawn(move || {
        let bin = sonolux_bin();
        let result = plain_env(&mut Command::new(&bin))
            .arg("pick-image")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Couldn't run {}: {e}", bin.display()))
            .and_then(|out| {
                if out.status.success() {
                    let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                    Ok((!path.is_empty()).then(|| home_relative(&path)))
                } else {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                    Err(last.trim_start_matches("sonolux: ").to_owned())
                }
            });
        let _ = done.send(result);
        notify();
    });
    if let Err(e) = spawned {
        tracing::error!("cannot start a thread for the file chooser: {e}");
    }
}

/// `/home/me/x` as `~/x` (shorter in the config file and on screen).
pub fn home_relative(path: &str) -> String {
    paths::tilde(Path::new(path))
}

/// Settings of the control panel itself (`gui.toml` next to `config.toml`).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GuiPrefs {
    /// Light/dark choice.
    pub appearance: Appearance,
}

impl GuiPrefs {
    /// Where the preferences live.
    pub fn path() -> PathBuf {
        paths::config_dir().join("gui.toml")
    }

    /// Load (defaults when missing or unreadable).
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    /// Save; failures are logged, not fatal.
    pub fn save(&self, path: &Path) {
        let result = toml::to_string(self).map_err(|e| e.to_string()).and_then(|text| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(path, text).map_err(|e| e.to_string())
        });
        if let Err(e) = result {
            tracing::warn!("cannot save {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_round_trip() {
        let dir = std::env::temp_dir().join(format!("sonolux-gui-prefs-{}", std::process::id()));
        let path = dir.join("gui.toml");
        assert_eq!(GuiPrefs::load(&path), GuiPrefs::default());
        let prefs = GuiPrefs { appearance: Appearance::Light };
        prefs.save(&path);
        assert_eq!(GuiPrefs::load(&path), prefs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_binary_gives_a_helpful_error() {
        // A path that cannot exist: run_with must explain instead of panicking.
        let err = run_with(Path::new("/nonexistent/sonolux-test-binary"), &["daemon"]).unwrap_err();
        assert!(err.contains("wasn't found"), "{err}");
    }
}
