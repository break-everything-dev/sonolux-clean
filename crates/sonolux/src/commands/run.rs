//! `sonolux run` and `sonolux daemon`.

use std::fs::OpenOptions;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use sonolux_core::config::{Config, InstanceConfig, Mode};

use super::{config_path, pretty_path, socket_path, ExitError, EXIT_ALREADY_RUNNING, EXIT_BAD_CONFIG};
use crate::app::ipc_server::{probe, AlreadyRunning, SocketState};
use crate::app::state::ConfigOverrides;
use crate::app::{launch, restart, Ended, LaunchOptions};
use crate::cli::{DaemonArgs, GlobalArgs, RunArgs};
use crate::graphics::Boot;

/// Build the instance `sonolux run` shows: the named (or first) configured
/// instance, with command-line flags on top.
pub fn run_instance(config: &Config, args: &RunArgs) -> InstanceConfig {
    let configured = config.effective_instances();
    let base = match &args.instance {
        Some(name) => configured
            .iter()
            .find(|i| &i.name == name)
            .cloned()
            .unwrap_or_else(|| InstanceConfig { name: name.clone(), ..InstanceConfig::default() }),
        None => configured.first().cloned().unwrap_or_default(),
    };
    let mut inst = base;
    if let Some(mode) = args.mode {
        let mode: Mode = mode.into();
        if mode != inst.mode {
            if mode != Mode::Desktop && inst.output == "all" {
                // "all" makes sense for desktop bars, not for one window.
                inst.output = "primary".into();
            }
            if args.instance.is_none() {
                // `sonolux run --mode window` is not "the desktop instance".
                inst.name = mode_name(mode).to_owned();
            }
        }
        inst.mode = mode;
    }
    if let Some(output) = &args.output {
        inst.output.clone_from(output);
    }
    if let Some(preset) = &args.preset {
        inst.preset = Some(preset.clone());
    }
    if let Some(layer) = args.layer {
        inst.layer = layer;
    }
    inst
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Desktop => "desktop",
        Mode::Window => "window",
        Mode::Fullscreen => "fullscreen",
        Mode::Stream => "stream",
    }
}

fn overrides(global: &GlobalArgs, args: &RunArgs) -> ConfigOverrides {
    ConfigOverrides {
        audio_backend: args.audio_backend.map(Into::into),
        audio_file: args.audio_file.clone(),
        gpu: global.gpu,
    }
}

/// Run the visualizer; an in-place restart replaces this process.
fn launch_and_restart(opts: LaunchOptions) -> Result<()> {
    match launch(opts).map_err(map_already_running)? {
        Ended::Quit => Ok(()),
        Ended::Restart { handoff, ipc } => Err(restart::exec(&handoff, ipc)),
    }
}

fn already_running(path: &std::path::Path) -> ExitError {
    ExitError::new(
        EXIT_ALREADY_RUNNING,
        format!(
            "Sonolux is already running (socket {}).\nUse `sonolux status` to see it or `sonolux quit` to stop it.",
            pretty_path(path)
        ),
    )
}

fn map_already_running(e: anyhow::Error) -> anyhow::Error {
    match e.downcast::<AlreadyRunning>() {
        Ok(AlreadyRunning(path)) => already_running(&path).into(),
        Err(e) => e,
    }
}

/// Load and validate the config for `run` and `daemon`. A broken file is
/// refused (exit status [`EXIT_BAD_CONFIG`]) rather than silently replaced by
/// the defaults: the user's instances, layout and audio settings would
/// otherwise vanish without a word.
pub fn load_config(path: &std::path::Path) -> Result<Config> {
    // Printed once on stderr (the journal, under systemd), not logged twice.
    Config::load(path).map_err(|e| {
        ExitError::new(
            EXIT_BAD_CONFIG,
            format!(
                "{e}\nFix {} (`sonolux config check` lists every problem) or move it away to use the defaults.",
                pretty_path(path)
            ),
        )
        .into()
    })
}

/// `sonolux run`.
pub fn run(global: &GlobalArgs, args: &RunArgs, graphics: Boot) -> Result<()> {
    let path = config_path(global);
    let config = load_config(&path)?;
    let instance = run_instance(&config, args);
    let socket = socket_path(global);
    let serve_ipc = match probe(&socket) {
        // Our own socket, kept open across an in-place restart.
        _ if graphics.ipc_fds.is_some() => true,
        SocketState::Free | SocketState::Stale => true,
        SocketState::Live => {
            tracing::info!(
                "a daemon owns {}; this visualizer will not answer control commands",
                socket.display()
            );
            false
        }
        SocketState::Foreign(uid) => {
            tracing::warn!(
                "{} is served by another user (uid {uid}); this visualizer will not answer control commands",
                socket.display()
            );
            false
        }
    };
    if let Some(preset) = &instance.preset {
        let lib = sonolux_core::preset::PresetLibrary::load(&crate::app::user_preset_dirs());
        if lib.get(preset).is_none() {
            return Err(anyhow!(
                "unknown preset {preset:?}; see `sonolux list presets` or `sonolux render --help`"
            ));
        }
    }
    launch_and_restart(LaunchOptions {
        config,
        config_path: path,
        daemon: false,
        headless: false,
        watch: args.watch,
        socket,
        serve_ipc,
        instance: Some(instance),
        overrides: overrides(global, args),
        window_size: args.size,
        graphics,
        no_instances: false,
    })
}

