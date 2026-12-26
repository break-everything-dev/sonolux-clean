//! The visualizer with real surfaces: an [`AppHandler`] that renders.
//!
//! The [`AppState`] decides what each instance shows; this module owns one
//! [`Renderer`] per surface and reconciles it with its instance on every
//! draw (preset, parameters, palette, settings) by comparing change counters.
//! Audio is analysed at most once per frame interval and shared by every
//! surface.
//!
//! It also watches the graphics: a GPU that cannot draw makes the process
//! restart itself in software mode, a lost context (GPU reset) makes it
//! restart on a clean driver, and a GPU that works again brings it back
//! (see [`crate::graphics`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use sonolux_core::config::{BackgroundFit, Config, GpuMode, HiDpi, InstanceConfig, Mode, RenderConfig};
use sonolux_core::graphics::SOFTWARE_AVAILABLE;
use sonolux_core::ipc::{ErrorKind, GraphicsStatus, Request, Response};
use sonolux_core::output::OutputInfo;
use sonolux_core::palette::Rgb;
use sonolux_core::preset::{ParamValue, PresetLibrary};
use sonolux_platform::{
    detect_environment, list_outputs, AppHandler, BackendChoice, BufferScale, DrawResult, Key,
    PlatformOptions, PlatformProxy, Size, SurfaceContext, SurfaceId, SurfaceSpec,
};
use sonolux_render::{ErrorThrottle, FrameInfo, PaletteSelector, RenderSettings, Renderer, Transition};

use super::audio::AudioInput;
use super::events::EventBus;
use super::instance::{Serials, TransitionKind};
use super::ipc_server::error;
use super::restart::Handoff;
use super::state::{load_library, AppState, Host, HostError, KeyAction, StateOptions};
use super::{
    handle_event, palette_selector, signals, user_preset_dirs, watch, AppEvent, Ended, EventSink,
    LaunchOptions,
};
use crate::accent;
use crate::background;
use crate::commands::{ExitError, EXIT_NO_GRAPHICS};
use crate::graphics::{self, GraphicsState, ProbeTarget, Prober, LOSS_WINDOW_SECS, MAX_LOSSES};

mod stream_render;
mod streams;

pub use stream_render::Done as StreamDone;

/// The windowing side of [`AppState`]: creates and destroys surfaces.
#[derive(Debug, Default)]
struct PlatformHost {
    proxy: Option<PlatformProxy<AppEvent>>,
    outputs: Vec<OutputInfo>,
    /// Surfaces per instance, with the output each one is on.
    surfaces: HashMap<String, Vec<(SurfaceId, Option<String>)>>,
    window_size: Option<(u32, u32)>,
    /// The `[render]` settings the event loop was started with.
    started_render: Option<RenderConfig>,
}

impl PlatformHost {
    fn create(&mut self, spec: SurfaceSpec) -> Result<(SurfaceId, Option<String>), HostError> {
        let proxy =
            self.proxy.as_ref().ok_or_else(|| HostError::unsupported("the event loop is not running"))?;
        let output = spec.output.clone();
        let instance = spec.instance.clone();
        let id = proxy.create_surface(spec).map_err(|e| HostError::unsupported(e.to_string()))?;
        self.surfaces.entry(instance).or_default().push((id, output.clone()));
        Ok((id, output))
    }

    /// Create surfaces for outputs that appeared after the instance started.
    fn add_missing_surfaces(&mut self, cfg: &InstanceConfig) -> Vec<String> {
        let have: Vec<Option<String>> = self
            .surfaces
            .get(&cfg.name)
            .map(|v| v.iter().map(|(_, o)| o.clone()).collect())
            .unwrap_or_default();
        let specs = SurfaceSpec::for_instance(cfg, &self.outputs);
        for spec in specs.into_iter().filter(|s| !have.contains(&s.output)) {
            if let Err(e) = self.create(spec) {
                tracing::warn!("instance {:?}: {}", cfg.name, e.message);
            }
        }
        self.output_names(&cfg.name)
    }

    fn output_names(&self, instance: &str) -> Vec<String> {
        self.surfaces
            .get(instance)
            .map(|v| v.iter().map(|(_, o)| o.clone().unwrap_or_else(|| "default".into())).collect())
            .unwrap_or_default()
    }

    fn instance_of(&self, id: SurfaceId) -> Option<&str> {
        self.surfaces.iter().find(|(_, v)| v.iter().any(|(s, _)| *s == id)).map(|(name, _)| name.as_str())
    }

    fn is_first_surface(&self, instance: &str, id: SurfaceId) -> bool {
        self.surfaces.get(instance).and_then(|v| v.first()).is_some_and(|(s, _)| *s == id)
    }
}

impl Host for PlatformHost {
    fn outputs(&mut self) -> Result<Vec<OutputInfo>, HostError> {
        Ok(self.outputs.clone())
    }

    fn open(&mut self, cfg: &InstanceConfig) -> Result<Vec<String>, HostError> {
        // Streams have no surfaces: the glue renders them (see `streams`).
        if cfg.mode == Mode::Stream {
            return Ok(vec!["pipewire".into()]);
        }
        let mut specs = SurfaceSpec::for_instance(cfg, &self.outputs);
        if specs.is_empty() {
            let names: Vec<&str> = self.outputs.iter().map(|o| o.name.as_str()).collect();
            return Err(HostError {
                kind: ErrorKind::NotFound,
                message: format!("no output matches {:?} (outputs: {})", cfg.output, names.join(", ")),
            });
        }
        if let Some(size) = self.window_size {
            for s in &mut specs {
                s.window_size = size;
            }
        }
        for spec in specs {
            self.create(spec)?;
        }
        Ok(self.output_names(&cfg.name))
    }

    fn close(&mut self, name: &str) {
        let Some(list) = self.surfaces.remove(name) else { return };
        if let Some(proxy) = &self.proxy {
            for (id, _) in list {
                let _ = proxy.destroy_surface(id);
            }
        }
    }

    fn quit(&mut self) {
        if let Some(proxy) = &self.proxy {
            let _ = proxy.quit();
        }
    }

    fn restart_needed(&self, _old: &RenderConfig, new: &RenderConfig) -> Vec<String> {
        // The platform's frame pacing, vsync, idle polling and X11
        // full-screen watcher are set up once, from the config the event
        // loop started with.
        let Some(started) = &self.started_render else { return Vec::new() };
        let mut keys = Vec::new();
        if new.fps != started.fps {
            keys.push("render.fps".to_owned());
        }
        if new.desktop_fps != started.desktop_fps {
            keys.push("render.desktop_fps".to_owned());
        }
        if new.vsync != started.vsync {
            keys.push("render.vsync".to_owned());
        }
        if new.hidpi != started.hidpi {
            keys.push("render.hidpi".to_owned());
        }
        if new.idle_poll_hz != started.idle_poll_hz {
            keys.push("render.idle_poll_hz".to_owned());
        }
        // Turning it off applies at once; turning it on needs the watcher.
        if new.pause_on_fullscreen_app && !started.pause_on_fullscreen_app {
            keys.push("render.pause_on_fullscreen_app".to_owned());
        }
        keys
    }
}

/// Per-surface rendering state.
struct Surface {
    instance: String,
    renderer: Renderer,
    /// Its OpenGL context draws on the CPU.
    software: bool,
    size: Size,
    transparent: bool,
    fullscreen: bool,
    mode: Mode,
    shown: Shown,
    last_draw: Option<Instant>,
    /// Rate limit for render errors that repeat every frame.
    render_errors: ErrorThrottle,
}

