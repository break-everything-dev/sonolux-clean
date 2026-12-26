//! `sonolux doctor`: explain what works in this session and how to fix what doesn't.

use std::sync::Arc;

use anyhow::{bail, Result};
use serde::Serialize;
use sonolux_core::config::{AudioBackendKind, Config, GpuMode};
use sonolux_core::graphics::SOFTWARE_AVAILABLE;
use sonolux_core::ipc::{AudioState, Client, GraphicsStatus, Request, Response, StatusInfo};
use sonolux_core::preset::PresetLibrary;
use sonolux_platform::{BackendChoice, SessionType};
use sonolux_render::glow::{self, HasContext};
use sonolux_render::{OfflineRenderer, RenderSettings, Renderer};

use super::{config_path, pretty_path, socket_path, ExitError};
use crate::app::ipc_server::{probe, SocketState};
use crate::cli::GlobalArgs;
use crate::graphics::{self, probe_in_child, Boot, ProbeReport, ProbeTarget};

/// Outcome of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Fine.
    Ok,
    /// Works, but could be better.
    Warn,
    /// Broken.
    Fail,
    /// For information.
    Info,
}

impl Level {
    fn symbol(self) -> &'static str {
        match self {
            Self::Ok => "\u{2713}",
            Self::Warn => "\u{26a0}",
            Self::Fail => "\u{2717}",
            Self::Info => "\u{b7}",
        }
    }
}

/// One diagnostic line.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    /// Group heading.
    pub section: &'static str,
    /// Result.
    pub level: Level,
    /// What was found.
    pub message: String,
    /// How to fix it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Debug, Default)]
struct Report {
    checks: Vec<Check>,
}

impl Report {
    fn add(&mut self, section: &'static str, level: Level, message: impl Into<String>, fix: Option<String>) {
        self.checks.push(Check { section, level, message: message.into(), fix });
    }
}

/// The session checks; returns whether a display server is reachable.
fn session(report: &mut Report) -> bool {
    const S: &str = "Session";
    let env = sonolux_platform::detect_environment();
    let has_display = env.session != SessionType::Unknown;
    let desktop = env.desktop.clone().unwrap_or_else(|| "unknown desktop".into());
    let wm = env.compositor.clone().or_else(|| env.x11_wm.clone()).unwrap_or_else(|| "unknown".into());
    match env.session {
        SessionType::Wayland => report.add(
            S,
            Level::Ok,
            format!(
                "Wayland session ({}) on {desktop}, compositor {wm}",
                env.wayland_display.clone().unwrap_or_default()
            ),
            None,
        ),
        SessionType::X11 => report.add(
            S,
            Level::Ok,
            format!(
                "X11 session ({}) on {desktop}, window manager {wm}",
                env.x11_display.clone().unwrap_or_default()
            ),
            None,
        ),
        SessionType::Windows => report.add(S, Level::Ok, "the Windows desktop", None),
        SessionType::Unknown => report.add(
            S,
            Level::Fail,
            "no display found: only `sonolux render` and `sonolux daemon --headless` work",
            Some(if cfg!(windows) {
                "run Sonolux as the user who is signed in to the desktop".into()
            } else {
                "run Sonolux inside your desktop session; for the systemd service run \
                 `systemctl --user import-environment WAYLAND_DISPLAY DISPLAY`"
                    .into()
            }),
        ),
    }
    if env.session == SessionType::Wayland {
        report.add(
            S,
            if env.layer_shell || env.xwayland { Level::Ok } else { Level::Warn },
            format!(
                "layer-shell: {}, XWayland: {}",
                if env.layer_shell { "yes" } else { "no" },
                if env.xwayland { "yes" } else { "no" }
            ),
            (!env.layer_shell && !env.xwayland).then(|| "enable XWayland for desktop mode".into()),
        );
    }
    match (env.recommended, env.recommended_window) {
        // Windows has only one.
        _ if env.session == SessionType::Windows => {}
        (Some(d), Some(w)) => {
            report.add(S, Level::Ok, format!("backend: {d} for the desktop, {w} for windows"), None)
        }
        (None, Some(w)) => report.add(
            S,
            Level::Warn,
            format!("desktop mode is not possible here; windows and full screen use {w}"),
            None,
        ),
        _ => {}
    }
    // The platform explains missing compositing, input shapes, XWayland...
    for note in env.notes {
        report.add(S, Level::Warn, note, None);
    }
    match crate::accent::read_with_timeout() {
        Some((rgb, source)) => {
            report.add(S, Level::Ok, format!("accent colour {} (from the {source})", rgb.to_hex()), None)
        }
        None => report.add(
            S,
            Level::Info,
            "no desktop accent colour found (palette \"accent\" uses a calm blue)",
            None,
        ),
    }
    has_display
}