/// `sonolux daemon`.
pub fn daemon(global: &GlobalArgs, args: &DaemonArgs, graphics: Boot) -> Result<()> {
    let socket = socket_path(global);
    // (After an in-place restart the live socket is our own.)
    if graphics.ipc_fds.is_none() && probe(&socket) == SocketState::Live {
        return Err(already_running(&socket).into());
    }
    let path = config_path(global);
    // Refuse a broken config, like `run` and `reload` do. The systemd unit
    // does not restart on this exit status; the error is in the journal and
    // `sonolux doctor` / `sonolux config check` explain it.
    let config = load_config(&path)?;
    if args.detach {
        return detach(global, args);
    }
    launch_and_restart(LaunchOptions {
        config,
        config_path: path,
        daemon: true,
        headless: args.headless,
        watch: args.watch,
        socket,
        serve_ipc: true,
        instance: None,
        overrides: ConfigOverrides { gpu: global.gpu, ..ConfigOverrides::default() },
        window_size: None,
        graphics,
        no_instances: args.no_instances,
    })
}

/// Do not pass this process's input and output on to programs it starts: a
/// program that waits for them to close (the control panel) would wait as long
/// as the daemon runs.
#[cfg(windows)]
fn keep_std_handles() {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: only changes a flag; a missing handle is refused.
        unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
    }
}

/// Re-run ourselves in the background and wait until the socket answers.
fn detach(global: &GlobalArgs, args: &DaemonArgs) -> Result<()> {
    let log_path = sonolux_core::paths::cache_dir().join("daemon.log");
    if let Some(dir) = log_path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    // Keep the log from growing forever: start a new one past 1 MiB.
    if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(&log_path, log_path.with_extension("log.old"));
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("cannot open {}", log_path.display()))?;
    let exe = std::env::current_exe().context("cannot find the sonolux binary")?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon");
    if args.headless {
        cmd.arg("--headless");
    }
    if args.watch {
        cmd.arg("--watch");
    }
    if args.no_instances {
        cmd.arg("--no-instances");
    }
    if let Some(c) = &global.config {
        cmd.arg("--config").arg(c);
    }
    if let Some(gpu) = global.gpu {
        cmd.arg("--gpu").arg(gpu.as_str());
    }
    let socket = socket_path(global);
    cmd.arg("--socket").arg(&socket);
    for _ in 0..global.verbose {
        cmd.arg("-v");
    }
    // Own session (and so process group, without a controlling terminal):
    // Ctrl+C or closing this terminal must not reach the daemon.
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
    #[cfg(windows)]
    {
        // A console of its own, which nobody sees.
        cmd.creation_flags(sonolux_core::windows::CREATE_NO_WINDOW);
        keep_std_handles();
    }
    // SAFETY: setsid is async-signal-safe and touches no memory of the
    // parent; it runs in the forked child just before exec.
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("cannot start the daemon")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if probe(&socket) == SocketState::Live {
            if !global.quiet {
                println!("Sonolux daemon started (pid {}). Log: {}", child.id(), pretty_path(&log_path));
            }
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            return Err(anyhow!(
                "the daemon exited during start-up ({status}); see {}",
                pretty_path(&log_path)
            ));
        }
        if Instant::now() >= deadline {
            return Err(anyhow!(
                "the daemon did not answer within 10 seconds; see {}",
                pretty_path(&log_path)
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::ModeArg;

    #[test]
    fn run_uses_the_first_instance_with_overrides() {
        let config = Config::from_toml(
            "[[instance]]\nname = \"bar\"\nheight = 200\n[[instance]]\nname = \"big\"\nmode = \"fullscreen\"\n",
        )
        .unwrap();
        let inst = run_instance(&config, &RunArgs::default());
        assert_eq!(inst.name, "bar");
        assert_eq!(inst.mode, Mode::Desktop);

        let args = RunArgs { mode: Some(ModeArg::Window), preset: Some("bars".into()), ..RunArgs::default() };
        let inst = run_instance(&config, &args);
        assert_eq!(
            (inst.name.as_str(), inst.mode, inst.output.as_str()),
            ("window", Mode::Window, "primary")
        );
        assert_eq!(inst.preset.as_deref(), Some("bars"));

        let args = RunArgs { instance: Some("big".into()), ..RunArgs::default() };
        assert_eq!(run_instance(&config, &args).mode, Mode::Fullscreen);

        let args =
            RunArgs { instance: Some("new".into()), output: Some("DP-2".into()), ..RunArgs::default() };
        let inst = run_instance(&config, &args);
        assert_eq!((inst.name.as_str(), inst.output.as_str()), ("new", "DP-2"));
    }

    #[test]
    fn audio_file_implies_file_backend() {
        let args = RunArgs { audio_file: Some("x.wav".into()), ..RunArgs::default() };
        let mut cfg = Config::default();
        overrides(&GlobalArgs::default(), &args).apply(&mut cfg);
        assert_eq!(cfg.audio.backend, sonolux_core::config::AudioBackendKind::File);
        assert_eq!(cfg.audio.file.as_deref(), Some(std::path::Path::new("x.wav")));
    }
}
