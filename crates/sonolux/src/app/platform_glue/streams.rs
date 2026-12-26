//! Stream instances ([`Mode::Stream`]): visualizers without a window. The
//! main thread decides what they show and when they draw (the same
//! reconciliation as for windows); the stream render thread
//! ([`StreamRenderer`]) draws them with its own GL contexts, and the PipeWire
//! [`Hub`] (see [`crate::stream`]) hands the frames to whoever watches.

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sonolux_core::config::{BackgroundFit, GpuMode, InstanceConfig, Mode};
use sonolux_core::ipc::{ErrorKind, Request, Response, StreamInfo};
use sonolux_core::preset::{ParamValue, PresetLibrary};
use sonolux_render::{ErrorThrottle, FrameInfo, PaletteSelector, RenderSettings, Transition};

use super::stream_render::{Done, Draw, Op, StreamRenderer};
use super::{reconcile_renderer, settings_for, AppEvent, Glue, Shown, Target};
use crate::app::ipc_server::error;
use crate::background;
use crate::stream::{Hub, HubEvent};

/// How long an `OpenStream` request waits for PipeWire to register the stream.
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a stream outlives the process it belongs to (a restarting
/// Plasma shell asks for it again meanwhile).
const OWNER_GRACE: Duration = Duration::from_secs(15);

/// First wait before connecting to PipeWire again, or re-creating a stream
/// PipeWire removed; it doubles after each failure, up to [`MAX_RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(60);

/// A stream instance as the main thread sees it.
pub(super) struct StreamSurface {
    shown: Shown,
    /// The preset the render thread shows (as far as we know).
    showing: String,
    size: (u32, u32),
    /// The render thread has created the renderer.
    ready: bool,
    /// A draw is on its way (one at a time).
    drawing: bool,
    /// Node id and object serial, once PipeWire registered the stream.
    node: Option<(u32, Option<u64>)>,
    /// The hub was asked to create the stream and has not answered.
    opening: bool,
    /// When to create the stream again after PipeWire removed it, and how
    /// long the next wait is.
    reopen_at: Option<Instant>,
    reopen_wait: Duration,
    /// Somebody watches: frames are wanted.
    streaming: bool,
    /// Draw a frame even if nothing moves (a viewer just connected...).
    dirty: bool,
    /// `OpenStream` requests waiting for the node.
    waiting: Vec<(Sender<Response>, Instant)>,
    /// When the owner process was found gone.
    owner_gone: Option<Instant>,
    /// When the last `OpenStream` for it came.
    last_open: Instant,
    /// What the last `OpenStream` asked for: the same request again (a
    /// viewer keeping the stream alive) changes nothing, so changes made
    /// meanwhile (`sonolux next`, the control panel) stay.
    last_request: Option<(InstanceConfig, Option<String>)>,
    last_frame: Option<Instant>,
    render_errors: ErrorThrottle,
}

impl StreamSurface {
    fn new(state: &crate::app::state::AppState, size: (u32, u32), now: Instant) -> Self {
        Self {
            shown: Shown::new(state),
            showing: String::new(),
            size,
            ready: false,
            drawing: false,
            node: None,
            opening: true,
            reopen_at: None,
            reopen_wait: FIRST_RETRY,
            streaming: false,
            dirty: true,
            waiting: Vec::new(),
            owner_gone: None,
            last_open: now,
            last_request: None,
            last_frame: None,
            render_errors: ErrorThrottle::default(),
        }
    }

    fn info(&self, instance: &str) -> Option<StreamInfo> {
        let (node, serial) = self.node?;
        Some(StreamInfo {
            instance: instance.to_owned(),
            node,
            serial,
            width: self.size.0,
            height: self.size.1,
        })
    }

    fn answer_waiting(&mut self, response: &Response) {
        for (reply, _) in self.waiting.drain(..) {
            let _ = reply.send(response.clone());
        }
    }
}

/// Every stream instance, the thread that draws them and the PipeWire
/// connection they share.
pub(super) struct Streams {
    /// Before `hub`, so that it ends first: its frames go to the hub.
    renderer: Option<StreamRenderer>,
    hub: Option<Hub>,
    /// When to try PipeWire again, and how long the next wait is.
    retry_at: Option<Instant>,
    retry_wait: Duration,
    /// A wake-up is on its way (see `Glue::wake_streams_after`).
    retry_scheduled: bool,
    surfaces: HashMap<String, StreamSurface>,
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            renderer: None,
            hub: None,
            retry_at: None,
            retry_wait: FIRST_RETRY,
            retry_scheduled: false,
            surfaces: HashMap::new(),
        }
    }
}