#[cfg(windows)]
const MESA_FIX: &str = "install the driver of your graphics card (from its maker or Windows Update)";
#[cfg(unix)]
const MESA_FIX: &str = "install Mesa's OpenGL drivers (Debian/Ubuntu: libegl-mesa0 libgl1-mesa-dri; \
     Fedora: mesa-dri-drivers mesa-libEGL; Arch: mesa)";

fn graphics(report: &mut Report, boot: &Boot, has_display: bool, daemon: Option<&GraphicsStatus>) {
    const S: &str = "Graphics";
    let requested = boot.requested;
    match requested {
        GpuMode::Auto if !SOFTWARE_AVAILABLE => report.add(
            S,
            Level::Info,
            "Sonolux draws on the graphics card Windows picks (Settings > System > Display > Graphics)",
            None,
        ),
        GpuMode::Auto => {
            report.add(
                S,
                Level::Info,
                "render.gpu = auto: Sonolux draws on the GPU your desktop uses (with two, usually the built-in one)",
                None,
            )
        }
        GpuMode::Software => report.add(
            S,
            Level::Info,
            "render.gpu = software: Sonolux draws on the CPU and leaves the GPU alone",
            None,
        ),
    }

    // What the visualizer gets on screen, checked in a child process the
    // way the visualizer connects (and with its environment).
    let software = || {
        let target = ProbeTarget { headless: !has_display, ..ProbeTarget::default() };
        probe_in_child(GpuMode::Software, target, None)
    };
    if has_display {
        match (probe_in_child(requested, ProbeTarget::default(), None), requested) {
            (Ok(r), GpuMode::Auto) if r.software => report.add(
                S,
                Level::Warn,
                format!("on screen: OpenGL {} on {} (no GPU in use)", r.version, r.renderer),
                Some("software rendering is slow: lower render.fps / render.render_scale, or install GPU drivers".into()),
            ),
            (Ok(r), _) => report.add(S, Level::Ok, format!("on screen: OpenGL {} on {}", r.version, r.renderer), None),
            (Err(e), _) if !SOFTWARE_AVAILABLE => {
                report.add(S, Level::Fail, format!("cannot draw on screen: {e}"), Some(MESA_FIX.into()))
            }
            (Err(e), GpuMode::Auto) => match software() {
                Ok(sw) => report.add(
                    S,
                    Level::Warn,
                    format!("the GPU cannot draw ({e}); Sonolux falls back to {} (software)", sw.renderer),
                    Some("install or repair your GPU's OpenGL driver; Sonolux returns to the GPU once it works".into()),
                ),
                Err(sw) => report.add(
                    S,
                    Level::Fail,
                    format!("cannot draw on screen: {e} (software rendering: {sw})"),
                    Some(format!("{MESA_FIX}, or your GPU's OpenGL drivers")),
                ),
            },
            (Err(e), GpuMode::Software) => report.add(
                S,
                Level::Fail,
                format!("software rendering does not work here: {e}"),
                Some(format!("{MESA_FIX}, or set render.gpu = \"auto\"")),
            ),
        }
    }
    // The fall-back (and the `software` setting) needs Mesa's CPU renderer.
    if requested == GpuMode::Auto && SOFTWARE_AVAILABLE {
        match software() {
            Ok(r) if r.software => report.add(
                S,
                Level::Ok,
                format!("software rendering available ({}): the fall-back if the GPU fails", r.renderer),
                None,
            ),
            Ok(r) => report.add(
                S,
                Level::Warn,
                format!("software rendering is not available: the driver offers only {}", r.renderer),
                Some(format!("{MESA_FIX} for a fall-back when the GPU fails")),
            ),
            Err(e) => report.add(
                S,
                Level::Warn,
                format!(
                    "software rendering is not available ({e}): nothing to fall back to if the GPU fails"
                ),
                Some(MESA_FIX.into()),
            ),
        }
    }

    // `sonolux render` and thumbnails draw without the display server.
    let library = Arc::new(PresetLibrary::empty());
    match OfflineRenderer::new(16, 16, library, RenderSettings::default()) {
        Ok(off) => {
            let (renderer, version) =
                off.renderer_info().unwrap_or_else(|e| (format!("unknown ({e})"), String::new()));
            let level = if requested == GpuMode::Software
                && !sonolux_core::graphics::is_software_renderer(&renderer)
            {
                Level::Fail
            } else {
                Level::Ok
            };
            report.add(S, level, format!("`sonolux render`: OpenGL {version} on {renderer}"), None);
        }
        Err(e) => report.add(
            S,
            if has_display { Level::Warn } else { Level::Fail },
            format!("`sonolux render` cannot create an OpenGL 3.3 context: {e}"),
            Some(MESA_FIX.into()),
        ),
    }

    if let Some(g) = daemon {
        let what = match (&g.renderer, g.software) {
            (Some(r), true) => format!("the daemon draws on the CPU ({r})"),
            (Some(r), false) => format!("the daemon draws on the GPU ({r})"),
            (None, _) => "the daemon has not drawn anything yet".to_owned(),
        };
        match &g.problem {
            Some(p) => report.add(S, Level::Warn, format!("{what}: {p}"), None),
            None => report.add(S, Level::Ok, what, None),
        }
    }
}

