//! Background IPC: the UI never touches the socket.
//!
//! Two threads talk to the daemon:
//!
//! * the **control** thread owns a request/response [`Client`]. It executes
//!   [`Command`]s from the UI one at a time, follows up state-changing
//!   requests with a fresh status, and reconnects (about once a second) while
//!   the daemon is away. While connected it blocks on its command channel, so
//!   it costs nothing when idle.
//! * the **events** thread holds a second connection, an
//!   [`sonolux_core::ipc::EventStream`] subscribed to events (and, while the
//!   meter is visible, audio levels). It blocks on the socket. To change the
//!   level subscription the UI shuts that stream down through its
//!   [`ShutdownHandle`], which wakes the thread to resubscribe; no polling.
//!
//! Results come back as [`WorkerMsg`]s on a channel, followed by a call to a
//! `notify` callback (the UI passes `Context::request_repaint`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sonolux_core::ipc::{
    Client, Event, IpcError, PaletteInfo, PresetInfo, Request, Response, ShutdownHandle, StatusInfo,
};
use sonolux_core::output::OutputInfo;
use sonolux_core::usage::UsageReport;

/// How often to retry while the daemon is not running.
const RECONNECT_INTERVAL: Duration = Duration::from_millis(1000);
/// Level changes smaller than this are not worth a repaint.
const LEVEL_EPSILON: f32 = 0.004;

/// Audio levels for the meter (a copy of [`Event::Levels`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Levels {
    /// Overall energy 0..1.
    pub energy: f32,
    /// Bass 0..1.
    pub bass: f32,
    /// Mids 0..1.
    pub mid: f32,
    /// Treble 0..1.
    pub treble: f32,
    /// Beat pulse 0..1.
    pub beat: f32,
}

impl Levels {
    fn differs_from(&self, other: &Levels) -> bool {
        let d = |a: f32, b: f32| (a - b).abs() > LEVEL_EPSILON;
        d(self.energy, other.energy)
            || d(self.bass, other.bass)
            || d(self.mid, other.mid)
            || d(self.treble, other.treble)
            || d(self.beat, other.beat)
    }
}

/// What the UI asks the worker to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Send a request. `label` names it in error messages ("switch preset").
    Request {
        /// The request.
        request: Request,
        /// Human-readable action, for errors.
        label: String,
    },
    /// Fetch the status again.
    RefreshStatus,
    /// Try to connect now instead of waiting for the next retry.
    ReconnectNow,
    /// The event connection dropped: the daemon is probably gone.
    ConnectionLost,
    /// Stop the worker.
    Shutdown,
}

/// What the worker reports back.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkerMsg {
    /// Connected to a daemon.
    Connected {
        /// Daemon version.
        version: String,
    },
    /// Not connected (sent once per transition, then after each failed command).
    Disconnected {
        /// Why, for humans.
        reason: String,
    },
    /// Fresh status.
    Status(StatusInfo),
    /// Preset list.
    Presets(Vec<PresetInfo>),
    /// Palette list.
    Palettes(Vec<PaletteInfo>),
    /// Monitors.
    Outputs(Vec<OutputInfo>),
    /// Usage history.
    Usage(Box<UsageReport>),
    /// A pushed event (other than levels).
    Event(Event),
    /// Audio levels.
    Levels(Levels),
    /// A request failed.
    Failed {
        /// The action that failed ("switch preset").
        label: String,
        /// Why.
        message: String,
    },
    /// A request succeeded.
    Done {
        /// The action.
        label: String,
    },
    /// Something the user should know (for humans, shown as a notice).
    Notice(String),
}

/// Handle to the worker threads.
#[derive(Debug)]
pub struct Worker {
    commands: Sender<Command>,
    want_levels: Arc<AtomicBool>,
    event_stream: Arc<Mutex<Option<ShutdownHandle>>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Worker {
    /// Start both threads. `notify` is called after every message.
    pub fn spawn(
        socket: PathBuf,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> std::io::Result<(Self, Receiver<WorkerMsg>)> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::channel();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(notify);
        let want_levels = Arc::new(AtomicBool::new(false));
        let event_stream = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));