/// What a renderer shows of its instance: the serials and the picture it
/// has applied (see [`reconcile_renderer`]).
#[derive(Debug, Default)]
struct Shown {
    applied: Serials,
    library_serial: u64,
    config_serial: u64,
    /// Background picture source shown: (source, its [`BgEntry::serial`]).
    background: Option<(String, u64)>,
    background_fit: BackgroundFit,
    /// A picture is really under the visuals (not one that failed to load).
    picture: bool,
}

impl Shown {
    /// For a renderer created with the current library and settings.
    fn new(state: &AppState) -> Self {
        Self {
            library_serial: state.library_serial(),
            config_serial: state.config_serial(),
            ..Self::default()
        }
    }
}

/// What [`reconcile_renderer`] leaves for the glue to do.
#[derive(Debug, Default)]
struct Reconciled {
    /// (preset that failed to load, why, preset still shown).
    failure: Option<(String, String, String)>,
    /// A background picture to start reading.
    read: Option<String>,
    /// The picture under the visuals changed.
    picture_changed: bool,
}

/// What reconciliation changes on a renderer: a [`Renderer`] on this thread
/// (windows), or operations for the stream thread (see `streams`).
trait Target {
    fn set_library(&mut self, library: Arc<PresetLibrary>);
    fn set_settings(&mut self, settings: RenderSettings);
    /// The result now (`Some`), or later (`None`: the stream thread reports it).
    fn set_preset(&mut self, id: &str, transition: Transition, serial: u64) -> Option<Result<(), String>>;
    fn current_preset(&self) -> &str;
    fn set_param(&mut self, name: &str, value: ParamValue);
    fn set_palette(&mut self, selector: PaletteSelector);
    fn set_background(&mut self, picture: Option<&Arc<background::Loaded>>, fit: BackgroundFit);
    fn set_background_fit(&mut self, fit: BackgroundFit);
    fn show_osd(&mut self, title: &str, subtitle: &str, secs: f32);
}

impl Target for Renderer {
    fn set_library(&mut self, library: Arc<PresetLibrary>) {
        Renderer::set_library(self, library);
    }
    fn set_settings(&mut self, settings: RenderSettings) {
        Renderer::set_settings(self, settings);
    }
    fn set_preset(&mut self, id: &str, transition: Transition, _serial: u64) -> Option<Result<(), String>> {
        Some(Renderer::set_preset(self, id, transition).map_err(|e| e.to_string()))
    }
    fn current_preset(&self) -> &str {
        Renderer::current_preset(self)
    }
    fn set_param(&mut self, name: &str, value: ParamValue) {
        if let Err(e) = Renderer::set_param(self, name, value) {
            tracing::debug!("{e}");
        }
    }
    fn set_palette(&mut self, selector: PaletteSelector) {
        Renderer::set_palette(self, selector);
    }
    fn set_background(&mut self, picture: Option<&Arc<background::Loaded>>, fit: BackgroundFit) {
        if let Err(e) = Renderer::set_background(self, picture.map(|p| &p.image), fit) {
            tracing::warn!("cannot show the background picture: {e}");
        }
    }
    fn set_background_fit(&mut self, fit: BackgroundFit) {
        Renderer::set_background_fit(self, fit);
    }
    fn show_osd(&mut self, title: &str, subtitle: &str, secs: f32) {
        Renderer::show_osd(self, title, subtitle, Duration::from_secs_f32(secs));
    }
}

/// The background picture `name` wants (`None`: none).
fn wanted_background(state: &AppState, name: &str) -> Option<(String, BackgroundFit)> {
    let inst = state.instance(name)?;
    let source = inst.cfg.background_image.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    Some((source.to_owned(), inst.cfg.background_fit))
}

/// Bring renderer `r` up to date with `instance`: library, settings,
/// preset, parameters, palette, background picture and, with `osd`, the
/// on-screen message. A local renderer's GL context must be current.
fn reconcile_renderer(
    state: &AppState,
    backgrounds: &HashMap<String, BgEntry>,
    applied_presets: &mut HashMap<String, (u64, Option<String>)>,
    instance: &str,
    osd: bool,
    shown: &mut Shown,
    r: &mut dyn Target,
) -> Reconciled {
    let mut out = Reconciled::default();
    let Some(inst) = state.instance(instance) else { return out };
    let serials = inst.serials();
    if shown.library_serial != state.library_serial() {
        shown.library_serial = state.library_serial();
        r.set_library(state.library().clone());
    }
    if shown.config_serial != state.config_serial() {
        shown.config_serial = state.config_serial();
        r.set_settings(settings_for(state.config(), inst.palette(), state.accent()));
    }
    if shown.applied.preset != serials.preset {
        shown.applied.preset = serials.preset;
        shown.applied.params = 0;
        let preset = inst.preset();
        // After a fall-back the renderer already shows this preset.
        let already = inst.reverted_serial() == Some(serials.preset) && r.current_preset() == preset;
        if !preset.is_empty() && !already {
            if let Some(result) = r.set_preset(preset, render_transition(inst.transition), serials.preset) {
                let error = result.err();
                if let Some(e) = &error {
                    out.failure = Some((preset.to_owned(), e.clone(), r.current_preset().to_owned()));
                }
                applied_presets.insert(instance.to_owned(), (serials.preset, error));
            }
        }
    }
    if shown.applied.params != serials.params {
        shown.applied.params = serials.params;
        for (name, value) in inst.param_overrides() {
            r.set_param(name, value.clone());
        }
    }
    if shown.applied.palette != serials.palette {
        shown.applied.palette = serials.palette;
        r.set_palette(palette_selector(inst.palette(), state.accent()));
    }
    let picture = (shown.background.clone(), shown.background_fit);
    out.read = apply_background_to(state, backgrounds, instance, shown, r);
    out.picture_changed = picture != (shown.background.clone(), shown.background_fit);
    if shown.applied.osd != serials.osd {
        shown.applied.osd = serials.osd;
        // Desktop overlays stay clean: messages only on windows.
        if osd && serials.osd > 0 {
            let message = inst.osd();
            r.show_osd(&message.title, &message.subtitle, message.secs);
        }
    }
    out
}

/// Give renderer `r` the background picture `instance` wants once it is
/// decoded; returns the picture to start reading when nobody has yet. A
/// local renderer's GL context must be current.
fn apply_background_to(
    state: &AppState,
    backgrounds: &HashMap<String, BgEntry>,
    instance: &str,
    shown: &mut Shown,
    r: &mut dyn Target,
) -> Option<String> {
    let Some((source, fit)) = wanted_background(state, instance) else {
        if shown.background.take().is_some() {
            r.set_background(None, shown.background_fit);
        }
        shown.picture = false;
        return None;
    };
    let Some(entry) = backgrounds.get(&source) else { return Some(source) };
    let current = shown.background.as_ref().is_some_and(|(s, n)| *s == source && *n == entry.serial);
    if !current {
        let picture = match &entry.state {
            // The previous picture (if any) stays until the new one is ready.
            BgState::Loading => None,
            BgState::Ready(loaded) => Some(Some(loaded)),
            BgState::Failed(_) => Some(None),
        };
        if let Some(picture) = picture {
            r.set_background(picture, fit);
            shown.background = Some((source, entry.serial));
            shown.background_fit = fit;
            shown.picture = picture.is_some();
        }
    }
    if shown.background_fit != fit {
        r.set_background_fit(fit);
        shown.background_fit = fit;
    }
    None
}