/// The backend to probe: the visualizer's own (`--backend`), else the one
/// it would pick (`SONOLUX_BACKEND`, else automatic).
fn probe_backend(given: Option<BackendChoice>, transparent: bool) -> Option<BackendChoice> {
    if let Some(b) = given.filter(|b| *b != BackendChoice::Auto) {
        return Some(b);
    }
    if let Some(b) = std::env::var("SONOLUX_BACKEND").ok().and_then(|b| b.parse::<BackendChoice>().ok()) {
        if b != BackendChoice::Auto {
            return Some(b);
        }
    }
    let env = sonolux_platform::detect_environment();
    if transparent {
        env.recommended
    } else {
        env.recommended_window
    }
}

/// `sonolux probe-graphics`: create a context (and a renderer) and print
/// what the driver reports as JSON, or `{"error": ...}` (exit status 1).
pub fn probe_graphics(backend: Option<BackendChoice>, transparent: bool, headless: bool) -> Result<()> {
    let active = if sonolux_core::graphics::software_rendering_requested() {
        GpuMode::Software
    } else {
        GpuMode::Auto
    };
    let report = |renderer: String, version: String| ProbeReport {
        software: graphics::renderer_is_software(&renderer, active),
        renderer,
        version,
    };
    let result = if active == GpuMode::Auto && graphics::debug::gpu_failing() {
        Err("simulated GPU failure (SONOLUX_DEBUG_GPU)".to_owned())
    } else if headless {
        OfflineRenderer::new(16, 16, Arc::new(PresetLibrary::empty()), RenderSettings::default())
            .and_then(|off| off.renderer_info())
            .map(|(renderer, version)| report(renderer, version))
            .map_err(|e| e.to_string())
    } else {
        match probe_backend(backend, transparent) {
            None => Err("no display server".to_owned()),
            Some(backend) => sonolux_platform::with_probe_context(backend, transparent, |gl| {
                // SAFETY: the probe context is current; these only read strings.
                let (renderer, version) = unsafe {
                    (gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VERSION))
                };
                // The renderer has to work here, not just the context.
                match Renderer::new(gl.clone(), Arc::new(PresetLibrary::empty()), RenderSettings::default()) {
                    Ok(mut r) => {
                        r.destroy();
                        Ok(report(renderer, version))
                    }
                    Err(e) => Err(format!("{renderer}: cannot create a renderer: {e}")),
                }
            })
            .map_err(|e| e.to_string())
            .and_then(|r| r),
        }
    };
    match result {
        Ok(report) => {
            println!("{}", serde_json::to_string(&report)?);
            Ok(())
        }
        Err(e) => {
            println!("{}", serde_json::json!({ "error": e }));
            Err(ExitError::new(1, String::new()).into())
        }
    }
}