        let control = {
            let out = Outbox { tx: msg_tx.clone(), notify: notify.clone() };
            let socket = socket.clone();
            std::thread::Builder::new()
                .name("sonolux-ipc".into())
                .spawn(move || ControlLoop { socket, out, client: None, announced: None }.run(cmd_rx))?
        };
        let events = {
            let out = Outbox { tx: msg_tx, notify };
            let ctx = EventLoop {
                socket,
                out,
                control: cmd_tx.clone(),
                want_levels: want_levels.clone(),
                stream: event_stream.clone(),
                stop: stop.clone(),
            };
            std::thread::Builder::new().name("sonolux-events".into()).spawn(move || ctx.run())?
        };
        Ok((
            Self { commands: cmd_tx, want_levels, event_stream, stop, threads: vec![control, events] },
            msg_rx,
        ))
    }

    /// Queue a command.
    pub fn send(&self, command: Command) {
        // The control thread only exits on Shutdown, so a send error means we are shutting down anyway.
        let _ = self.commands.send(command);
    }

    /// Queue a request with a human-readable label for error messages.
    pub fn request(&self, request: Request, label: impl Into<String>) {
        self.send(Command::Request { request, label: label.into() });
    }

    /// Turn the audio-level stream on or off (only while the meter is visible).
    pub fn set_levels(&self, on: bool) {
        if self.want_levels.swap(on, Ordering::SeqCst) != on {
            self.kick_events();
        }
    }

    /// Close the event connection so its thread reconnects with new settings.
    fn kick_events(&self) {
        if let Ok(guard) = self.event_stream.lock() {
            if let Some(handle) = guard.as_ref() {
                handle.shutdown();
            }
        }
    }

    fn stop_threads(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.commands.send(Command::Shutdown);
        self.kick_events();
        for t in &self.threads {
            // Wake the event thread if it is waiting to reconnect.
            t.thread().unpark();
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.stop_threads();
        }
    }
}

#[derive(Clone)]
struct Outbox {
    tx: Sender<WorkerMsg>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl Outbox {
    fn send(&self, msg: WorkerMsg) {
        if self.tx.send(msg).is_ok() {
            (self.notify)();
        }
    }
}

/// Friendly text for a connection-level error.
pub fn describe(err: &IpcError) -> String {
    match err {
        IpcError::NotRunning(_) => "Sonolux isn't running.".into(),
        IpcError::Closed => "Sonolux stopped.".into(),
        IpcError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            "No permission to reach the Sonolux daemon's socket.".into()
        }
        IpcError::Timeout => "Sonolux didn't answer in time.".into(),
        IpcError::Untrusted { uid, .. } => {
            format!("The Sonolux socket belongs to another user (uid {uid}), so it is not used.")
        }
        other => other.to_string(),
    }
}

/// Is this error about the connection (as opposed to a refused request)?
fn is_connection_error(err: &IpcError) -> bool {
    !matches!(err, IpcError::Remote { .. })
}

struct ControlLoop {
    socket: PathBuf,
    out: Outbox,
    client: Option<Client>,
    /// Last connection state reported: `Some(true)` connected, `Some(false)` not.
    announced: Option<bool>,
}