/// How often background image sources are checked for a new file (an
/// edited image, or another desktop wallpaper).
const BACKGROUND_CHECK: Duration = Duration::from_secs(10);

/// A file and its modification time when it was read.
type FileStamp = (PathBuf, Option<std::time::SystemTime>);

/// A background image source, decoded once for every surface that shows it.
struct BgEntry {
    state: BgState,
    /// Changes whenever `state` does (surfaces compare it).
    serial: u64,
    /// A helper thread is reading or checking it.
    busy: bool,
    last_check: Instant,
}

enum BgState {
    Loading,
    Ready(Arc<background::Loaded>),
    Failed(String),
}

/// The application handler.
struct Glue {
    state: AppState,
    host: PlatformHost,
    surfaces: HashMap<SurfaceId, Surface>,
    audio: AudioInput,
    relay: Arc<signals::Relay>,
    opts: LaunchOptions,
    watcher: Option<watch::Watcher>,
    accent: Option<accent::Watcher>,
    epoch: Instant,
    last_analysis: Option<Instant>,
    min_analysis_interval: f32,
    audio_config_serial: u64,
    sensitivity_serial: u64,
    /// Why the requested instance could not start or show (`sonolux run`).
    start_error: Rc<RefCell<Option<anyhow::Error>>>,
    /// Set when the loop should end with an in-place restart.
    ended: Rc<RefCell<Option<Handoff>>>,
    /// Graphics mode and GPU trouble.
    gfx: Gfx,
    /// Surfaces whose GL setup failed: their closing does not end their
    /// instance (it stays, showing its problem in `status`).
    failed_surfaces: HashSet<SurfaceId>,
    /// `set` requests waiting until the renderers tried the new preset.
    pending: Vec<PendingSwitch>,
    /// Per instance: the last preset serial a renderer applied, and the
    /// error if loading that preset failed.
    applied_presets: HashMap<String, (u64, Option<String>)>,
    /// Background images by source (as configured).
    backgrounds: HashMap<String, BgEntry>,
    background_serial: u64,
    /// Stream instances and their PipeWire connection.
    streams: streams::Streams,
}

/// The graphics side of the visualizer: which mode it runs in, what the
/// driver reports, and the GPU's trouble so far.
#[derive(Debug, Default)]
struct Gfx {
    /// `render.gpu` (or `--gpu`) as currently configured.
    requested: GpuMode,
    /// Mode of this process and GPU history (kept across restarts).
    state: GraphicsState,
    /// `GL_RENDERER` of the first surface.
    renderer: Option<String>,
    /// A surface got a working renderer in this process.
    drawn: bool,
    /// Nothing can draw, not even in software mode.
    fatal: Option<String>,
    /// Background check for a GPU that works again.
    prober: Option<Prober>,
    /// An in-place restart is on its way.
    restarting: bool,
    /// Last housekeeping pass.
    last_check: Option<Instant>,
    /// Since when the GPU has been drawing (failed returns are forgotten
    /// once it has kept going for a while).
    gpu_since: Option<Instant>,
    /// The platform backend in use (probes connect the same way).
    backend: Option<BackendChoice>,
}

impl Gfx {
    /// Whether this process renders on the CPU.
    fn software(&self) -> bool {
        self.state.active == GpuMode::Software
            || self.renderer.as_deref().is_some_and(|r| graphics::renderer_is_software(r, self.state.active))
    }

    fn status(&self) -> GraphicsStatus {
        let software = self.software();
        let problem = match (&self.fatal, &self.state.gpu_problem) {
            (Some(fatal), _) => Some(format!("cannot draw: {fatal}")),
            (None, Some(gpu)) if software => {
                Some(format!("the GPU failed ({gpu}); drawing on the CPU until it works again"))
            }
            (None, Some(gpu)) => Some(format!("recovering from a GPU problem ({gpu})")),
            (None, None) => None,
        };
        GraphicsStatus {
            requested: self.requested,
            active: self.state.active,
            renderer: self.renderer.clone(),
            software,
            problem,
        }
    }
}

/// How long a `set` reply waits for a renderer to try the new preset (it
/// may be hidden and not drawing); after that the switch is reported as done.
const SWITCH_REPLY_TIMEOUT: Duration = Duration::from_secs(3);

/// A `set` request whose reply waits for the renderers: a preset that fails
/// to compile must be reported to the user, not swallowed.
struct PendingSwitch {
    reply: std::sync::mpsc::Sender<Response>,
    preset: String,
    /// (instance, preset serial to wait for).
    waits: Vec<(String, u64)>,
    deadline: Instant,
}

/// Log a render failure once, then at most once a minute with a repeat
/// count (a persistent failure would otherwise log every frame).
fn log_render_result(
    name: &str,
    errors: &mut ErrorThrottle,
    result: Result<(), sonolux_render::RenderError>,
    now: Instant,
) {
    match result {
        Ok(()) => {
            let missed = errors.success();
            if missed > 0 {
                tracing::info!("{name:?}: rendering recovered ({missed} more failures not logged)");
            }
        }
        Err(e) => match errors.report(&e, now) {
            Some(0) => tracing::warn!("{name:?}: {e}"),
            Some(n) => tracing::warn!("{name:?}: {e} (failed {n} more times since the last report)"),
            None => {}
        },
    }
}

fn settings_for(config: &Config, palette: &str, accent: Option<Rgb>) -> RenderSettings {
    let mut s = RenderSettings::from_config(config);
    s.palette = palette_selector(palette, accent);
    s
}

fn render_transition(t: TransitionKind) -> Transition {
    match t {
        TransitionKind::Cut => Transition::Cut,
        TransitionKind::Crossfade(_) => Transition::Crossfade(t.duration()),
    }
}

impl Glue {
    /// Analyse audio if enough time has passed; returns whether anything needs frames.
    fn analyse(&mut self, now: Instant) -> bool {
        let dt = self.last_analysis.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
        if self.last_analysis.is_some() && dt < self.min_analysis_interval {
            return true;
        }
        self.last_analysis = Some(now);
        self.sync_config();
        self.audio.set_active(self.state.needs_audio());
        let frame = self.audio.update(dt);
        let active = self.state.tick(frame, dt, now);
        if self.state.audio != *self.audio.report() {
            self.state.audio = self.audio.report().clone();
        }
        active
    }

    /// Watch the desktop accent colour once something uses it.
    fn ensure_accent_watcher(&mut self) {
        if self.accent.is_some() || !self.state.uses_accent() {
            return;
        }
        let Some(proxy) = self.host.proxy.clone() else { return };
        match accent::Watcher::spawn(move |rgb| proxy.send_event(AppEvent::AccentChanged(rgb)).is_ok()) {
            Ok(w) => self.accent = Some(w),
            Err(e) => tracing::warn!("cannot watch the desktop accent colour: {e}"),
        }
    }