fn audio(report: &mut Report, daemon: Option<&StatusInfo>, configured: AudioBackendKind) {
    const S: &str = "Audio";
    if let Some(st) = daemon {
        let (backend, device, state) = (&st.audio_backend, st.audio_device.clone(), &st.audio_state);
        let (level, text) = match state {
            AudioState::Playing => (Level::Ok, "capturing, music playing".to_owned()),
            AudioState::Silent => (Level::Ok, "capturing (silent right now)".to_owned()),
            AudioState::Connecting => (Level::Warn, "connecting to the sound server".to_owned()),
            AudioState::Paused => (Level::Ok, "capture paused while every visualizer is paused".to_owned()),
            AudioState::Error(e) => (Level::Fail, format!("capture failed: {e}")),
        };
        let device = if device.is_empty() { "default monitor".to_owned() } else { device };
        report.add(S, level, format!("daemon: {backend} \u{b7} {device} \u{b7} {text}"), None);
    }
    let backends = sonolux_audio::available_backends();
    for b in &backends {
        if matches!(b.kind, AudioBackendKind::File | AudioBackendKind::Synthetic) {
            continue;
        }
        let wanted = configured == b.kind;
        let level = match (b.available, wanted) {
            (true, _) => Level::Ok,
            (false, true) => Level::Fail,
            (false, false) => Level::Info,
        };
        report.add(S, level, format!("{}: {}", b.name, b.detail), None);
    }
    let server = backends.iter().any(|b| {
        use AudioBackendKind::{Pipewire, Pulse, Wasapi};
        b.available && matches!(b.kind, Pipewire | Pulse | Wasapi)
    });
    if configured == AudioBackendKind::Auto && !server {
        report.add(
            S,
            Level::Fail,
            if cfg!(windows) { "no sound output" } else { "no PipeWire or PulseAudio server answers" },
            Some(if cfg!(windows) {
                "connect speakers or headphones; Sonolux hears what Windows plays on them".into()
            } else {
                "start your sound server, or set audio.backend = \"fifo\" (MPD) or \"synthetic\" to test"
                    .into()
            }),
        );
    }
    match sonolux_audio::list_sources() {
        Ok(sources) => match sources.iter().find(|s| s.is_default && s.is_monitor) {
            Some(m) => {
                report.add(S, Level::Ok, format!("monitor source: {} ({})", m.description, m.name), None)
            }
            None if sources.iter().any(|s| s.is_monitor) => {
                report.add(S, Level::Warn, "no monitor of the default output found; set audio.device", None)
            }
            None => report.add(
                S,
                Level::Warn,
                "no monitor sources: Sonolux cannot hear what is playing",
                Some("select an output device in your sound settings".into()),
            ),
        },
        Err(e) if server => report.add(S, Level::Warn, format!("cannot list sources: {e}"), None),
        Err(_) => {}
    }
}

fn config_and_presets(report: &mut Report, global: &GlobalArgs) -> Result<()> {
    const S: &str = "Configuration";
    let path = config_path(global);
    let check = super::config_cmd::check(&path)?;
    if !check.exists {
        report.add(S, Level::Ok, format!("{} not present: defaults in use", pretty_path(&path)), None);
    } else if check.is_ok() {
        report.add(S, Level::Ok, format!("{} is valid", pretty_path(&path)), None);
    }
    for e in &check.errors {
        report.add(S, Level::Fail, e.clone(), Some("run `sonolux config edit`".into()));
    }
    for w in &check.warnings {
        report.add(S, Level::Warn, w.clone(), None);
    }
    if check.is_ok() {
        if let Ok(cfg) = sonolux_core::config::Config::load(&path) {
            for (level, note, fix) in latency_notes(&cfg) {
                report.add(S, level, note, fix);
            }
        }
    }
    let library = PresetLibrary::load(&crate::app::user_preset_dirs());
    let user = library.iter().filter(|p| p.origin != sonolux_core::preset::PresetOrigin::Builtin).count();
    let transparent = library.iter().filter(|p| p.manifest.transparent).count();
    report.add(
        "Presets",
        if library.is_empty() { Level::Fail } else { Level::Ok },
        format!(
            "{} presets ({} for the desktop, {} from {}), {} palettes",
            library.len(),
            transparent,
            user,
            pretty_path(&sonolux_core::paths::user_presets_dir()),
            library.palettes().count()
        ),
        None,
    );
    for e in library.errors() {
        report.add("Presets", Level::Warn, format!("skipped: {e}"), None);
    }
    Ok(())
}

