//! `sonolux`: the Sonolux command-line tool, visualizer and daemon.
//!
//! See `sonolux --help`. The visualizer itself lives in [`app`]; every other
//! command in [`commands`].

#[cfg_attr(windows, path = "windows/accent.rs")]
mod accent;
mod app;
mod background;
mod cli;
mod commands;
mod graphics;
#[cfg(unix)]
mod session_wait;
#[cfg_attr(windows, path = "windows/stream.rs")]
mod stream;
mod table;

use std::process::ExitCode;

use anyhow::{anyhow, Result};
use clap::Parser;
use tracing_subscriber::EnvFilter;

use crate::cli::{Cli, Command, RunArgs};
use crate::commands::control::{self, Report};
use crate::commands::ExitError;
use sonolux_core::ipc::Request;

/// Set each variable that the user has not set. Must run before any thread
/// exists (changing the environment is not thread-safe).
fn set_env_defaults(defaults: &[(&str, &str)]) {
    for (key, value) in defaults {
        if std::env::var_os(key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

fn main() -> ExitCode {
    // Mesa's EGL prints "libEGL warning: DRI3 error ..." while probing for a
    // GPU, even when it then falls back to software rendering and works. It
    // is noise for users; `sonolux doctor` reports the real graphics state.
    // Export EGL_LOG_LEVEL=warning to see the messages again.
    set_env_defaults(&[("EGL_LOG_LEVEL", "fatal")]);
    let cli = Cli::parse();
    let long_running = matches!(cli.command, Command::Run(_) | Command::Daemon(_));
    // The visualizer writes to sockets and `render` to an ffmpeg pipe: there a
    // closed pipe must be an error we handle, not a fatal signal.
    #[cfg(unix)]
    if !long_running && !matches!(cli.command, Command::Render(_)) {
        restore_sigpipe();
    }
    init_tracing(&cli, long_running);
    #[cfg(unix)]
    // Started from the systemd unit before the session published its
    // display: wait for it, then start again with it (does not return then).
    if let Command::Daemon(args) = &cli.command {
        if args.wait_for_display {
            if let Err(e) = session_wait::wait_then_reexec() {
                eprintln!("sonolux: {e:#}");
                return ExitCode::FAILURE;
            }
        }
    }
    // Still single-threaded: the graphics environment can be set here.
    let boot = graphics::boot(&cli);
    match dispatch(&cli, boot) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let (code, kind, message) = describe_error(&e);
            if message.is_empty() {
                // Already reported (for example `--json config check`).
            } else if cli.global.json {
                // Scripts parse stdout: give them the error there, as JSON.
                let json = serde_json::json!({ "error": { "kind": kind, "message": message } });
                println!("{json}");
            } else {
                eprintln!("sonolux: {message}");
            }
            ExitCode::from(code)
        }
    }
}

/// Exit status, machine-readable kind and message for a failed command.
fn describe_error(e: &anyhow::Error) -> (u8, &'static str, String) {
    use commands::{
        EXIT_ALREADY_RUNNING, EXIT_BAD_CONFIG, EXIT_DISPLAY_GONE, EXIT_NOT_RUNNING, EXIT_NO_GRAPHICS,
    };
    use sonolux_core::ipc::ErrorKind;
    if let Some(exit) = e.downcast_ref::<ExitError>() {
        let kind = match exit.code {
            EXIT_NOT_RUNNING => "not_running",
            EXIT_ALREADY_RUNNING => "already_running",
            EXIT_BAD_CONFIG => "invalid_config",
            EXIT_DISPLAY_GONE => "display_gone",
            EXIT_NO_GRAPHICS => "no_graphics",
            _ => "failed",
        };
        return (exit.code, kind, exit.message.clone());
    }
    if let Some(remote) = e.downcast_ref::<control::RemoteError>() {
        let kind = match remote.kind {
            ErrorKind::NotFound => "not_found",
            ErrorKind::InvalidArgument => "invalid_argument",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::Internal => "internal",
        };
        return (1, kind, remote.message.clone());
    }
    (1, "failed", format!("{e:#}"))
}

/// Short-lived commands die quietly on a closed pipe (`sonolux list presets | head`)
/// instead of panicking in `println!`.
#[cfg(unix)]
fn restore_sigpipe() {
    // SAFETY: setting a signal disposition to SIG_DFL at start-up, before any
    // threads exist, has no memory-safety implications.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

fn init_tracing(cli: &Cli, long_running: bool) {
    let level = match (cli.global.quiet, cli.global.verbose, long_running) {
        (true, _, _) => "error",
        (false, 0, true) => "info",
        (false, 0, false) => "warn",
        (false, 1, _) => "info",
        (false, 2, _) => "debug",
        _ => "trace",
    };
    // Our crates at the chosen level, everything else one notch quieter.
    // The audio decoder logs raw errors ("probe reach EOF") that our own
    // messages already explain; only show them when debugging.
    let decoder = if cli.global.verbose >= 2 { "debug" } else { "off" };
    let default = format!(
        "{},sonolux={level},sonolux_core={level},sonolux_audio={level},sonolux_render={level},sonolux_platform={level},\
         symphonia={decoder},symphonia_core={decoder},symphonia_bundle_mp3={decoder},symphonia_format_riff={decoder},\
         symphonia_format_ogg={decoder},symphonia_bundle_flac={decoder}",
        if cli.global.verbose >= 2 { "info" } else { "warn" }
    );
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    use std::io::IsTerminal;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_target(cli.global.verbose >= 2)
        .without_time()
        .try_init();
}

fn dispatch(cli: &Cli, boot: graphics::Boot) -> Result<()> {
    let g = &cli.global;
    match &cli.command {
        Command::Run(args) => commands::run::run(g, args, boot),
        Command::Daemon(args) => commands::run::daemon(g, args, boot),
        Command::Next(t) => {
            control::switch(g, Request::Next { instance: t.instance.clone() }, t.instance.as_deref(), false)
        }
        Command::Prev(t) => control::switch(
            g,
            Request::Previous { instance: t.instance.clone() },
            t.instance.as_deref(),
            false,
        ),
        Command::Random(t) => {
            control::switch(g, Request::Random { instance: t.instance.clone() }, t.instance.as_deref(), false)
        }
        Command::Set { preset, keep, target } => control::switch(
            g,
            Request::SetPreset { instance: target.instance.clone(), preset: preset.clone() },
            target.instance.as_deref(),
            *keep,
        ),
        Command::Keep { off, target } => control::keep(g, *off, target.instance.as_deref()),
        Command::Param { name: Some(name), value: Some(value), target, save, .. } => {
            control::simple(
                g,
                Request::SetParam {
                    instance: target.instance.clone(),
                    name: name.clone(),
                    value: value.clone(),
                },
                target.instance.as_deref(),
                Report::Params,
            )?;
            if *save {
                control::param_save(g, target.instance.as_deref())?;
            }
            Ok(())
        }
        Command::Param { name, target, save, reset: true, .. } => {
            control::param_reset(g, name.as_deref(), target.instance.as_deref())?;
            if *save {
                control::param_save(g, target.instance.as_deref())?;
            }
            Ok(())
        }
        Command::Param { name: None, target, save: true, .. } => {
            control::param_save(g, target.instance.as_deref())
        }
        Command::Param { name: Some(name), target, .. } => Err(anyhow!(
            "`param {name}` needs a value, e.g. `sonolux param {name} 1.5`.\n\
             `sonolux param --list{}` shows the parameters and their ranges.",
            target.instance.as_deref().map(|i| format!(" -i {i}")).unwrap_or_default()
        )),
        Command::Param { target, .. } => control::param_list(g, target.instance.as_deref()),
        Command::Palette { palette, target } => control::simple(
            g,
            Request::SetPalette { instance: target.instance.clone(), palette: palette.clone() },
            target.instance.as_deref(),
            Report::Palette,
        ),
        Command::Pause(t) => control::simple(
            g,
            Request::Pause { instance: t.instance.clone() },
            t.instance.as_deref(),
            Report::Pause,
        ),
        Command::Resume(t) => control::simple(
            g,
            Request::Resume { instance: t.instance.clone() },
            t.instance.as_deref(),
            Report::Pause,
        ),
        Command::Toggle(t) => control::simple(
            g,
            Request::TogglePause { instance: t.instance.clone() },
            t.instance.as_deref(),
            Report::Pause,
        ),
        Command::Opacity { value, target } => control::simple(
            g,
            Request::SetOpacity { instance: target.instance.clone(), opacity: *value },
            target.instance.as_deref(),
            Report::Opacity,
        ),
        Command::Layer { layer, target, .. } if layer.is_empty() => {
            control::layer_show(g, target.instance.as_deref())
        }
        Command::Layer { layer, target, save } => {
            let layer = layer.join(" ").parse::<sonolux_core::config::Layer>().map_err(|e| anyhow!(e))?;
            control::simple(
                g,
                Request::SetLayer { instance: target.instance.clone(), layer },
                target.instance.as_deref(),
                Report::Layer,
            )?;
            if *save {
                control::layer_save(g, layer, target.instance.as_deref())?;
            }
            Ok(())
        }
        Command::Background { image, fit, target } => {
            control::background(g, image.as_deref(), *fit, target.instance.as_deref())
        }
        Command::PickImage { title } => commands::misc::pick_image(title),
        #[cfg(unix)]
        Command::Wallpaper { action } => commands::wallpaper::run(g, action),
        #[cfg(windows)]
        Command::Wallpaper { .. } => Err(anyhow!("the desktop wallpaper is for KDE Plasma on Linux")),
        Command::Fullscreen(args) => {
            // After an in-place restart this process is the visualizer:
            // asking "the daemon" would ask itself.
            if boot.handoff.is_none() && control::fullscreen(g, args)? {
                return Ok(());
            }
            let run = RunArgs {
                mode: Some(cli::ModeArg::Fullscreen),
                preset: args.preset.clone(),
                output: args.output.clone(),
                instance: Some(args.target.instance.clone().unwrap_or_else(|| "fullscreen".into())),
                ..RunArgs::default()
            };
            commands::run::run(g, &run, boot)
        }
        Command::Start(args) => control::start(g, args),
        Command::Stop { name, target } => {
            let name = name.clone().or_else(|| target.instance.clone()).unwrap_or_default();
            control::simple(g, Request::StopInstance { name: name.clone() }, None, Report::Nothing)?;
            if !g.quiet && !g.json {
                println!("Stopped {}.", table::printable(&name));
            }
            Ok(())
        }
        Command::Instance { action } => commands::instance::run(g, action),
        Command::Status(t) => control::status(g, t.instance.as_deref()),
        Command::Usage(args) => commands::usage::usage(g, args),
        Command::List { what, target } => control::list(g, *what, target.instance.as_deref()),
        Command::Subscribe(args) => control::subscribe(g, args),
        Command::Reload { presets_only } => control::reload(g, *presets_only),
        Command::Quit => control::quit(g),
        Command::Ping => control::ping(g),
        Command::Render(args) => commands::render::run(g, args, &boot),
        Command::Config { action } => commands::config_cmd::run(g, action),
        Command::Service { action } => commands::service::run(g, action),
        Command::Doctor => commands::doctor::run(g, &boot),
        Command::ProbeGraphics { backend, transparent, headless } => {
            commands::doctor::probe_graphics(*backend, *transparent, *headless)
        }
        Command::Gui { args } => commands::misc::gui(g, args),
        Command::Completions { shell } => {
            commands::misc::completions(*shell);
            Ok(())
        }
        Command::Man { dir } => {
            let pages = commands::misc::man(dir)?;
            if !g.quiet {
                println!("Wrote {} man pages to {}", pages.len(), dir.display());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_defaults_do_not_override_the_user() {
        std::env::set_var("SONOLUX_TEST_SET_BY_USER", "mine");
        std::env::remove_var("SONOLUX_TEST_UNSET");
        set_env_defaults(&[("SONOLUX_TEST_SET_BY_USER", "ours"), ("SONOLUX_TEST_UNSET", "ours")]);
        assert_eq!(std::env::var("SONOLUX_TEST_SET_BY_USER").unwrap(), "mine");
        assert_eq!(std::env::var("SONOLUX_TEST_UNSET").unwrap(), "ours");
    }
}
