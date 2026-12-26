//! Which processor draws (`render.gpu`), and what happens when the GPU fails.
//!
//! * **Start-up** ([`boot`]): before any thread exists, decide the mode for
//!   this process (`--gpu`, else `render.gpu`, else what a restart handed
//!   over) and set the OpenGL environment for it
//!   ([`sonolux_core::graphics`]).
//! * **Fall-back:** when the GPU cannot draw (no context, renderer error)
//!   or keeps getting reset, the visualizer restarts itself in place in
//!   software mode ([`crate::app::restart`]), keeping its instances.
//! * **Recovery:** while it is on the CPU only because the GPU failed, a
//!   [`Prober`] checks in a child process (after a back-off, and whenever
//!   `/dev/dri` changes) whether the GPU works again; then the visualizer
//!   restarts on it.
//!
//! `SONOLUX_DEBUG_GPU=DIR` simulates all of this for tests on machines
//! without a GPU ([`debug`]).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sonolux_core::config::{Config, GpuMode};
use sonolux_core::graphics as env;

use crate::app::restart::{self, Handoff};
use crate::cli::{Cli, Command as Cmd};

/// The graphics situation, carried across in-place restarts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GraphicsState {
    /// How this process renders.
    pub active: GpuMode,
    /// What went wrong with the GPU; `None` while all is well. Set while the
    /// visualizer is on the CPU because the GPU failed (and, after a reset,
    /// until the GPU has drawn again).
    pub gpu_problem: Option<String>,
    /// Unix times of recent context losses (guards against restart loops).
    pub losses: Vec<u64>,
    /// Times the GPU was tried again and failed (lengthens the probe back-off).
    pub failed_returns: u32,
    /// This process is trying the GPU again after a failure.
    pub returning: bool,
}

/// Losses within this window count towards [`MAX_LOSSES`]; the GPU has to
/// draw this long before earlier failed returns are forgotten.
pub const LOSS_WINDOW_SECS: u64 = 600;
/// This many losses within [`LOSS_WINDOW_SECS`]: stop retrying the GPU.
pub const MAX_LOSSES: usize = 3;
/// After this many failed returns to the GPU, only a change in `/dev/dri`
/// (a GPU or driver appearing) makes the visualizer try again.
pub const MAX_RETURNS: u32 = 3;

impl GraphicsState {
    /// Remember a context loss now; returns how many happened recently.
    pub fn record_loss(&mut self) -> usize {
        let now = unix_now();
        self.losses.retain(|t| now.saturating_sub(*t) < LOSS_WINDOW_SECS);
        self.losses.push(now);
        self.losses.len()
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What [`boot`] decided for a command that draws.
#[derive(Debug, Clone, Default)]
pub struct Boot {
    /// The mode asked for (`--gpu`, else `render.gpu`).
    pub requested: GpuMode,
    /// The situation this process starts in.
    pub state: GraphicsState,
    /// Instances handed over by an in-place restart.
    pub handoff: Option<Handoff>,
    /// The control socket and its lock, inherited from the previous image
    /// of this process (see [`restart::exec`]).
    pub ipc_fds: Option<restart::IpcFds>,
}

/// The situation a process starts in, from the mode asked for and what a
/// restart handed over.
pub fn decide(requested: GpuMode, handed_over: Option<GraphicsState>) -> GraphicsState {
    // Where there is no software renderer, there is nothing to choose.
    let requested = if env::SOFTWARE_AVAILABLE { requested } else { GpuMode::Auto };
    let mut state = handed_over.unwrap_or_default();
    match requested {
        GpuMode::Software => {
            // Asked for: not a fall-back, nothing to recover from. The loss
            // history stays, so the restart loop guard still holds.
            state.active = GpuMode::Software;
            state.gpu_problem = None;
            state.returning = false;
            state.failed_returns = 0;
        }
        // On the CPU by choice before (no GPU trouble): the user now wants
        // the GPU. A fall-back (with a problem) stays on the CPU until the
        // probe finds the GPU working.
        GpuMode::Auto if state.gpu_problem.is_none() => state.active = GpuMode::Auto,
        GpuMode::Auto => {}
    }
    state
}

/// Set up graphics for this process. Must run in `main` before any thread
/// exists: it changes the environment the OpenGL libraries read.
///
/// Commands that never draw get the default; `probe-graphics` is left
/// alone (its parent prepared its environment).
pub fn boot(cli: &Cli) -> Boot {
    let draws = match &cli.command {
        Cmd::Run(_) | Cmd::Fullscreen(_) | Cmd::Render(_) | Cmd::Doctor => true,
        Cmd::Daemon(args) => !args.headless,
        _ => false,
    };
    if !draws {
        return Boot::default();
    }
    let (handoff, ipc_fds) = restart::take_from_env();
    let requested = cli.global.gpu.unwrap_or_else(|| {
        let path = crate::commands::config_path(&cli.global);
        // A broken file is reported by the command itself.
        Config::load(&path).map(|c| c.render.gpu).unwrap_or_default()
    });
    if requested == GpuMode::Software && !env::SOFTWARE_AVAILABLE {
        tracing::warn!("render.gpu = software has no effect on Windows: drawing on the graphics card");
    }
    let state = decide(requested, handoff.as_ref().map(|h| h.graphics.clone()));
    match state.active {
        GpuMode::Software => {
            if env::use_software_rendering().is_none() && !env::egl_vendor_files().is_empty() {
                tracing::warn!(
                    "Mesa's EGL vendor file was not found: software rendering may be unavailable \
                     (install Mesa: libegl-mesa0 / mesa-libEGL)"
                );
            }
        }
        GpuMode::Auto => env::use_default_rendering(),
    }
    Boot { requested, state, handoff, ipc_fds }
}

/// Whether `renderer` counts as software rendering in a process running in
/// `active` mode. With `SONOLUX_DEBUG_GPU` set the machine's default
/// renderer counts as a GPU, so the fall-back paths can be tested anywhere.
pub fn renderer_is_software(renderer: &str, active: GpuMode) -> bool {
    if debug::enabled() {
        return active == GpuMode::Software;
    }
    env::is_software_renderer(renderer)
}

/// What a probe found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeReport {
    /// `GL_RENDERER`.
    pub renderer: String,
    /// `GL_VERSION`.
    pub version: String,
    /// Whether that renderer runs on the CPU.
    pub software: bool,
}

/// The longest a probe may take (a hung driver must not hang us).
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// How a probe connects.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProbeTarget {
    /// The backend the visualizer uses (`None`: what it would pick).
    pub backend: Option<sonolux_platform::BackendChoice>,
    /// Prefer a config with alpha (desktop layers).
    pub transparent: bool,
    /// Without the display server (as `sonolux render`).
    pub headless: bool,
}