/// Settings that make the picture lag the music: rise smoothing, and a
/// desktop frame rate below 60.
fn latency_notes(cfg: &sonolux_core::config::Config) -> Vec<(Level, String, Option<String>)> {
    let mut notes = Vec::new();
    let tau_ms = sonolux_audio::analyzer::smooth::factor_to_tau(cfg.analysis.attack) * 1000.0;
    if tau_ms >= 2.0 {
        notes.push((
            Level::Warn,
            format!(
                "analysis.attack = {}: rising levels lag the music by about {tau_ms:.0} ms",
                cfg.analysis.attack
            ),
            Some("set it to 0 (instant, the default) or delete the line".into()),
        ));
    }
    let desktop = cfg.effective_instances().iter().any(|i| i.mode == sonolux_core::config::Mode::Desktop);
    let fps = cfg.render.desktop_fps;
    if desktop && fps < 60 {
        let extra = 500.0 / f64::from(fps.max(1)) - 500.0 / 60.0;
        notes.push((
            Level::Info,
            format!(
                "render.desktop_fps = {fps}: desktop visualizers show the music about {extra:.0} ms later on \
                 average than at 60 fps"
            ),
            None,
        ));
    }
    notes
}

fn daemon(report: &mut Report, global: &GlobalArgs) -> Option<StatusInfo> {
    const S: &str = "Daemon";
    let socket = socket_path(global);
    let mut daemon_status = None;
    match probe(&socket) {
        SocketState::Live => {
            let status = Client::connect(&socket).ok().and_then(|mut c| match c.request(Request::Status) {
                Ok(Response::Status(st)) => Some(super::control::sanitize(st)),
                _ => None,
            });
            match status {
                Some(st) => {
                    report.add(
                        S,
                        Level::Ok,
                        format!(
                            "running: pid {}, {} on {}, {} instance(s)",
                            st.pid,
                            st.platform,
                            st.compositor,
                            st.instances.len()
                        ),
                        None,
                    );
                    daemon_status = Some(st);
                }
                None => report.add(S, Level::Warn, "socket exists but the daemon does not answer", None),
            }
        }
        SocketState::Foreign(uid) => report.add(
            S,
            Level::Fail,
            format!("{} is served by another user (uid {uid})", socket.display()),
            Some("Sonolux refuses to use it; set XDG_RUNTIME_DIR or --socket to a private place".into()),
        ),
        SocketState::Stale => report.add(
            S,
            Level::Warn,
            format!("stale socket {} (a previous daemon crashed?)", socket.display()),
            Some("`sonolux daemon` removes it automatically".into()),
        ),
        SocketState::Free => report.add(
            S,
            Level::Info,
            "not running",
            Some("start it with `sonolux service enable` (now and at login) or `sonolux daemon`".into()),
        ),
    }
    login_service(report, global);
    daemon_status
}

/// How Sonolux starts at login.
#[cfg(windows)]
fn login_service(report: &mut Report, global: &GlobalArgs) {
    let starts = super::service::collect_status(global).autostart_enabled;
    let text = if starts { "starts when you sign in" } else { "does not start when you sign in" };
    report.add("Daemon", Level::Info, text, None);
}

/// How Sonolux starts at login.
#[cfg(unix)]
fn login_service(report: &mut Report, global: &GlobalArgs) {
    const S: &str = "Daemon";
    let st = super::service::collect_status(global);
    if st.unit_installed {
        report.add(
            S,
            Level::Info,
            format!("systemd unit installed (enabled: {}, active: {})", st.unit_enabled, st.unit_active),
            None,
        );
        if st.unit_current == Some(false) {
            report.add(
                S,
                Level::Warn,
                "the systemd unit is from an older Sonolux (older units can skip Sonolux at login \
                 when the desktop tells systemd its display late)",
                Some("sonolux service install".into()),
            );
        }
        if st.unit_skipped {
            report.add(
                S,
                Level::Warn,
                "skipped at this login: systemd did not know your display yet when the session started",
                Some("sonolux service install && systemctl --user start sonolux".into()),
            );
        }
        if st.unit_waiting {
            report.add(
                S,
                Level::Info,
                "the service is waiting for your desktop session to tell systemd its display \
                 (WAYLAND_DISPLAY or DISPLAY); it starts as soon as it does",
                Some(
                    "if it never does, your session does not tell systemd: \
                     systemctl --user import-environment WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE"
                        .into(),
                ),
            );
        }
    } else if st.autostart_installed {
        report.add(S, Level::Info, "starts at login via XDG autostart", None);
    }
}