fn description(name: &str) -> String {
    format!("Sonolux visualizer ({name})")
}

/// Reconciliation for the render thread: operations to send it.
struct Remote<'a> {
    ops: Vec<Op>,
    showing: &'a mut String,
}

impl Target for Remote<'_> {
    fn set_library(&mut self, library: Arc<PresetLibrary>) {
        self.ops.push(Op::Library(library));
    }
    fn set_settings(&mut self, settings: RenderSettings) {
        self.ops.push(Op::Settings(settings));
    }
    fn set_preset(&mut self, id: &str, transition: Transition, serial: u64) -> Option<Result<(), String>> {
        self.ops.push(Op::Preset { id: id.to_owned(), transition, serial });
        id.clone_into(self.showing);
        None
    }
    fn current_preset(&self) -> &str {
        self.showing
    }
    fn set_param(&mut self, name: &str, value: ParamValue) {
        self.ops.push(Op::Param(name.to_owned(), value));
    }
    fn set_palette(&mut self, selector: PaletteSelector) {
        self.ops.push(Op::Palette(selector));
    }
    fn set_background(&mut self, picture: Option<&Arc<background::Loaded>>, fit: BackgroundFit) {
        self.ops.push(Op::Background(picture.cloned(), fit));
    }
    fn set_background_fit(&mut self, fit: BackgroundFit) {
        self.ops.push(Op::BackgroundFit(fit));
    }
    // Streams are wallpapers: no on-screen messages.
    fn show_osd(&mut self, _title: &str, _subtitle: &str, _secs: f32) {}
}

impl Glue {
    /// Frames come every this often while somebody watches a stream
    /// (`render.desktop_fps`, which needs a restart to change).
    fn stream_interval(&self) -> Duration {
        let fps = self.state.config().render.desktop_fps.max(1);
        Duration::from_secs_f64(1.0 / f64::from(fps))
    }

    /// Connect to PipeWire and start the render thread, if not done yet.
    fn ensure_streaming(&mut self) -> Result<(), String> {
        if self.streams.hub.is_some() && self.streams.renderer.is_some() {
            return Ok(());
        }
        let proxy = self.host.proxy.clone().ok_or("the event loop is not running")?;
        if self.streams.hub.is_none() {
            // A render thread from before sends frames to the old hub.
            self.streams.renderer = None;
            let p = proxy.clone();
            let report = move |event| p.send_event(AppEvent::Stream(event)).is_ok();
            self.streams.hub = Some(Hub::spawn(self.stream_interval(), report)?);
        }
        if self.streams.renderer.is_none() {
            let sink = self.streams.hub.as_ref().map(Hub::frame_sink).ok_or("no PipeWire")?;
            let report = move |done| proxy.send_event(AppEvent::StreamDone(done)).is_ok();
            self.streams.renderer = Some(StreamRenderer::spawn(sink, report)?);
            // A new render thread has no renderers: make them again.
            self.streams.surfaces.clear();
        }
        self.streams.retry_wait = FIRST_RETRY;
        self.streams.retry_at = None;
        Ok(())
    }

    /// Try PipeWire again after `retry_wait` (doubling the wait each time).
    fn schedule_retry(&mut self, now: Instant) {
        let wait = self.streams.retry_wait;
        self.streams.retry_wait = (wait * 2).min(MAX_RETRY);
        self.streams.retry_at = Some(now + wait);
        self.wake_streams_after(wait);
    }