    fn sync_config(&mut self) {
        if self.state.config_serial() != self.audio_config_serial {
            self.audio_config_serial = self.state.config_serial();
            // `reload` re-reads the accent colour too.
            if let Some(w) = &self.accent {
                w.refresh();
            }
            self.audio.apply_config(self.state.config());
            let r = &self.state.config().render;
            self.min_analysis_interval = 0.5 / r.fps.max(r.desktop_fps).max(1) as f32;
        }
        let (sensitivity, serial) = self.state.sensitivity();
        if serial != self.sensitivity_serial {
            self.sensitivity_serial = serial;
            self.audio.set_sensitivity(sensitivity);
        }
    }

    /// Bring a surface's renderer in line with its instance.
    fn reconcile(&mut self, id: SurfaceId) {
        let Some(surface) = self.surfaces.get_mut(&id) else { return };
        let instance = surface.instance.clone();
        let out = reconcile_renderer(
            &self.state,
            &self.backgrounds,
            &mut self.applied_presets,
            &instance,
            !surface.transparent,
            &mut surface.shown,
            &mut surface.renderer,
        );
        self.reconciled(&instance, out);
    }

    /// Act on what [`reconcile_renderer`] found.
    fn reconciled(&mut self, instance: &str, out: Reconciled) {
        if let Some(source) = out.read {
            self.read_background(&source, None);
        }
        // Each preset change is tried once per renderer, so this cannot spam.
        if let Some((preset, message, showing)) = out.failure {
            self.state.preset_failed(instance, &preset, &message, &showing);
        }
    }

    /// Handle a `set` request: switch, then answer once every renderer of the
    /// targeted instances tried the preset (or after a timeout).
    fn set_preset_request(&mut self, request: Request, reply: std::sync::mpsc::Sender<Response>) {
        let Request::SetPreset { instance, preset } = &request else { return };
        let (instance, preset) = (instance.clone(), preset.clone());
        let response = self.state.handle(request, &mut self.host);
        if response != Response::Ok {
            let _ = reply.send(response);
            return;
        }
        let rendered: Vec<&str> = self.surfaces.values().map(|s| s.instance.as_str()).collect();
        let waits: Vec<(String, u64)> = self
            .state
            .instances()
            .filter(|i| instance.as_deref().is_none_or(|n| i.name() == n))
            .filter(|i| rendered.contains(&i.name()))
            .map(|i| (i.name().to_owned(), i.serials().preset))
            .collect();
        if waits.is_empty() {
            let _ = reply.send(Response::Ok);
            return;
        }
        self.pending.push(PendingSwitch {
            reply,
            preset,
            waits,
            deadline: Instant::now() + SWITCH_REPLY_TIMEOUT,
        });
    }

    /// Answer the `set` requests whose renderers have tried the new preset.
    fn resolve_pending(&mut self, now: Instant) {
        if self.pending.is_empty() {
            return;
        }
        let state = &self.state;
        let applied = &self.applied_presets;
        self.pending.retain(|p| {
            let done = p.waits.iter().all(|(name, serial)| {
                state.instance(name).is_none() || applied.get(name).is_some_and(|(s, _)| s >= serial)
            });
            if !done && now < p.deadline {
                return true;
            }
            let errors: Vec<String> = p
                .waits
                .iter()
                .filter_map(|(name, serial)| match applied.get(name) {
                    Some((s, Some(e))) if s == serial => Some(e.clone()),
                    _ => None,
                })
                .collect();
            let response = match errors.first() {
                None => Response::Ok,
                Some(e) => {
                    let showing: Vec<String> = p
                        .waits
                        .iter()
                        .filter_map(|(n, _)| state.instance(n))
                        .map(|i| {
                            format!(
                                "{} keeps {}",
                                i.name(),
                                if i.preset().is_empty() { "nothing" } else { i.preset() }
                            )
                        })
                        .collect();
                    error(
                        ErrorKind::InvalidArgument,
                        format!("preset {:?} could not be loaded ({}): {e}", p.preset, showing.join(", ")),
                    )
                }
            };
            let _ = p.reply.send(response);
            false
        });
    }

    fn start_instances(&mut self) {
        let handoff = self.opts.graphics.handoff.take();
        if let Some(Handoff { instances: Some(instances), stopped_by_user, .. }) = handoff {
            self.state.restore(&instances, &stopped_by_user, &mut self.host);
            if !self.state.is_daemon() && self.state.instances().next().is_none() {
                self.host.quit();
            }
        } else if let Some(inst) = self.opts.instance.clone() {
            if let Err(e) = self.state.start(inst, &mut self.host) {
                *self.start_error.borrow_mut() = Some(anyhow!(e.message));
                self.host.quit();
            }
        } else if self.opts.daemon && self.opts.no_instances {
            self.state.hold_configured();
        } else if self.opts.daemon {
            self.state.start_configured(&mut self.host);
        }
    }

    // ----- graphics -------------------------------------------------------------

    fn publish_graphics(&mut self) {
        self.state.graphics = Some(self.gfx.status());
    }

    /// A surface of `instance` got a working renderer on `renderer`.
    fn note_renderer(&mut self, instance: &str, renderer: String, software: bool) {
        if let Some(inst) = self.state.instance_mut(instance) {
            inst.problem = None;
        }
        self.gfx.drawn = true;
        self.gfx.fatal = None;
        if self.gfx.renderer.as_deref() != Some(renderer.as_str()) {
            let how = if software { "software rendering" } else { "the GPU" };
            tracing::info!("drawing with {renderer} ({how}, render.gpu = {})", self.gfx.requested);
            self.gfx.renderer = Some(renderer);
        }
        if !software {
            self.gfx.gpu_since.get_or_insert_with(Instant::now);
        }
        let state = &mut self.gfx.state;
        if state.gpu_problem.is_some() && !software {
            // `failed_returns` stays until the GPU has kept drawing for a
            // while (see `housekeeping`): a GPU that resets every few
            // minutes must not be trusted again at once.
            tracing::info!("the GPU works again");
            state.gpu_problem = None;
        } else if state.returning && software {
            // Tried the GPU again, but the driver still only renders on the CPU.
            state.failed_returns += 1;
        }
        state.returning = false;
        self.update_prober();
        self.publish_graphics();
    }

    /// End the loop and start again in place with `graphics` (and the
    /// instances as they are now).
    fn restart(&mut self, graphics: GraphicsState, why: &str) {
        // A quit (signal, `sonolux quit`) wins over a restart.
        if self.gfx.restarting || self.state.quit_requested() {
            return;
        }
        self.gfx.restarting = true;
        tracing::warn!("{why}");
        let (instances, stopped_by_user) = self.state.snapshot();
        *self.ended.borrow_mut() = Some(Handoff { graphics, instances: Some(instances), stopped_by_user });
        self.gfx.prober = None;
        self.host.quit();
    }

    /// A surface of `instance` cannot draw: `error` says why.
    fn graphics_failed(&mut self, instance: Option<String>, error: &str) {
        let error = error.strip_prefix("OpenGL: ").unwrap_or(error).to_owned();
        tracing::error!("{}: cannot draw: {error}", instance.as_deref().unwrap_or("visualizer"));
        if let Some(inst) = instance.as_deref().and_then(|n| self.state.instance_mut(n)) {
            inst.problem = Some(error.clone());
        }
        if self.gfx.state.active == GpuMode::Auto && !self.gfx.drawn && SOFTWARE_AVAILABLE {
            // The GPU path does not work at all: draw on the CPU instead.
            let mut next = self.gfx.state.clone();
            next.active = GpuMode::Software;
            if next.returning {
                next.failed_returns += 1;
            }
            next.returning = false;
            next.gpu_problem = Some(error);
            self.restart(next, "the GPU cannot draw; switching to software rendering");
            return;
        }
        // Other surfaces may still draw (another monitor): then this is that
        // surface's problem, not the visualizer's.
        let drawing = !self.surfaces.is_empty();
        if (self.gfx.state.active == GpuMode::Software || !SOFTWARE_AVAILABLE) && !drawing {
            // Nothing left to fall back to.
            self.gfx.fatal = Some(error.clone());
        }
        if !self.state.is_daemon() && !drawing {
            self.fail_run(&error);
        }
        self.update_prober();
        self.publish_graphics();
    }