/// Run `sonolux probe-graphics` in a child process with the environment
/// for `mode` (the parent's own environment is not touched). Gives up when
/// `cancel` is set (the child is killed and reaped).
pub fn probe_in_child(
    mode: GpuMode,
    target: ProbeTarget,
    cancel: Option<&AtomicBool>,
) -> Result<ProbeReport, String> {
    let mut cmd = Command::new(restart::self_exe());
    cmd.arg("probe-graphics");
    if let Some(backend) = target.backend {
        cmd.arg("--backend").arg(backend.to_string());
    }
    if target.transparent {
        cmd.arg("--transparent");
    }
    if target.headless {
        cmd.arg("--headless");
    }
    let get = |k: &str| std::env::var(k).ok();
    let changes = match mode {
        GpuMode::Software => env::software_env_changes(get, env::mesa_egl_vendor_file().as_deref()),
        GpuMode::Auto => env::default_env_changes(get),
    };
    for (key, value) in changes {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
    cmd.env_remove("SONOLUX_GPU").env_remove(restart::ENV_VAR);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("cannot run the graphics probe: {e}"))?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        let cancelled = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline && !cancelled => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Ok(None) => {
                // Never leave a child behind (an in-place restart would
                // inherit it as a zombie).
                let _ = child.kill();
                let _ = child.wait();
                return Err(if cancelled {
                    "cancelled".into()
                } else {
                    "the graphics driver did not answer within 20 seconds".into()
                });
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("graphics probe: {e}"));
            }
        }
    }
    let output = child.wait_with_output().map_err(|e| format!("graphics probe: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().last().unwrap_or_default();
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Reply {
        Ok(ProbeReport),
        Err { error: String },
    }
    match serde_json::from_str::<Reply>(line) {
        Ok(Reply::Ok(report)) if output.status.success() => Ok(report),
        Ok(Reply::Err { error }) => Err(error),
        _ => Err(format!("the graphics probe failed ({})", output.status)),
    }
}

/// Seconds to wait before each probe; the last value repeats.
const BACKOFF: [u64; 5] = [30, 60, 120, 300, 600];
/// How often `/dev/dri` is checked for appearing or vanishing GPUs.
const DEVICE_POLL: Duration = Duration::from_secs(5);
/// A device change is probed after this delay (udev sets permissions first).
const DEVICE_SETTLE: Duration = Duration::from_secs(3);

/// Checks in the background whether the GPU works again. Stops when dropped.
#[derive(Debug)]
pub struct Prober {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Prober {
    /// Start probing as `target`; `report` receives each result (and
    /// returns `false` once nobody listens). `failed_returns` lengthens the
    /// back-off; from [`MAX_RETURNS`] on, only device changes trigger a probe.
    pub fn spawn(
        target: ProbeTarget,
        failed_returns: u32,
        report: impl Fn(Result<ProbeReport, String>) -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        // Tests (SONOLUX_DEBUG_GPU) need not wait half a minute.
        let quick = debug::enabled();
        let timed = failed_returns < MAX_RETURNS;
        let delay = move |step: usize| match (timed, quick) {
            (false, _) => Duration::from_secs(365 * 86_400),
            (true, true) => Duration::from_secs(2),
            (true, false) => Duration::from_secs(BACKOFF[step]),
        };
        let thread = std::thread::Builder::new().name("sonolux-gpu-probe".into()).spawn(move || {
            let mut step = (failed_returns as usize * 2).min(BACKOFF.len() - 1);
            let mut devices = device_fingerprint();
            let mut next = Instant::now() + delay(step);
            while !flag.load(Ordering::Relaxed) {
                std::thread::park_timeout(DEVICE_POLL.min(next.saturating_duration_since(Instant::now())));
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                let now_devices = device_fingerprint();
                if now_devices != devices {
                    devices = now_devices;
                    tracing::info!("graphics devices changed; checking the GPU shortly");
                    next = next.min(Instant::now() + DEVICE_SETTLE);
                }
                if Instant::now() < next {
                    continue;
                }
                let result = probe_in_child(GpuMode::Auto, target, Some(&flag));
                if flag.load(Ordering::Relaxed) || !report(result) {
                    break;
                }
                step = (step + 1).min(BACKOFF.len() - 1);
                next = Instant::now() + delay(step);
            }
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for Prober {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            // Quick: a probe in flight is killed within 50 ms.
            let _ = t.join();
        }
    }
}

/// The entries of `/dev/dri` (render nodes and cards).
fn device_fingerprint() -> Vec<PathBuf> {
    let mut names: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    names.sort();
    names
}

/// Test hooks: `SONOLUX_DEBUG_GPU=DIR` pretends the machine's default
/// renderer is a GPU, checks for its return every 2 seconds, and lets a
/// test break it:
///
/// * while `DIR/fail` exists, drawing in `auto` mode fails (as a missing or
///   broken GPU driver would), and so does the probe;
/// * creating `DIR/reset` makes the visualizer act as if the GPU had been
///   reset (the file is removed).
pub mod debug {
    use std::path::PathBuf;

    fn dir() -> Option<PathBuf> {
        std::env::var_os("SONOLUX_DEBUG_GPU").filter(|d| !d.is_empty()).map(PathBuf::from)
    }

    /// The hooks are active.
    pub fn enabled() -> bool {
        dir().is_some()
    }

    /// The simulated GPU is broken.
    pub fn gpu_failing() -> bool {
        dir().is_some_and(|d| d.join("fail").exists())
    }

    /// A simulated reset is due (consumed).
    pub fn take_reset() -> bool {
        dir().is_some_and(|d| std::fs::remove_file(d.join("reset")).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losses_are_counted_within_the_window() {
        let mut s = GraphicsState::default();
        s.losses.push(unix_now() - LOSS_WINDOW_SECS - 5);
        assert_eq!(s.record_loss(), 1);
        assert_eq!(s.record_loss(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn start_up_mode_follows_the_request_and_the_handoff() {
        let fallback = GraphicsState {
            active: GpuMode::Software,
            gpu_problem: Some("broken".into()),
            losses: vec![unix_now()],
            failed_returns: 2,
            returning: false,
        };
        let chosen =
            GraphicsState { active: GpuMode::Software, losses: vec![unix_now()], ..GraphicsState::default() };
        // Fresh start.
        assert_eq!(decide(GpuMode::Auto, None).active, GpuMode::Auto);
        assert_eq!(decide(GpuMode::Software, None).active, GpuMode::Software);
        // A fall-back stays on the CPU until the GPU checks out...
        assert_eq!(decide(GpuMode::Auto, Some(fallback.clone())), fallback);
        // ...but CPU by choice does not stick once auto is asked for again.
        let back = decide(GpuMode::Auto, Some(chosen.clone()));
        assert_eq!(back.active, GpuMode::Auto);
        assert_eq!(back.losses, chosen.losses);
        // Asking for software ends a fall-back but keeps the loss history.
        let sw = decide(GpuMode::Software, Some(fallback.clone()));
        assert_eq!((sw.active, sw.gpu_problem.as_deref(), sw.failed_returns), (GpuMode::Software, None, 0));
        assert_eq!(sw.losses, fallback.losses);
        // A restart back to the GPU (returning) keeps its problem until it draws.
        let returning = GraphicsState { active: GpuMode::Auto, returning: true, ..fallback };
        assert_eq!(decide(GpuMode::Auto, Some(returning.clone())), returning);
    }

    #[test]
    fn state_round_trips() {
        let s = GraphicsState {
            active: GpuMode::Software,
            gpu_problem: Some("x".into()),
            losses: vec![1, 2],
            failed_returns: 1,
            returning: false,
        };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<GraphicsState>(&json).unwrap(), s);
    }
}