    /// Get an [`AppEvent::StreamRetry`] after `wait`: when only streams run
    /// and PipeWire is gone, nothing else wakes the loop.
    fn wake_streams_after(&mut self, wait: Duration) {
        if self.streams.retry_scheduled {
            return;
        }
        let Some(proxy) = self.host.proxy.clone() else { return };
        self.streams.retry_scheduled = true;
        let spawned = std::thread::Builder::new().name("sonolux-retry".into()).spawn(move || {
            std::thread::sleep(wait);
            let _ = proxy.send_event(AppEvent::StreamRetry);
        });
        if spawned.is_err() {
            self.streams.retry_scheduled = false;
        }
    }

    /// The wake-up from [`Self::wake_streams_after`].
    pub(super) fn stream_retry(&mut self, now: Instant) {
        self.streams.retry_scheduled = false;
        self.check_streams(now);
        self.sync_streams();
        self.next_stream_wakeup(now);
    }

    /// Wake up again for whatever waits: a new PipeWire connection, or
    /// streams to make again.
    fn next_stream_wakeup(&mut self, now: Instant) {
        let reconnect = self.streams.hub.is_none().then_some(self.streams.retry_at).flatten();
        let reopen = self.streams.surfaces.values().filter_map(|s| s.reopen_at).min();
        if let Some(at) = reconnect.into_iter().chain(reopen).min() {
            self.wake_streams_after(at.saturating_duration_since(now).max(Duration::from_millis(100)));
        }
    }

    /// `OpenStream`: start or update the instance, then answer once its
    /// stream can be connected to.
    pub(super) fn open_stream_request(&mut self, request: Request, reply: Sender<Response>) {
        let Request::OpenStream { instance, palette, owner, expire } = request else { return };
        let name = instance.name.clone();
        let asked = (*instance, palette);
        if let Err(e) = self.ensure_streaming() {
            let _ = reply.send(error(ErrorKind::Unsupported, format!("cannot stream through PipeWire: {e}")));
            return;
        }
        let repeated =
            self.streams.surfaces.get(&name).is_some_and(|s| s.last_request.as_ref() == Some(&asked))
                && self.state.instance(&name).is_some_and(|i| i.cfg.mode == Mode::Stream);
        if !repeated {
            if let Err(e) = self.state.open_stream(asked.0.clone(), asked.1.clone(), &mut self.host) {
                let _ = reply.send(error(e.kind, e.message));
                return;
            }
        }
        if let Some(inst) = self.state.instance_mut(&name) {
            if owner.is_some() {
                inst.stream_owner = owner;
            }
            if expire.is_some() {
                inst.stream_expire = expire;
            }
        }
        self.sync_streams();
        let Some(s) = self.streams.surfaces.get_mut(&name) else {
            let problem = self.state.instance(&name).and_then(|i| i.problem.clone());
            let message = problem.unwrap_or_else(|| "the stream could not be created".into());
            self.state.stop_instance(&name, &mut self.host);
            let _ = reply.send(error(ErrorKind::Internal, message));
            return;
        };
        s.owner_gone = None;
        s.dirty = true;
        s.last_open = Instant::now();
        s.last_request = Some(asked);
        if s.node.is_none() && !s.opening {
            // PipeWire removed it: whoever asks gets a new one now.
            s.reopen_at = None;
            if let Some(hub) = &self.streams.hub {
                hub.open(&name, s.size, &description(&name));
                s.opening = true;
            }
        }
        match s.info(&name) {
            Some(info) => {
                let _ = reply.send(Response::Stream(info));
            }
            None => s.waiting.push((reply, Instant::now())),
        }
    }