    /// `sonolux run` cannot show anything: quit with exit status 7.
    fn fail_run(&mut self, error: &str) {
        if self.gfx.restarting || self.start_error.borrow().is_some() {
            return;
        }
        *self.start_error.borrow_mut() =
            Some(ExitError::new(EXIT_NO_GRAPHICS, format!("cannot show the visualizer: {error}")).into());
        self.host.quit();
    }

    /// A surface's context was lost (GPU reset): start again on a clean
    /// driver, or on the CPU when the GPU keeps failing.
    fn context_lost(&mut self, reason: &str) {
        let count = self.gfx.state.record_loss();
        let mut next = self.gfx.state.clone();
        if (next.active == GpuMode::Software || !SOFTWARE_AVAILABLE) && count >= MAX_LOSSES {
            let fatal = format!("the graphics context was lost {count} times in 10 minutes ({reason})");
            tracing::error!("{fatal}; giving up");
            if !self.state.is_daemon() {
                self.fail_run(&fatal);
            }
            self.gfx.fatal = Some(fatal);
            self.publish_graphics();
            return;
        }
        if next.active == GpuMode::Auto && count >= MAX_LOSSES {
            next.active = GpuMode::Software;
            next.returning = false;
            // Wait longer before trusting this GPU again.
            next.failed_returns += 1;
            next.gpu_problem = Some(format!("the GPU was reset {count} times in 10 minutes ({reason})"));
            self.restart(next, "the GPU keeps failing; switching to software rendering");
        } else {
            if next.active == GpuMode::Auto {
                next.gpu_problem = Some(reason.to_owned());
                next.returning = true;
            }
            self.restart(next, &format!("{reason}; restarting to recover"));
        }
    }

    /// Follow a changed `render.gpu` (config reload).
    fn check_gpu_setting(&mut self) {
        let wanted = self.state.config().render.gpu;
        if wanted == self.gfx.requested || self.gfx.restarting || !SOFTWARE_AVAILABLE {
            return;
        }
        self.gfx.requested = wanted;
        match (wanted, self.gfx.state.active) {
            (GpuMode::Software, GpuMode::Software) => {
                // Already on the CPU after a fall-back; now by choice.
                tracing::info!("render.gpu = software: staying on the CPU");
                self.gfx.state = GraphicsState { active: GpuMode::Software, ..GraphicsState::default() };
                self.update_prober();
                self.publish_graphics();
            }
            (GpuMode::Software, GpuMode::Auto) => self.restart(
                GraphicsState { active: GpuMode::Software, ..GraphicsState::default() },
                "render.gpu = software: switching to software rendering",
            ),
            (GpuMode::Auto, _) => self.restart(
                GraphicsState { active: GpuMode::Auto, ..GraphicsState::default() },
                "render.gpu = auto: switching to the GPU",
            ),
        }
    }

    /// Probe in the background while the visualizer is on the CPU only
    /// because the GPU failed.
    fn update_prober(&mut self) {
        let want = self.gfx.requested == GpuMode::Auto
            && self.gfx.state.gpu_problem.is_some()
            && self.gfx.software()
            && !self.gfx.restarting;
        if !want {
            self.gfx.prober = None;
            return;
        }
        if self.gfx.prober.is_some() {
            return;
        }
        let Some(proxy) = self.host.proxy.clone() else { return };
        let target = ProbeTarget {
            backend: self.gfx.backend,
            transparent: self.state.instances().any(|i| i.cfg.mode == Mode::Desktop),
            headless: false,
        };
        let report = move |r| proxy.send_event(AppEvent::GpuProbe(r)).is_ok();
        match Prober::spawn(target, self.gfx.state.failed_returns, report) {
            Ok(p) => self.gfx.prober = Some(p),
            Err(e) => tracing::warn!("cannot watch for the GPU to come back: {e}"),
        }
    }

    fn probe_result(&mut self, result: Result<graphics::ProbeReport, String>) {
        match result {
            Ok(report) if !report.software && self.gfx.prober.is_some() => {
                let mut next = self.gfx.state.clone();
                next.active = GpuMode::Auto;
                next.returning = true;
                self.restart(
                    next,
                    &format!("the GPU works again ({}); switching back to it", report.renderer),
                );
            }
            Ok(report) => tracing::debug!("GPU check: still only {}", report.renderer),
            Err(e) => tracing::debug!("GPU check: {e}"),
        }
    }

