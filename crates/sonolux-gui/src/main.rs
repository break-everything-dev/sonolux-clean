//! `sonolux-gui`: the Sonolux control panel.
//!
//! A small egui window that talks to the Sonolux daemon over its IPC socket.
//! It never renders visualizations itself.

// No console window next to the panel.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod meter;
mod pages;
mod paint;
mod state;
mod system;
mod theme;
mod thumbs;
mod widgets;
mod worker;

use anyhow::Context as _;
use clap::Parser;
use eframe::egui;
use sonolux_core::config::GpuMode;

use crate::app::{Options, Page, SonoluxApp};
use crate::theme::Appearance;

/// Desktop app id; matches the `.desktop` file and icon name.
const APP_ID: &str = "io.github.break_everything_dev.Sonolux";

/// Control panel for the Sonolux music visualizer.
#[derive(Debug, Parser)]
#[command(name = "sonolux-gui", version, about)]
struct Cli {
    /// Page to open: now, gallery, instances, tune, usage or settings.
    #[arg(long, value_name = "PAGE", value_parser = parse_page)]
    page: Option<Page>,
    /// Light or dark appearance for this run (default: the saved choice).
    #[arg(long, value_name = "THEME", value_parser = parse_appearance)]
    theme: Option<Appearance>,
    /// Daemon socket (default: the per-user runtime socket).
    #[arg(long, value_name = "PATH", env = "SONOLUX_SOCKET")]
    socket: Option<std::path::PathBuf>,
    /// Start the visualizer in the background instead of opening the panel
    /// (what Windows runs at sign-in: no console window shows up).
    #[arg(long, hide = !cfg!(windows))]
    start_visualizer: bool,
}

fn parse_page(s: &str) -> Result<Page, String> {
    Page::parse(s)
        .ok_or_else(|| format!("unknown page {s:?}: use now, gallery, instances, tune, usage or settings"))
}

fn parse_appearance(s: &str) -> Result<Appearance, String> {
    match s.to_ascii_lowercase().as_str() {
        "system" => Ok(Appearance::System),
        "dark" => Ok(Appearance::Dark),
        "light" => Ok(Appearance::Light),
        _ => Err(format!("unknown theme {s:?}: use system, dark or light")),
    }
}

/// `SONOLUX_GPU`, else `render.gpu` from the config file.
fn gpu_mode() -> GpuMode {
    if let Some(mode) = std::env::var("SONOLUX_GPU").ok().and_then(|v| v.parse().ok()) {
        return mode;
    }
    let path = sonolux_core::paths::config_file();
    sonolux_core::config::Config::load(&path).map(|c| c.render.gpu).unwrap_or_default()
}

/// Started from a terminal, the panel prints its messages there (a program
/// with a window has no console of its own on Windows).
#[cfg(windows)]
fn use_the_terminal() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: no preconditions; it fails when there is no terminal.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn main() -> anyhow::Result<()> {
    #[cfg(windows)]
    use_the_terminal();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                // The clipboard probe warns on Wayland sessions without
                // Xwayland; the panel works (only pasting into fields is affected).
                .unwrap_or_else(|_| "warn,sonolux_gui=info,egui_winit::clipboard=error".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    if cli.start_visualizer {
        return system::start_daemon(cli.socket).map_err(|e| anyhow::anyhow!("cannot start Sonolux: {e}"));
    }
    // Before any thread exists (and before OpenGL loads): the panel draws
    // where the visualizer would (`render.gpu`, or `SONOLUX_GPU` from
    // `sonolux --gpu ... gui`).
    if sonolux_core::graphics::SOFTWARE_AVAILABLE && gpu_mode() == GpuMode::Software {
        sonolux_core::graphics::use_software_rendering();
    }
    let options = Options { page: cli.page, appearance: cli.theme, socket: cli.socket };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Sonolux")
        .with_app_id(APP_ID)
        .with_inner_size([960.0, 640.0])
        .with_min_inner_size([720.0, 480.0]);
    if let Some(icon) = app::icon_data() {
        viewport = viewport.with_icon(icon);
    }
    let native = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        // A control panel needs no depth/stencil buffers or multisampling.
        depth_buffer: 0,
        stencil_buffer: 0,
        multisampling: 0,
        ..Default::default()
    };
    eframe::run_native(
        "Sonolux",
        native,
        Box::new(move |cc| Ok(Box::new(SonoluxApp::new(cc, options)?) as Box<dyn eframe::App>)),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
    .context("cannot open the Sonolux window")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_help_and_the_error_name_every_page() {
        let help = Cli::command()
            .get_arguments()
            .find(|a| a.get_id() == "page")
            .and_then(|a| a.get_help())
            .map(ToString::to_string)
            .unwrap_or_default();
        let error = parse_page("nowhere").unwrap_err();
        for text in [help, error] {
            let names = text.rsplit(": ").next().unwrap_or_default().trim_start_matches("use ");
            let pages: Vec<Page> = names
                .trim_end_matches('.')
                .replace(" or ", ", ")
                .split(", ")
                .map(|n| Page::parse(n).unwrap_or_else(|| panic!("{n:?} is not a page: {text}")))
                .collect();
            assert_eq!(pages, Page::ALL, "{text}");
        }
    }
}