    /// Give every stream instance a renderer and a PipeWire stream of its
    /// size, and let go of those of instances that stopped.
    pub(super) fn sync_streams(&mut self) {
        let gone: Vec<String> = self
            .streams
            .surfaces
            .keys()
            .filter(|n| self.state.instance(n).is_none_or(|i| i.cfg.mode != Mode::Stream))
            .cloned()
            .collect();
        for name in gone {
            if let Some(hub) = &self.streams.hub {
                hub.close(&name);
            }
            if let Some(r) = &self.streams.renderer {
                r.remove(&name);
            }
            if let Some(mut s) = self.streams.surfaces.remove(&name) {
                s.answer_waiting(&error(ErrorKind::NotFound, format!("{name:?} stopped")));
                tracing::info!("stream {name:?} closed");
            }
        }
        let wanted: Vec<(String, (u32, u32))> = self
            .state
            .instances()
            .filter(|i| i.cfg.mode == Mode::Stream)
            .map(|i| (i.name().to_owned(), i.cfg.stream_size()))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let now = Instant::now();
        if self.streams.hub.is_none() || self.streams.renderer.is_none() {
            if self.streams.retry_at.is_some_and(|t| now < t) {
                return;
            }
            if let Err(e) = self.ensure_streaming() {
                tracing::warn!("cannot stream through PipeWire: {e}");
                for (name, _) in &wanted {
                    if let Some(inst) = self.state.instance_mut(name) {
                        inst.problem = Some(format!("cannot stream through PipeWire: {e}"));
                    }
                }
                self.schedule_retry(now);
                return;
            }
        }
        let (Some(hub), Some(renderer)) = (&self.streams.hub, &self.streams.renderer) else { return };
        for (name, size) in wanted {
            match self.streams.surfaces.get_mut(&name) {
                Some(s) if s.size != size => {
                    // The same stream (node and serial) with a new size: the
                    // viewer renegotiates.
                    renderer.resize(&name, size);
                    hub.resize(&name, size);
                    s.size = size;
                    s.dirty = true;
                    tracing::info!("stream {name:?}: {}x{}", size.0, size.1);
                }
                Some(s) => {
                    let due = s.reopen_at.is_none_or(|t| now >= t);
                    if s.node.is_none() && !s.opening && due {
                        hub.open(&name, size, &description(&name));
                        s.opening = true;
                        s.reopen_at = None;
                    }
                }
                None => {
                    let Some(inst) = self.state.instance(&name) else { continue };
                    let settings = settings_for(self.state.config(), inst.palette(), self.state.accent());
                    renderer.create(&name, size, self.state.library().clone(), settings);
                    hub.open(&name, size, &description(&name));
                    tracing::info!("stream {name:?}: {}x{}", size.0, size.1);
                    self.streams.surfaces.insert(name, StreamSurface::new(&self.state, size, now));
                }
            }
        }
    }

    /// The render thread finished something.
    pub(super) fn stream_done(&mut self, done: Done, now: Instant) {
        match done {
            Done::Created { key, result } => {
                let Some(s) = self.streams.surfaces.get_mut(&key) else { return };
                match result {
                    Ok(()) => s.ready = true,
                    Err(e) => {
                        let problem = format!("cannot render the stream: {e}");
                        tracing::error!("{key:?}: {problem}");
                        s.answer_waiting(&error(ErrorKind::Internal, problem.clone()));
                        if let Some(inst) = self.state.instance_mut(&key) {
                            inst.problem = Some(problem);
                        }
                    }
                }
            }
            Done::Preset { key, id, serial, error: failure, showing } => {
                if let Some(s) = self.streams.surfaces.get_mut(&key) {
                    s.showing.clone_from(&showing);
                }
                self.applied_presets.insert(key.clone(), (serial, failure.clone()));
                if let Some(message) = failure {
                    self.state.preset_failed(&key, &id, &message, &showing);
                }
            }
            Done::Drawn { key, result } => {
                let Some(s) = self.streams.surfaces.get_mut(&key) else { return };
                s.drawing = false;
                match result {
                    Ok(()) => {
                        s.last_frame = Some(now);
                        if s.render_errors.success() > 0 {
                            tracing::info!("stream {key:?}: rendering recovered");
                        }
                        if let Some(inst) = self.state.instance_mut(&key) {
                            inst.fps.frame(now);
                        }
                    }
                    Err(e) => match s.render_errors.report(&e, now) {
                        Some(0) => tracing::warn!("stream {key:?}: {e}"),
                        Some(n) => tracing::warn!("stream {key:?}: {e} ({n} more failures)"),
                        None => {}
                    },
                }
            }
        }
    }