    /// About once a second: forget failed returns once the GPU has kept
    /// drawing for a while, and look at the test hooks (`SONOLUX_DEBUG_GPU`).
    fn housekeeping(&mut self, now: Instant) {
        self.state.usage.tick(now);
        if self.gfx.last_check.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
            return;
        }
        self.gfx.last_check = Some(now);
        let steady = Duration::from_secs(LOSS_WINDOW_SECS);
        if self.gfx.state.failed_returns > 0
            && self.gfx.gpu_since.is_some_and(|t| now.saturating_duration_since(t) >= steady)
        {
            self.gfx.state.failed_returns = 0;
        }
        if graphics::debug::enabled() && !self.gfx.restarting && graphics::debug::take_reset() {
            self.context_lost("simulated GPU reset (SONOLUX_DEBUG_GPU)");
        }
        self.check_backgrounds(now);
    }

    fn wake(&self) {
        if let Some(p) = &self.host.proxy {
            let _ = p.wake();
        }
    }

    /// Give surface `id` the background picture its instance wants, once it
    /// is decoded (reading it starts here). The GL context must be current.
    fn apply_background(&mut self, id: SurfaceId) {
        let Some(surface) = self.surfaces.get_mut(&id) else { return };
        let instance = surface.instance.clone();
        let read = apply_background_to(
            &self.state,
            &self.backgrounds,
            &instance,
            &mut surface.shown,
            &mut surface.renderer,
        );
        if let Some(source) = read {
            self.read_background(&source, None);
        }
    }

    /// Read `source` on a helper thread; with `known`, only if its file
    /// changed since it was read.
    fn read_background(&mut self, source: &str, known: Option<FileStamp>) {
        let Some(proxy) = self.host.proxy.clone() else { return };
        let now = Instant::now();
        let entry = self.backgrounds.entry(source.to_owned()).or_insert_with(|| BgEntry {
            state: BgState::Loading,
            serial: 0,
            busy: false,
            last_check: now,
        });
        if entry.busy {
            return;
        }
        entry.busy = true;
        entry.last_check = now;
        let source = source.to_owned();
        let spawned = std::thread::Builder::new().name("sonolux-image".into()).spawn(move || {
            if let Some((path, modified)) = known {
                let same = background::resolve(&source).ok().is_some_and(|p| {
                    p == path && std::fs::metadata(&p).and_then(|m| m.modified()).ok() == modified
                });
                if same {
                    let _ = proxy.send_event(AppEvent::BackgroundUnchanged(source));
                    return;
                }
            }
            let result = background::load(&source).map(Arc::new);
            let _ = proxy.send_event(AppEvent::BackgroundLoaded(source, result));
        });
        if let Err(e) = spawned {
            tracing::warn!("cannot read the background image: {e}");
            entry.busy = false;
        }
    }

    /// A helper thread finished reading `source`.
    fn background_loaded(&mut self, source: String, result: Option<Result<Arc<background::Loaded>, String>>) {
        let Some(entry) = self.backgrounds.get_mut(&source) else { return };
        entry.busy = false;
        let Some(result) = result else { return }; // unchanged
        let unchanged_failure =
            matches!((&entry.state, &result), (BgState::Failed(old), Err(new)) if old == new);
        if !unchanged_failure {
            self.background_serial += 1;
            entry.serial = self.background_serial;
            match &result {
                Ok(loaded) => tracing::info!(
                    "background image {} ({}x{})",
                    loaded.path.display(),
                    loaded.image.width,
                    loaded.image.height
                ),
                Err(e) => tracing::warn!("background image {source:?}: {e}"),
            }
            entry.state = match result {
                Ok(loaded) => BgState::Ready(loaded),
                Err(e) => BgState::Failed(e),
            };
        }
        let error = match &entry.state {
            BgState::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let users: Vec<String> = self
            .state
            .instances()
            .filter(|i| i.cfg.background_image.as_deref().map(str::trim) == Some(source.as_str()))
            .map(|i| i.name().to_owned())
            .collect();
        for name in users {
            if let Some(inst) = self.state.instance_mut(&name) {
                inst.background_error.clone_from(&error);
            }
        }
        // Idle and paused surfaces draw once to show it.
        self.wake();
    }

    /// Forget images no instance shows, and look for changed files.
    fn check_backgrounds(&mut self, now: Instant) {
        let used: HashSet<String> = self
            .state
            .instances()
            .filter_map(|i| i.cfg.background_image.as_deref().map(str::trim).map(str::to_owned))
            .collect();
        self.backgrounds.retain(|source, entry| used.contains(source) || entry.busy);
        let due: Vec<(String, Option<FileStamp>)> = self
            .backgrounds
            .iter()
            .filter(|(_, e)| !e.busy && now.saturating_duration_since(e.last_check) >= BACKGROUND_CHECK)
            .filter_map(|(source, e)| match &e.state {
                BgState::Loading => None,
                BgState::Ready(l) => Some((source.clone(), Some((l.path.clone(), l.modified)))),
                BgState::Failed(_) => Some((source.clone(), None)),
            })
            .collect();
        for (source, known) in due {
            self.read_background(&source, known);
        }
    }

    fn escape(&mut self, id: SurfaceId, name: &str) {
        let Some(surface) = self.surfaces.get(&id) else { return };
        let proxy = self.host.proxy.clone();
        match (surface.mode, surface.fullscreen) {
            // A window the user made full screen goes back to a window.
            (Mode::Window, true) => {
                if let Some(p) = proxy {
                    let _ = p.set_fullscreen(id, false);
                }
            }
            // A full-screen instance closes (and a standalone one quits).
            (Mode::Fullscreen, _) => {
                self.state.stop_instance(name, &mut self.host);
            }
            // A standalone window quits; daemon windows stay.
            _ if !self.state.is_daemon() => self.state.shutdown(&mut self.host),
            _ => {}
        }
    }
}

impl AppHandler<AppEvent> for Glue {
    fn started(&mut self, proxy: &PlatformProxy<AppEvent>) {
        self.host.proxy = Some(proxy.clone());
        let p = proxy.clone();
        let sink: EventSink = Arc::new(move |ev| p.send_event(ev).is_ok());
        if self.opts.watch {
            match watch::spawn(user_preset_dirs(), sink.clone()) {
                Ok(w) => self.watcher = Some(w),
                Err(e) => tracing::warn!("cannot watch preset directories: {e}"),
            }
        }
        self.start_instances();
        // Stream instances from the config or a restart have no surface to
        // bring them up: start their streams now.
        self.sync_streams();
        self.ensure_accent_watcher();
        self.relay.connect(sink);
        self.update_prober();
        self.publish_graphics();
    }

    fn surface_ready(&mut self, ctx: &mut SurfaceContext<'_>) {
        let id = ctx.id();
        let instance = ctx.instance().to_owned();
        let Some(inst) = self.state.instance(&instance) else {
            // The instance was stopped before its surface appeared.
            if let Some(p) = &self.host.proxy {
                let _ = p.destroy_surface(id);
            }
            return;
        };
        let settings = settings_for(self.state.config(), inst.palette(), self.state.accent());
        let mode = inst.cfg.mode;
        use sonolux_platform::glow::HasContext;
        // SAFETY: the surface's context is current; this only reads a string.
        let renderer_name = unsafe { ctx.gl().get_parameter_string(sonolux_platform::glow::RENDERER) };
        let software = graphics::renderer_is_software(&renderer_name, self.gfx.state.active);
        let refused = if self.gfx.state.active == GpuMode::Auto && graphics::debug::gpu_failing() {
            Some("simulated GPU failure (SONOLUX_DEBUG_GPU)".to_owned())
        } else if self.gfx.state.active == GpuMode::Software && !software {
            // The lever must hold: never draw on a GPU after being told not to.
            Some(format!(
                "software rendering was asked for, but the driver offers only {renderer_name:?}; \
                 install Mesa's software renderer (llvmpipe), or set render.gpu = \"auto\""
            ))
        } else {
            None
        };
        let created = match refused {
            Some(reason) => Err(reason),
            None => Renderer::new(ctx.gl().clone(), self.state.library().clone(), settings)
                .map_err(|e| format!("cannot create a renderer: {e}")),
        };
        match created {
            Ok(mut renderer) => {
                renderer.set_software(software);
                tracing::debug!("{id} ready for {instance:?} ({}, {:?})", ctx.size(), ctx.mode());
                self.note_renderer(&instance, renderer_name, software);
                self.surfaces.insert(
                    id,
                    Surface {
                        instance,
                        renderer,
                        software,
                        size: ctx.size(),
                        transparent: ctx.transparent(),
                        fullscreen: ctx.mode() == Mode::Fullscreen,
                        mode,
                        shown: Shown::new(&self.state),
                        last_draw: None,
                        render_errors: ErrorThrottle::default(),
                    },
                );
            }
            Err(e) => {
                // Close the surface rather than leave a blank one mapped.
                self.failed_surfaces.insert(id);
                if let Some(p) = &self.host.proxy {
                    let _ = p.destroy_surface(id);
                }
                self.graphics_failed(Some(instance), &e);
            }
        }
    }

    fn surface_failed(&mut self, id: SurfaceId, error: &str) {
        self.failed_surfaces.insert(id);
        let instance = self.host.instance_of(id).map(str::to_owned);
        self.graphics_failed(instance, error);
    }

    fn graphics_lost(&mut self, _id: SurfaceId, reason: &str) {
        self.context_lost(reason);
    }

    fn surface_resized(&mut self, id: SurfaceId, size: Size) {
        if let Some(s) = self.surfaces.get_mut(&id) {
            s.size = size;
        }
    }