impl ControlLoop {
    fn run(mut self, commands: Receiver<Command>) {
        loop {
            if self.client.is_none() {
                self.try_connect();
            }
            let next = if self.client.is_some() {
                commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                commands.recv_timeout(RECONNECT_INTERVAL)
            };
            match next {
                Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn try_connect(&mut self) {
        let result = Client::connect(&self.socket).and_then(|mut c| match c.request(Request::Ping)? {
            Response::Pong { version } => Ok((c, version)),
            _ => Err(IpcError::Protocol("unexpected reply to ping".into())),
        });
        match result {
            Ok((client, version)) => {
                self.client = Some(client);
                self.announced = Some(true);
                self.out.send(WorkerMsg::Connected { version });
                self.refresh_all();
            }
            Err(e) => self.mark_disconnected(&e),
        }
    }

    fn mark_disconnected(&mut self, err: &IpcError) {
        self.client = None;
        if self.announced != Some(false) {
            self.announced = Some(false);
            self.out.send(WorkerMsg::Disconnected { reason: describe(err) });
        }
    }

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Request { request, label } => self.execute(request, label),
            Command::RefreshStatus => self.refresh_status(),
            Command::ReconnectNow => {
                if self.client.is_none() {
                    self.try_connect();
                }
            }
            Command::ConnectionLost => {
                // Confirm before announcing: the event connection may just have been kicked.
                let alive = self.client.as_mut().is_some_and(|c| c.request(Request::Ping).is_ok());
                if !alive {
                    self.mark_disconnected(&IpcError::Closed);
                }
            }
            Command::Shutdown => {}
        }
    }

    fn call(&mut self, request: Request) -> Result<Response, IpcError> {
        let client = self.client.as_mut().ok_or_else(|| IpcError::NotRunning(String::new()))?;
        let result = client.request(request);
        if let Err(e) = &result {
            if is_connection_error(e) {
                self.mark_disconnected(e);
            }
        }
        result
    }

    fn execute(&mut self, request: Request, label: String) {
        if self.client.is_none() {
            self.try_connect();
        }
        let follow_up = follow_up(&request);
        match self.call(request) {
            Ok(response) => {
                self.forward(response);
                self.out.send(WorkerMsg::Done { label });
                match follow_up {
                    FollowUp::None => {}
                    FollowUp::Status => self.refresh_status(),
                    FollowUp::All => self.refresh_all(),
                }
            }
            Err(e) => {
                let message = match &e {
                    IpcError::Remote { message, .. } => message.clone(),
                    other => describe(other),
                };
                self.out.send(WorkerMsg::Failed { label, message });
            }
        }
    }

    /// Turn a data-carrying response into a message.
    fn forward(&self, response: Response) {
        let msg = match response {
            Response::Status(s) => WorkerMsg::Status(s),
            Response::Presets(p) => WorkerMsg::Presets(p),
            Response::Palettes(p) => WorkerMsg::Palettes(p),
            Response::Outputs(o) => WorkerMsg::Outputs(o),
            Response::Usage(u) => WorkerMsg::Usage(u),
            Response::Reloaded { restart_needed } if !restart_needed.is_empty() => WorkerMsg::Notice(
                format!("Saved. {} will change after Sonolux restarts.", restart_needed.join(", ")),
            ),
            Response::Instances(_)
            | Response::Stream(_)
            | Response::Ok
            | Response::Reloaded { .. }
            | Response::Pong { .. }
            | Response::Error { .. } => return,
        };
        self.out.send(msg);
    }

    fn refresh_status(&mut self) {
        if let Ok(r) = self.call(Request::Status) {
            self.forward(r);
        }
    }

    fn refresh_all(&mut self) {
        for req in [Request::ListPresets, Request::ListPalettes, Request::ListOutputs, Request::Status] {
            match self.call(req) {
                Ok(r) => self.forward(r),
                Err(e) if is_connection_error(&e) => return,
                Err(e) => tracing::warn!("refresh failed: {e}"),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FollowUp {
    None,
    Status,
    All,
}

/// What to re-fetch after a successful request.
fn follow_up(request: &Request) -> FollowUp {
    match request {
        Request::Ping
        | Request::Status
        | Request::ListPresets
        | Request::ListPalettes
        | Request::ListInstances
        | Request::ListOutputs
        | Request::Usage
        | Request::Subscribe { .. }
        | Request::Quit => FollowUp::None,
        Request::ReloadConfig | Request::ReloadPresets => FollowUp::All,
        _ => FollowUp::Status,
    }
}

struct EventLoop {
    socket: PathBuf,
    out: Outbox,
    control: Sender<Command>,
    want_levels: Arc<AtomicBool>,
    stream: Arc<Mutex<Option<ShutdownHandle>>>,
    stop: Arc<AtomicBool>,
}

impl EventLoop {
    fn run(self) {
        while !self.stop.load(Ordering::SeqCst) {
            match self.session() {
                Ok(()) => {}
                Err(SessionEnd::Kicked) => continue,
                Err(SessionEnd::Lost) => {
                    let _ = self.control.send(Command::ConnectionLost);
                }
                Err(SessionEnd::Unavailable) => {}
            }
            if let Ok(mut guard) = self.stream.lock() {
                *guard = None;
            }
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            std::thread::park_timeout(RECONNECT_INTERVAL);
        }
    }

    /// One subscribed connection, until it ends.
    fn session(&self) -> Result<(), SessionEnd> {
        let client = Client::connect(&self.socket).map_err(|_| SessionEnd::Unavailable)?;
        let levels = self.want_levels.load(Ordering::SeqCst);
        let mut events = client.subscribe(levels).map_err(|_| SessionEnd::Lost)?;
        if let Ok(mut guard) = self.stream.lock() {
            *guard = Some(events.shutdown_handle());
        }
        // The preference may have changed before the handle was published.
        if self.want_levels.load(Ordering::SeqCst) != levels || self.stop.load(Ordering::SeqCst) {
            return Err(SessionEnd::Kicked);
        }
        let mut last = Levels::default();
        loop {
            match events.next(None) {
                Ok(Event::Levels { energy, bass, mid, treble, beat }) => {
                    let now = Levels { energy, bass, mid, treble, beat };
                    if now.differs_from(&last) {
                        last = now;
                        self.out.send(WorkerMsg::Levels(now));
                    }
                }
                Ok(event) => self.out.send(WorkerMsg::Event(event)),
                Err(_) => {
                    if self.stop.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    // A changed level preference shuts the stream down on purpose.
                    if self.want_levels.load(Ordering::SeqCst) != levels {
                        return Err(SessionEnd::Kicked);
                    }
                    return Err(SessionEnd::Lost);
                }
            }
        }
    }
}

enum SessionEnd {
    /// The daemon is not there.
    Unavailable,
    /// The connection broke.
    Lost,
    /// We closed it to resubscribe.
    Kicked,
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonolux_core::config::Mode;
    use sonolux_core::ipc::UnixListener;
    use sonolux_core::ipc::{
        read_message, write_message, AudioState, ClientMessage, InstanceStatus, ServerMessage,
    };
    use std::io::{BufRead, BufReader};
    use std::time::Instant;

    fn status() -> StatusInfo {
        StatusInfo {
            version: "test".into(),
            pid: 1,
            uptime_secs: 0,
            audio_backend: "synthetic".into(),
            audio_device: "test".into(),
            audio_state: AudioState::Playing,
            platform: "headless".into(),
            compositor: "none".into(),
            graphics: None,
            instances: vec![InstanceStatus {
                name: "desktop".into(),
                mode: Mode::Desktop,
                outputs: vec!["DP-1".into()],
                preset: "bars".into(),
                params: vec![],
                palette: "preset".into(),
                paused: false,
                idle: false,
                fps: 60.0,
                opacity: 1.0,
                allow_opaque_presets: false,
                anchor: None,
                problem: None,
                layer: None,
                background: None,
                background_error: None,
                kept: false,
                config: None,
            }],
        }
    }

    /// A tiny daemon: answers every request, pushes a few events to subscribers.
    fn serve(listener: UnixListener, requests: Sender<Request>) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let requests = requests.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                while let Ok(Some(msg)) = read_message::<_, ClientMessage>(&mut reader) {
                    let _ = requests.send(msg.request.clone());
                    let response = match &msg.request {
                        Request::Ping => Response::Pong { version: "9.9".into() },
                        Request::Status => Response::Status(status()),
                        Request::ListPresets => Response::Presets(vec![]),
                        Request::ListPalettes => Response::Palettes(vec![]),
                        Request::ListOutputs => Response::Outputs(vec![]),
                        Request::SetPreset { preset, .. } if preset == "nope" => Response::Error {
                            kind: sonolux_core::ipc::ErrorKind::NotFound,
                            message: "no preset \"nope\"".into(),
                        },
                        _ => Response::Ok,
                    };
                    write_message(&mut writer, &ServerMessage::response(msg.id, response)).unwrap();
                    if let Request::Subscribe { levels } = msg.request {
                        let ev = Event::PresetChanged { instance: "desktop".into(), preset: "aurora".into() };
                        write_message(&mut writer, &ServerMessage::event(ev)).unwrap();
                        if levels {
                            for i in 0..3 {
                                let l = Event::Levels {
                                    energy: 0.1 * i as f32,
                                    bass: 0.5,
                                    mid: 0.2,
                                    treble: 0.1,
                                    beat: 0.0,
                                };
                                write_message(&mut writer, &ServerMessage::event(l)).unwrap();
                            }
                        }
                    }
                }
                let _ = reader.fill_buf();
            });
        }
    }

    fn wait_for(rx: &Receiver<WorkerMsg>, mut pred: impl FnMut(&WorkerMsg) -> bool) -> Vec<WorkerMsg> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            if let Ok(msg) = rx.recv_timeout(Duration::from_millis(50)) {
                let hit = pred(&msg);
                seen.push(msg);
                if hit {
                    return seen;
                }
            }
        }
        panic!("timed out; saw {seen:#?}");
    }

    fn temp_socket(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sonolux-gui-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sock");
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn connects_fetches_and_reports_events() {
        let path = temp_socket("connect");
        let listener = UnixListener::bind(&path).unwrap();
        let (req_tx, _req_rx) = mpsc::channel();
        std::thread::spawn(move || serve(listener, req_tx));

        let (worker, rx) = Worker::spawn(path.clone(), || {}).unwrap();
        let seen = wait_for(&rx, |m| matches!(m, WorkerMsg::Status(_)));
        assert!(seen.contains(&WorkerMsg::Connected { version: "9.9".into() }));
        assert!(seen.iter().any(|m| matches!(m, WorkerMsg::Presets(_))));
        // The event connection runs in parallel: its first event may come before or after the status.
        let is_event = |m: &WorkerMsg| matches!(m, WorkerMsg::Event(Event::PresetChanged { .. }));
        if !seen.iter().any(is_event) {
            wait_for(&rx, is_event);
        }

        // Levels are only streamed once asked for.
        worker.set_levels(true);
        wait_for(&rx, |m| matches!(m, WorkerMsg::Levels(l) if l.bass == 0.5));

        // Remote errors are reported with their message and keep the connection.
        worker.request(Request::SetPreset { instance: None, preset: "nope".into() }, "switch preset");
        let seen = wait_for(&rx, |m| matches!(m, WorkerMsg::Failed { .. }));
        assert!(seen
            .iter()
            .any(|m| matches!(m, WorkerMsg::Failed { message, .. } if message.contains("nope"))));
        worker.request(Request::Next { instance: None }, "next");
        let seen = wait_for(&rx, |m| matches!(m, WorkerMsg::Status(_)));
        assert!(seen.contains(&WorkerMsg::Done { label: "next".into() }));
        assert!(!seen.iter().any(|m| matches!(m, WorkerMsg::Disconnected { .. })));
        drop(worker);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reports_missing_daemon_and_reconnects() {
        let path = temp_socket("reconnect");
        let (worker, rx) = Worker::spawn(path.clone(), || {}).unwrap();
        let seen = wait_for(&rx, |m| matches!(m, WorkerMsg::Disconnected { .. }));
        assert!(seen
            .iter()
            .any(|m| matches!(m, WorkerMsg::Disconnected { reason } if reason.contains("isn't running"))));

        // Requests while disconnected fail politely instead of blocking.
        worker.request(Request::Next { instance: None }, "next");
        wait_for(&rx, |m| matches!(m, WorkerMsg::Failed { label, .. } if label == "next"));

        // The daemon appears: the worker connects on its own.
        let listener = UnixListener::bind(&path).unwrap();
        let (req_tx, _req_rx) = mpsc::channel();
        std::thread::spawn(move || serve(listener, req_tx));
        worker.send(Command::ReconnectNow);
        wait_for(&rx, |m| matches!(m, WorkerMsg::Connected { .. }));
        drop(worker);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn follow_ups_match_request_kinds() {
        assert_eq!(follow_up(&Request::Status), FollowUp::None);
        assert_eq!(follow_up(&Request::ReloadConfig), FollowUp::All);
        assert_eq!(follow_up(&Request::Next { instance: None }), FollowUp::Status);
        assert_eq!(follow_up(&Request::StopInstance { name: "x".into() }), FollowUp::Status);
    }

    #[test]
    fn small_level_changes_are_ignored() {
        let a = Levels { energy: 0.5, ..Levels::default() };
        assert!(!a.differs_from(&Levels { energy: 0.501, ..a }));
        assert!(a.differs_from(&Levels { energy: 0.52, ..a }));
    }
}