    /// Something happened on the PipeWire thread.
    pub(super) fn hub_event(&mut self, event: HubEvent, now: Instant) {
        match event {
            HubEvent::Tick => {
                self.stream_tick(now);
                if let Some(hub) = &self.streams.hub {
                    hub.tick_done();
                }
            }
            HubEvent::Ready { key, node, serial } => {
                let Some(s) = self.streams.surfaces.get_mut(&key) else { return };
                s.node = Some((node, serial));
                s.opening = false;
                s.reopen_wait = FIRST_RETRY;
                tracing::info!("stream {key:?} is PipeWire node {node} (serial {serial:?})");
                if let Some(info) = s.info(&key) {
                    s.answer_waiting(&Response::Stream(info));
                }
                if let Some(inst) = self.state.instance_mut(&key) {
                    inst.outputs = vec![format!("pipewire node {node}")];
                    inst.problem = None;
                }
            }
            HubEvent::Streaming { key, on } => {
                let Some(s) = self.streams.surfaces.get_mut(&key) else { return };
                tracing::debug!("stream {key:?}: {}", if on { "watched" } else { "not watched" });
                s.streaming = on;
                s.dirty |= on;
                s.last_frame = None;
            }
            HubEvent::Gone { key, error: message } => {
                // Removed by PipeWire, or never made: make a new one after a
                // while (viewers ask for it again and connect anew).
                let Some(s) = self.streams.surfaces.get_mut(&key) else { return };
                tracing::warn!("stream {key:?} is gone: {message}");
                s.node = None;
                s.opening = false;
                s.streaming = false;
                let wait = s.reopen_wait;
                s.reopen_at = Some(now + wait);
                s.reopen_wait = (wait * 2).min(MAX_RETRY);
                s.answer_waiting(&error(ErrorKind::Internal, format!("the stream failed: {message}")));
                if let Some(inst) = self.state.instance_mut(&key) {
                    inst.problem = Some(format!("the stream is gone ({message}); making a new one"));
                }
                self.wake_streams_after(wait);
            }
            HubEvent::Lost(message) => {
                tracing::warn!("lost PipeWire: {message}");
                for (name, s) in &mut self.streams.surfaces {
                    s.answer_waiting(&error(ErrorKind::Internal, format!("lost PipeWire: {message}")));
                    if let Some(inst) = self.state.instance_mut(name) {
                        inst.problem = Some(format!("lost PipeWire ({message}); reconnecting"));
                    }
                }
                // Everything starts anew with the next connection.
                self.streams.renderer = None;
                self.streams.hub = None;
                self.streams.surfaces.clear();
                self.schedule_retry(now);
            }
        }
    }