    fn surface_closed(&mut self, id: SurfaceId) {
        if let Some(mut s) = self.surfaces.remove(&id) {
            s.renderer.destroy();
        }
        let Some(name) = self.host.instance_of(id).map(str::to_owned) else {
            return; // closed on purpose through Host::close
        };
        if let Some(list) = self.host.surfaces.get_mut(&name) {
            list.retain(|(s, _)| *s != id);
        }
        let outputs = self.host.output_names(&name);
        let desktop = self.state.instance(&name).is_some_and(|i| i.cfg.mode == Mode::Desktop);
        if let Some(inst) = self.state.instance_mut(&name) {
            inst.outputs = outputs.clone();
        }
        // A surface that could not draw: a restart (to software rendering)
        // brings its instance back; otherwise windows end as if closed, and
        // desktop layers stay listed with their problem.
        if self.failed_surfaces.remove(&id) && self.gfx.restarting {
            return;
        }
        // A closed window ends its instance; desktop surfaces vanish with
        // unplugged monitors and come back with them.
        if outputs.is_empty() && !desktop {
            self.host.surfaces.remove(&name);
            self.state.surfaces_closed(&name, &mut self.host);
        }
    }

    fn draw(&mut self, ctx: &mut SurfaceContext<'_>, now: Instant) -> DrawResult {
        let id = ctx.id();
        self.analyse(now);
        self.housekeeping(now);
        // The platform presents after every draw (see `AppHandler::draw`):
        // every path below leaves a complete frame.
        let Some(name) = self.surfaces.get(&id).map(|s| s.instance.clone()) else {
            // A surface refused for graphics reasons is being destroyed:
            // draw nothing at all on it.
            if !self.failed_surfaces.contains(&id) {
                ctx.clear(); // no renderer (yet): a defined, empty frame
            }
            return DrawResult::Idle;
        };
        let (resting, paused, opacity, backdrop, background_opacity) = match self.state.instance(&name) {
            Some(i) => (
                i.is_resting(),
                i.paused || i.occluded,
                i.effective_opacity(),
                i.cfg.backdrop,
                i.background_opacity(),
            ),
            None => {
                ctx.clear();
                return DrawResult::Idle;
            }
        };
        // Paused/occluded: keep the last picture without advancing it (but
        // render one frame for a new on-screen message, e.g. "Paused"). The
        // platform only asks while idle when it must present (configure,
        // resize, expose, a new surface...), so re-present the frozen frame.
        let serials = self.state.instance(&name).map(|i| i.serials());
        let applied = self.surfaces.get(&id).map(|s| s.shown.applied);
        let osd_pending = serials.map(|s| s.osd) != applied.map(|s| s.osd);
        // A preset chosen while paused is loaded (and shown) right away, so
        // a broken one is reported to whoever asked for it.
        let preset_pending = serials.map(|s| s.preset) != applied.map(|s| s.preset);
        if paused && !osd_pending && !preset_pending {
            // A new background image shows at once, under the frozen visuals.
            self.apply_background(id);
            if let Some(surface) = self.surfaces.get_mut(&id) {
                let size = ctx.size();
                let info = FrameInfo {
                    time: now.saturating_duration_since(self.epoch).as_secs_f64(),
                    delta: 0.0,
                    width: size.width,
                    height: size.height,
                    opacity,
                    // Over a picture, presets leave their own backdrop out.
                    transparent: surface.transparent || surface.shown.picture,
                    backdrop,
                    background_opacity,
                };
                let result = surface.renderer.present(self.audio.frame(), &info, None);
                if result.is_err() {
                    ctx.clear();
                }
                log_render_result(&name, &mut surface.render_errors, result, now);
            }
            return DrawResult::Idle;
        }
        self.reconcile(id);
        self.resolve_pending(now);
        let first = self.host.is_first_surface(&name, id);
        let Some(inst) = self.state.instance_mut(&name) else { return DrawResult::Idle };
        if first {
            inst.fps.frame(now);
        }
        let opacity = inst.effective_opacity();
        let backdrop = inst.cfg.backdrop;
        let Some(surface) = self.surfaces.get_mut(&id) else { return DrawResult::Idle };
        let delta = surface.last_draw.map_or(1.0 / 60.0, |t| now.saturating_duration_since(t).as_secs_f32());
        surface.last_draw = Some(now);
        let size = ctx.size();
        surface.size = size;
        let info = FrameInfo {
            time: now.saturating_duration_since(self.epoch).as_secs_f64(),
            delta,
            width: size.width,
            height: size.height,
            opacity,
            // Over a picture, presets leave their own backdrop out.
            transparent: surface.transparent || surface.shown.picture,
            backdrop,
            background_opacity,
        };
        let result = surface.renderer.render(self.audio.frame(), &info, None);
        if result.is_ok() {
            let preset = surface.renderer.current_preset();
            self.state.usage.frame(preset, size.width, size.height, surface.software);
        }
        log_render_result(&name, &mut surface.render_errors, result, now);
        // The last (fully faded) frame has been drawn: rest until sound
        // returns, unless a message is still fading out.
        if paused || (resting && !surface.renderer.osd_visible()) {
            DrawResult::Idle
        } else {
            DrawResult::Continue
        }
    }

    fn key(&mut self, id: SurfaceId, key: Key, proxy: &PlatformProxy<AppEvent>) {
        let Some(name) = self.surfaces.get(&id).map(|s| s.instance.clone()) else { return };
        let action = match key {
            Key::F | Key::F11 => {
                if let Some(s) = self.surfaces.get(&id) {
                    let _ = proxy.set_fullscreen(id, !s.fullscreen);
                }
                None
            }
            Key::Escape => {
                self.escape(id, &name);
                None
            }
            Key::Q => {
                if self.state.is_daemon() {
                    self.state.stop_instance(&name, &mut self.host);
                } else {
                    self.state.shutdown(&mut self.host);
                }
                None
            }
            key => KeyAction::for_key(key),
        };
        if let Some(action) = action {
            self.state.key_action(&name, action);
        }
        let _ = proxy.wake();
    }

    fn user_event(&mut self, event: AppEvent, proxy: &PlatformProxy<AppEvent>) {
        match event {
            AppEvent::Request(request @ Request::SetPreset { .. }, reply) => {
                self.set_preset_request(request, reply);
            }
            AppEvent::Request(request @ Request::OpenStream { .. }, reply) => {
                self.open_stream_request(request, reply);
            }
            AppEvent::Stream(event) => self.hub_event(event, Instant::now()),
            AppEvent::StreamDone(done) => self.stream_done(done, Instant::now()),
            AppEvent::StreamRetry => self.stream_retry(Instant::now()),
            AppEvent::GpuProbe(result) => self.probe_result(result),
            AppEvent::BackgroundLoaded(source, result) => self.background_loaded(source, Some(result)),
            AppEvent::BackgroundUnchanged(source) => self.background_loaded(source, None),
            event => handle_event(&mut self.state, &mut self.host, event),
        }
        if self.state.quit_requested() && self.ended.borrow_mut().take().is_some() {
            tracing::info!("quitting instead of restarting");
        }
        self.sync_streams();
        self.check_gpu_setting();
        self.ensure_accent_watcher();
        let _ = proxy.wake();
    }