/// The KDE Plasma wallpaper: installed, runnable, able to show the stream.
#[cfg(unix)]
fn plasma_wallpaper(report: &mut Report) {
    const SECTION: &str = "Plasma wallpaper";
    let id = super::wallpaper::PLASMA_PLUGIN_ID;
    let installed = std::iter::once(super::wallpaper::plasma_dir())
        .chain(
            ["/usr/share", "/usr/local/share"]
                .map(|d| std::path::Path::new(d).join("plasma/wallpapers").join(id)),
        )
        .find(|d| d.join("contents/ui/main.qml").is_file());
    let kde = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_uppercase().contains("KDE");
    let Some(dir) = installed else {
        if kde {
            report.add(
                SECTION,
                Level::Info,
                "not installed (Sonolux can be your Plasma wallpaper)",
                Some("sonolux wallpaper install".into()),
            );
        }
        return;
    };
    let qml = std::fs::read_to_string(dir.join("contents/ui/main.qml")).unwrap_or_default();
    // The command it runs: `"/path/sonolux".indexOf(...)`, or plain `sonolux`.
    let bin = qml
        .split("readonly property string sonolux: \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .filter(|b| !b.starts_with('@'))
        .map(str::to_owned);
    match bin.as_deref() {
        Some(b) if !std::path::Path::new(b).is_file() => report.add(
            SECTION,
            Level::Warn,
            format!("installed in {}, but it runs {b}, which does not exist", pretty_path(&dir)),
            Some("sonolux wallpaper install".into()),
        ),
        Some(b) => {
            report.add(SECTION, Level::Ok, format!("installed in {} (runs {b})", pretty_path(&dir)), None)
        }
        None => report.add(SECTION, Level::Ok, format!("installed in {}", pretty_path(&dir)), None),
    }
    if !super::wallpaper::kpipewire_found() {
        report.add(
            SECTION,
            Level::Warn,
            "KDE's PipeWire module for QML (kpipewire) was not found: the wallpaper can only show its picture",
            Some("install kpipewire (qml6-module-org-kde-pipewire on Debian and Ubuntu)".into()),
        );
    }
}

/// Run every check and print the report.
pub fn run(global: &GlobalArgs, boot: &Boot) -> Result<()> {
    let mut report = Report::default();
    let has_display = session(&mut report);
    // Ask the daemon first (its graphics and audio belong in those
    // sections), but list the daemon section last.
    let mut daemon_report = Report::default();
    let daemon_status = daemon(&mut daemon_report, global);
    graphics(&mut report, boot, has_display, daemon_status.as_ref().and_then(|s| s.graphics.as_deref()));
    let configured = Config::load(&config_path(global)).map(|c| c.audio.backend).unwrap_or_default();
    audio(&mut report, daemon_status.as_ref(), configured);
    config_and_presets(&mut report, global)?;
    #[cfg(unix)]
    plasma_wallpaper(&mut report);
    report.checks.extend(daemon_report.checks);
    let failed = report.checks.iter().filter(|c| c.level == Level::Fail).count();
    if global.json {
        println!("{}", serde_json::to_string_pretty(&report.checks)?);
    } else {
        let mut section = "";
        for c in &report.checks {
            if c.section != section {
                section = c.section;
                println!("\n{section}");
            }
            println!("  {} {}", c.level.symbol(), c.message);
            if let Some(fix) = &c.fix {
                println!("    \u{2192} {fix}");
            }
        }
        println!();
        let warned = report.checks.iter().filter(|c| c.level == Level::Warn).count();
        match (failed, warned) {
            (0, 0) => println!("Everything looks good."),
            (0, w) => println!("{w} warning(s); Sonolux should work."),
            (f, _) => println!("{f} problem(s) found."),
        }
    }
    if failed > 0 {
        bail!(super::ExitError::new(1, format!("{failed} check(s) failed")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonolux_core::config::Config;

    #[test]
    fn latency_notes_name_what_lags() {
        // The defaults: only the desktop frame rate (30) is worth a note.
        let notes = latency_notes(&Config::default());
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].1.contains("desktop_fps = 30") && notes[0].1.contains("8 ms"), "{notes:?}");

        let cfg = Config::from_toml("[analysis]\nattack = 0.35\n[render]\ndesktop_fps = 60").unwrap();
        let notes = latency_notes(&cfg);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(matches!(notes[0].0, Level::Warn));
        assert!(notes[0].1.contains("about 30 ms"), "{notes:?}");

        // Window-only setups have no desktop visualizer to lag.
        let cfg = Config::from_toml("[render]\ndesktop_fps = 20\n[[instance]]\nname = 'w'\nmode = 'window'")
            .unwrap();
        assert!(latency_notes(&cfg).is_empty());
    }
}