    /// Reconcile every stream and send a frame of each watched one that needs it.
    fn stream_tick(&mut self, now: Instant) {
        self.analyse(now);
        self.housekeeping(now);
        self.check_streams(now);
        let (Some(hub), Some(renderer)) = (&self.streams.hub, &self.streams.renderer) else { return };
        let mut moving = false;
        let audio = self.audio.frame();
        let mut finished = Vec::new();
        let mut drawn = Vec::new();
        for (name, s) in &mut self.streams.surfaces {
            let Some(inst) = self.state.instance(name) else { continue };
            let paused = inst.paused || inst.occluded;
            let active = !inst.is_resting();
            let preset_pending = s.shown.applied.preset != inst.serials().preset;
            let mut remote = Remote { ops: Vec::new(), showing: &mut s.showing };
            let out = reconcile_renderer(
                &self.state,
                &self.backgrounds,
                &mut self.applied_presets,
                name,
                false,
                &mut s.shown,
                &mut remote,
            );
            let ops = remote.ops;
            s.dirty |= preset_pending || out.picture_changed;
            let watched = s.streaming && s.node.is_some();
            let draw = (watched && s.ready && !s.drawing && ((active && !paused) || s.dirty)).then(|| {
                let (w, h) = s.size;
                Draw {
                    audio: audio.clone(),
                    info: FrameInfo {
                        time: now.saturating_duration_since(self.epoch).as_secs_f64(),
                        delta: s
                            .last_frame
                            .map_or(1.0 / 30.0, |t| now.saturating_duration_since(t).as_secs_f32()),
                        width: w,
                        height: h,
                        opacity: inst.effective_opacity(),
                        // Opaque, but over a picture presets leave their own backdrop out.
                        transparent: s.shown.picture,
                        backdrop: inst.cfg.backdrop,
                        background_opacity: inst.background_opacity(),
                    },
                    // Paused: only a new picture changes what it shows.
                    frozen: paused && !preset_pending,
                    buffer: hub.buffer(w as usize * h as usize * 4),
                }
            });
            if draw.is_some() {
                s.drawing = true;
                s.dirty = false;
                drawn.push((inst.preset().to_owned(), s.size));
            }
            moving |= watched && active && !paused;
            renderer.work(name, ops, draw);
            finished.push((name.clone(), out));
        }
        // Nothing moves: only check for sound now and then.
        let fps = self.state.config().render.desktop_fps.max(1) as f32;
        let idle_hz = self.state.config().render.idle_poll_hz.max(0.1);
        hub.set_divider(if moving { 1 } else { (fps / idle_hz).round().max(1.0) as u32 });
        for (name, out) in finished {
            self.reconciled(&name, out);
        }
        let software = self.gfx.state.active == GpuMode::Software;
        for (preset, (w, h)) in drawn {
            self.state.usage.frame(&preset, w, h, software);
        }
    }

    /// Stop streams whose owner went away or that nobody asked for in
    /// time, give up on requests that waited too long, and bring back
    /// streams that PipeWire removed. Never called from a window's `draw`.
    pub(super) fn check_streams(&mut self, now: Instant) {
        let mut orphans = Vec::new();
        for (name, s) in &mut self.streams.surfaces {
            let Some(inst) = self.state.instance(name) else { continue };
            let expire = inst.stream_expire.map(|secs| Duration::from_secs(u64::from(secs)));
            if expire.is_some_and(|e| now.saturating_duration_since(s.last_open) >= e) {
                tracing::info!("stream {name:?}: nobody asked for it lately; stopping it");
                orphans.push(name.clone());
                continue;
            }
            if let Some(pid) = inst.stream_owner {
                if process_alive(pid) {
                    s.owner_gone = None;
                } else {
                    let since = *s.owner_gone.get_or_insert(now);
                    if now.saturating_duration_since(since) >= OWNER_GRACE {
                        tracing::info!("stream {name:?}: its owner (process {pid}) has ended; stopping it");
                        orphans.push(name.clone());
                        continue;
                    }
                }
            }
            let expired: Vec<usize> = s
                .waiting
                .iter()
                .enumerate()
                .filter(|(_, (_, at))| now.saturating_duration_since(*at) >= OPEN_TIMEOUT)
                .map(|(i, _)| i)
                .collect();
            for i in expired.into_iter().rev() {
                let (reply, _) = s.waiting.remove(i);
                let _ = reply.send(error(
                    ErrorKind::Internal,
                    "PipeWire did not register the stream in time (is PipeWire running?)",
                ));
            }
        }
        for name in orphans {
            self.state.stop_instance(&name, &mut self.host);
        }
        self.sync_streams();
    }
}

/// Whether process `pid` still runs (a zombie waiting for its parent does not).
fn process_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
    // pid (comm) state ...: comm may contain spaces and parentheses.
    let state = stat.rfind(')').and_then(|i| stat[i + 1..].split_whitespace().next());
    !matches!(state, Some("Z" | "X") | None)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn processes_are_alive_until_they_end() {
        assert!(super::process_alive(std::process::id()));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!super::process_alive(pid), "a zombie is not alive");
        child.wait().unwrap();
        assert!(!super::process_alive(pid));
    }
}