    fn idle_tick(&mut self, now: Instant) -> DrawResult {
        self.housekeeping(now);
        self.resolve_pending(now);
        if !self.pending.is_empty() {
            // Renderers still have to try a preset someone asked for.
            return DrawResult::Continue;
        }
        if self.analyse(now) {
            DrawResult::Continue
        } else {
            DrawResult::Idle
        }
    }

    fn occlusion_changed(&mut self, id: SurfaceId, occluded: bool) {
        let Some(name) = self.surfaces.get(&id).map(|s| s.instance.clone()) else { return };
        tracing::debug!(
            "{name:?} {}",
            if occluded { "hidden by a full-screen app" } else { "visible again" }
        );
        self.state.set_occluded(&name, occluded);
        if !occluded {
            self.wake();
        }
    }

    fn outputs_changed(&mut self, outputs: &[OutputInfo], _proxy: &PlatformProxy<AppEvent>) {
        self.host.outputs = outputs.to_vec();
        let desktop: Vec<InstanceConfig> =
            self.state.instances().filter(|i| i.cfg.mode == Mode::Desktop).map(|i| i.cfg.clone()).collect();
        for cfg in desktop {
            let names = self.host.add_missing_surfaces(&cfg);
            if let Some(inst) = self.state.instance_mut(&cfg.name) {
                inst.outputs = names;
            }
        }
    }

    fn fullscreen_changed(&mut self, id: SurfaceId, fullscreen: bool) {
        if let Some(s) = self.surfaces.get_mut(&id) {
            s.fullscreen = fullscreen;
        }
    }
}

/// A lost connection to the compositor or X server (killed, crashed,
/// session over) becomes one clear message with its own exit status.
fn explain_platform_error(e: sonolux_platform::PlatformError) -> anyhow::Error {
    use sonolux_platform::PlatformError as P;
    let detail = match &e {
        P::Wayland(m) | P::X11(m) | P::EventLoop(m) => m.to_ascii_lowercase(),
        _ => return anyhow!("{e}"),
    };
    let lost =
        ["broken pipe", "connection reset", "io error", "i/o error", "connection closed", "connection lost"]
            .iter()
            .any(|needle| detail.contains(needle));
    if lost {
        crate::commands::ExitError::new(
            crate::commands::EXIT_DISPLAY_GONE,
            format!("the display server went away ({e}); stopping"),
        )
        .into()
    } else {
        anyhow!("{e}")
    }
}

/// Run the visualizer with real surfaces until it quits or must restart.
pub fn run(opts: &LaunchOptions, bus: &EventBus, relay: &Arc<signals::Relay>) -> Result<Ended> {
    let user_dirs = user_preset_dirs();
    let library = Arc::new(load_library(&user_dirs));
    for e in library.errors() {
        tracing::warn!("preset error: {e}");
    }
    let env = detect_environment();
    let wants_desktop = match &opts.instance {
        Some(inst) => inst.mode == Mode::Desktop,
        None => opts.daemon,
    };
    let mut platform_opts = PlatformOptions::from_render_config(&opts.config.render);
    if opts.config.render.hidpi == HiDpi::Auto && crate::graphics::debug::enabled() {
        // SONOLUX_DEBUG_GPU: the machine's renderer counts as a GPU unless
        // software rendering was asked for (see graphics::renderer_is_software).
        platform_opts.buffer_scale = match opts.graphics.state.active {
            GpuMode::Software => BufferScale::Logical,
            GpuMode::Auto => BufferScale::Full,
        };
    }
    platform_opts.expect_desktop = wants_desktop;
    platform_opts.exit_when_no_surfaces = false;
    if let Some(b) = std::env::var("SONOLUX_BACKEND").ok().filter(|b| !b.is_empty()) {
        platform_opts.backend = b.parse::<BackendChoice>().map_err(|e| anyhow!("SONOLUX_BACKEND: {e}"))?;
    }
    let backend = match platform_opts.backend {
        BackendChoice::Auto if wants_desktop => env.recommended,
        BackendChoice::Auto => env.recommended_window,
        other => Some(other),
    };
    let compositor = env
        .compositor
        .clone()
        .or(env.x11_wm.clone())
        .or(env.desktop.clone())
        .unwrap_or_else(|| "unknown".into());
    let state = AppState::new(
        opts.config.clone(),
        library,
        StateOptions {
            config_path: opts.config_path.clone(),
            user_preset_dirs: user_dirs,
            daemon: opts.daemon,
            overrides: opts.overrides.clone(),
            platform: backend.map_or_else(|| "none".to_owned(), |b| b.to_string()),
            compositor,
            save_usage: true,
        },
        bus.clone(),
    );
    let host = PlatformHost {
        proxy: None,
        outputs: list_outputs().unwrap_or_else(|e| {
            tracing::warn!("cannot list outputs: {e}");
            Vec::new()
        }),
        surfaces: HashMap::new(),
        window_size: opts.window_size,
        started_render: Some(opts.config.render.clone()),
    };
    let audio = AudioInput::start(state.config());
    let mut state = state;
    state.audio = audio.report().clone();
    let fps = state.config().render.fps.max(state.config().render.desktop_fps).max(1);
    let start_error = Rc::new(RefCell::new(None));
    let ended = Rc::new(RefCell::new(None));
    let gfx = Gfx {
        requested: opts.graphics.requested,
        state: opts.graphics.state.clone(),
        backend,
        ..Gfx::default()
    };
    let glue = Glue {
        audio_config_serial: state.config_serial(),
        sensitivity_serial: state.sensitivity().1,
        state,
        host,
        surfaces: HashMap::new(),
        audio,
        relay: relay.clone(),
        opts: opts.clone(),
        watcher: None,
        accent: None,
        epoch: Instant::now(),
        last_analysis: None,
        min_analysis_interval: 0.5 / fps as f32,
        start_error: start_error.clone(),
        ended: ended.clone(),
        gfx,
        failed_surfaces: HashSet::new(),
        pending: Vec::new(),
        applied_presets: HashMap::new(),
        backgrounds: HashMap::new(),
        background_serial: 0,
        streams: streams::Streams::default(),
    };
    match sonolux_platform::run(Vec::new(), platform_opts, glue) {
        Ok(()) => {}
        // OpenGL could not even be initialised on this display.
        Err(sonolux_platform::PlatformError::Gl(e))
            if SOFTWARE_AVAILABLE && opts.graphics.state.active == GpuMode::Auto =>
        {
            tracing::error!("the GPU cannot draw ({e}); switching to software rendering");
            let mut next = opts.graphics.state.clone();
            next.active = GpuMode::Software;
            if next.returning {
                next.failed_returns += 1;
            }
            next.returning = false;
            next.gpu_problem = Some(e);
            let inherited = opts.graphics.handoff.clone().unwrap_or_default();
            return Ok(Ended::Restart {
                handoff: Box::new(Handoff { graphics: next, ..inherited }),
                ipc: None,
            });
        }
        Err(sonolux_platform::PlatformError::Gl(e)) => {
            return Err(ExitError::new(EXIT_NO_GRAPHICS, format!("cannot draw: {e}")).into());
        }
        Err(e) => return Err(explain_platform_error(e)),
    }
    if let Some(handoff) = ended.take() {
        return Ok(Ended::Restart { handoff: Box::new(handoff), ipc: None });
    }
    match start_error.take() {
        Some(e) => Err(e),
        None => Ok(Ended::Quit),
    }
}
