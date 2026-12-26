//! The daemon's control protocol.
//!
//! Transport: a Unix stream socket at [`crate::paths::socket_path`], carrying
//! newline-delimited JSON. A client sends [`ClientMessage`]s; the daemon
//! answers each with exactly one [`ServerMessage`] carrying the same `id` and a
//! `response`. After a [`Request::Subscribe`], the daemon also pushes
//! [`ServerMessage`]s with an `event` and no `id`.
//!
//! The protocol is versioned by [`PROTOCOL_VERSION`]; unknown fields are
//! ignored so minor additions stay compatible.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Local stream sockets. Windows 10 and later have the same kind.
#[cfg(unix)]
pub use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
pub use uds_windows::{UnixListener, UnixStream};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::{GpuMode, InstanceConfig, Mode};
use crate::output::OutputInfo;
use crate::preset::{Category, Cost, ParamSpec, ParamValue};

/// Current protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Longest accepted line, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// How long a [`Client`] waits for an answer. Longer than the daemon's own
/// 10 s limit for the main loop, so a slow daemon answers with an error
/// message instead of the client giving up first.
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);

/// The error message of a request that reached the daemon as its main loop
/// ended (it quits or restarts in place); the request was not carried out.
pub const SHUTTING_DOWN: &str = "the daemon is shutting down";

/// IPC failures.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    /// No daemon is listening.
    #[error("the Sonolux daemon is not running (nothing answers on {0})")]
    NotRunning(String),
    /// Socket I/O failed. (The I/O error is part of the message, not a
    /// separate `source`, so error chains do not print it twice.)
    #[error("IPC I/O error: {0}")]
    Io(std::io::Error),
    /// A message could not be encoded or decoded.
    #[error("IPC protocol error: {0}")]
    Protocol(String),
    /// The daemon did not answer within the timeout.
    #[error("the Sonolux daemon did not answer in time")]
    Timeout,
    /// The socket is served by a process of another user.
    #[error(
        "refusing to talk to {path}: it is served by another user (uid {uid}); \
         check XDG_RUNTIME_DIR, SONOLUX_SOCKET and --socket"
    )]
    Untrusted {
        /// Socket path.
        path: String,
        /// The other process's user id.
        uid: u32,
    },
    /// The daemon answered with an error.
    #[error("{message}")]
    Remote {
        /// Error category.
        kind: ErrorKind,
        /// Human-readable message.
        message: String,
    },
    /// The connection closed.
    #[error("the daemon closed the connection")]
    Closed,
}

/// A command for the daemon. `instance: None` means "all running instances".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Liveness check.
    Ping,
    /// Overall status.
    Status,
    /// All presets with metadata.
    ListPresets,
    /// All palettes.
    ListPalettes,
    /// Running instances.
    ListInstances,
    /// Monitors.
    ListOutputs,
    /// Switch preset.
    SetPreset {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
        /// Preset id.
        preset: String,
    },
    /// Keep the visualization showing now (no automatic changes; switching
    /// by hand keeps the new one), or with `keep: false` let the playlist
    /// rotate again. Saving it in the config file is up to the client.
    Keep {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
        /// Keep (`true`) or rotate again (`false`).
        keep: bool,
    },
    /// Next preset in the playlist.
    Next {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
    },
    /// Previous preset.
    Previous {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
    },
    /// A random preset.
    Random {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
    },
    /// Set a parameter of the current preset.
    SetParam {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
        /// Parameter id.
        name: String,
        /// New value.
        value: ParamValue,
    },
    /// Override the palette (`"preset"`, `"auto"`, `"accent"` or an id).
    SetPalette {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
        /// Palette selector.
        palette: String,
    },
    /// Pause rendering (surfaces stay, frozen or hidden).
    Pause {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
    },
    /// Resume rendering.
    Resume {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
    },
    /// Toggle pause.
    TogglePause {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
    },
    /// Change opacity 0..1.
    SetOpacity {
        /// Target instance.
        #[serde(default)]
        instance: Option<String>,
        /// Opacity.
        opacity: f32,
    },
    /// Start (or update) a [`crate::config::Mode::Stream`] instance and
    /// answer with its PipeWire node once it can be connected to
    /// ([`Response::Stream`]). An instance of that name that already
    /// streams is updated: its size, pinned preset and background picture
    /// follow `instance` (a new size gives a new node).
    OpenStream {
        /// The instance (its mode is set to `stream`).
        instance: Box<crate::config::InstanceConfig>,
        /// Palette selector to use, if any.
        #[serde(default)]
        palette: Option<String>,
        /// Process the stream belongs to: when it ends, the instance stops.
        #[serde(default)]
        owner: Option<u32>,
        /// Stop the instance when no `OpenStream` for it came for this
        /// many seconds (its viewer sends one now and then while it lives).
        #[serde(default)]
        expire: Option<u32>,
    },
    /// Set or remove instances' background image (a path or
    /// `"wallpaper"`; `None` removes it). This changes the running
    /// instances only; the CLI and the control panel save configured
    /// instances to the config file instead.
    SetBackground {
        /// Target instance (`None`: every desktop-mode instance).
        #[serde(default)]
        instance: Option<String>,
        /// The image, `None` for none.
        #[serde(default)]
        image: Option<String>,
        /// How it fills the visualizer (unchanged when absent).
        #[serde(default)]
        fit: Option<crate::config::BackgroundFit>,
    },
    /// Move desktop-mode instances to another stacking layer ("on top",
    /// "on the desktop"...). Their surfaces are recreated at once; the
    /// choice lasts until the instance stops, also across `reload`.
    SetLayer {
        /// Target instance (`None`: every desktop-mode instance).
        #[serde(default)]
        instance: Option<String>,
        /// The layer.
        layer: crate::config::Layer,
    },
    /// Start a new instance.
    StartInstance {
        /// Its configuration (name must be unique).
        instance: InstanceConfig,
    },
    /// Change a running desktop instance in place: placement, size, layer,
    /// opacity, halo, click-through and the rest of `instance` (found by its
    /// `name`). Surfaces are recreated only when the placement changed; if
    /// the new ones cannot be shown, the previous settings are restored and
    /// an error is returned. Answered with an `unknown variant` error by
    /// daemons older than this request.
    UpdateInstance {
        /// The new configuration; `name` picks the instance, `mode` must
        /// stay the same.
        instance: InstanceConfig,
        /// The config file now holds the instance with these settings (the
        /// client saved it there), or no longer holds it. Keeps the daemon's
        /// idea of which instances come from the file right, so a later
        /// reload neither undoes the edit nor stops the instance.
        saved: bool,
    },
    /// Stop (close) an instance.
    StopInstance {
        /// Instance name.
        name: String,
    },
    /// Open a full-screen visualizer.
    OpenFullscreen {
        /// Output selector (default: primary).
        #[serde(default)]
        output: Option<String>,
        /// Preset (default: playlist).
        #[serde(default)]
        preset: Option<String>,
    },
    /// Re-read the config file and apply it.
    ReloadConfig,
    /// Re-scan preset directories (picks up edited shaders).
    ReloadPresets,
    /// Receive [`Event`]s on this connection from now on.
    Subscribe {
        /// Also stream audio levels (~15 Hz) for meters.
        #[serde(default)]
        levels: bool,
    },
    /// How much CPU time the visualizer used over the last days, by hour
    /// and visualization (see [`crate::usage`]). Answered with an `unknown
    /// variant` error by daemons older than this request.
    Usage,
    /// Shut the daemon down.
    Quit,
}

/// Error categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Unknown preset, instance, output, parameter...
    NotFound,
    /// Bad value.
    InvalidArgument,
    /// Not possible in this session (e.g. no layer-shell and no XWayland).
    Unsupported,
    /// Something broke inside the daemon.
    Internal,
}

/// Preset metadata for listings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresetInfo {
    /// Id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Description.
    pub description: String,
    /// Author.
    pub author: String,
    /// Family.
    pub category: Category,
    /// Tags.
    pub tags: Vec<String>,
    /// Works as a transparent desktop layer.
    pub transparent: bool,
    /// GPU cost hint.
    pub cost: Cost,
    /// Parameters.
    pub params: Vec<ParamSpec>,
    /// `"builtin"` or the directory it was loaded from.
    pub origin: String,
    /// The preset's suggested palette id (`[defaults] palette`), used by the
    /// GUI for placeholder thumbnails. Absent from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<String>,
    /// In the built-in selection the playlist uses by default (for desktop
    /// layers, or for windows and full screen). Absent from older daemons.
    #[serde(default)]
    pub curated: bool,
}

impl PresetInfo {
    /// Everything in `library`, in its order.
    pub fn list(library: &crate::preset::PresetLibrary) -> Vec<Self> {
        library
            .iter()
            .map(|p| Self { curated: library.is_curated(&p.manifest.id), ..Self::from_preset(p) })
            .collect()
    }

    /// Build from a loaded preset.
    pub fn from_preset(p: &crate::preset::Preset) -> Self {
        let m = &p.manifest;
        Self {
            id: m.id.clone(),
            name: m.name.clone(),
            description: m.description.clone(),
            author: m.author.clone(),
            category: m.category,
            tags: m.tags.clone(),
            transparent: m.transparent,
            cost: m.cost,
            params: m.params.clone(),
            origin: match &p.origin {
                crate::preset::PresetOrigin::Builtin => "builtin".into(),
                crate::preset::PresetOrigin::User(path) => path.display().to_string(),
            },
            palette: m.defaults.palette.clone(),
            curated: false,
        }
    }
}

/// Palette metadata for listings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaletteInfo {
    /// Id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Eight evenly spaced sample colours (`#rrggbb`) for swatches.
    pub swatch: Vec<String>,
}

impl PaletteInfo {
    /// Build from a palette (eight evenly spaced swatch colours).
    pub fn from_palette(p: &crate::palette::Palette) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            swatch: (0..8).map(|i| p.sample(i as f32 / 7.0).to_hex()).collect(),
        }
    }
}

/// State of a running instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstanceStatus {
    /// Name.
    pub name: String,
    /// Mode.
    pub mode: Mode,
    /// Outputs it is shown on.
    pub outputs: Vec<String>,
    /// Current preset id.
    pub preset: String,
    /// Current parameter values.
    pub params: Vec<(String, ParamValue)>,
    /// Palette selector in effect.
    pub palette: String,
    /// Paused by the user.
    pub paused: bool,
    /// Idle because of silence or occlusion.
    pub idle: bool,
    /// Measured frames per second (0 when idle).
    pub fps: f32,
    /// Opacity.
    pub opacity: f32,
    /// Desktop mode: opaque (not desktop-ready) presets are allowed
    /// (`allow_opaque_presets`). Absent from older daemons.
    #[serde(default)]
    pub allow_opaque_presets: bool,
    /// Desktop mode: where it sits on its output(s). Absent from older daemons.
    #[serde(default)]
    pub anchor: Option<crate::config::Anchor>,
    /// Why it shows nothing (its surfaces could not draw), if so. Absent
    /// from older daemons.
    #[serde(default)]
    pub problem: Option<String>,
    /// Desktop mode: its stacking layer ("on top", "on the desktop"...).
    /// Absent from older daemons.
    #[serde(default)]
    pub layer: Option<crate::config::Layer>,
    /// Its background image (path or `"wallpaper"`) and fit.
    /// Absent from older daemons and without an image.
    #[serde(default)]
    pub background: Option<(String, crate::config::BackgroundFit)>,
    /// Why the background image cannot be shown, if so. Absent from older
    /// daemons.
    #[serde(default)]
    pub background_error: Option<String>,
    /// The visualization is kept: the playlist does not change it (see
    /// [`Request::Keep`]). Absent from older daemons.
    #[serde(default)]
    pub kept: bool,
    /// Desktop mode: the instance's settings in effect (what
    /// [`Request::UpdateInstance`] changes). Absent from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Box<InstanceConfig>>,
}

/// Audio capture state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum AudioState {
    /// Capturing and hearing sound.
    Playing,
    /// Capturing, but silent.
    Silent,
    /// Trying to (re)connect to the sound server.
    Connecting,
    /// Capture failed.
    Error(String),
    /// Capture is stopped because every visualizer is paused (nothing
    /// needs audio); it restarts as soon as one resumes.
    Paused,
}

/// Daemon status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusInfo {
    /// Daemon version.
    pub version: String,
    /// Process id.
    pub pid: u32,
    /// Seconds since start.
    pub uptime_secs: u64,
    /// Audio backend in use.
    pub audio_backend: String,
    /// Audio device/source in use.
    pub audio_device: String,
    /// Audio state.
    pub audio_state: AudioState,
    /// Platform backend in use (`wayland-layer-shell`, `x11`, `winit-wayland`...).
    pub platform: String,
    /// Detected compositor / window manager.
    pub compositor: String,
    /// How the visualizer draws. Absent from older and headless daemons.
    #[serde(default)]
    pub graphics: Option<Box<GraphicsStatus>>,
    /// Instances.
    pub instances: Vec<InstanceStatus>,
}

/// How the visualizer draws (`render.gpu` and what came of it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphicsStatus {
    /// The mode asked for (`render.gpu` or `--gpu`).
    pub requested: GpuMode,
    /// The mode this process runs in: `auto` (the compositor's GPU) or
    /// `software`. Differs from `requested` after a fall-back.
    pub active: GpuMode,
    /// The OpenGL renderer the driver reports (`GL_RENDERER`); absent
    /// until a surface has been created.
    pub renderer: Option<String>,
    /// Whether that renderer runs on the CPU.
    pub software: bool,
    /// What went wrong with the GPU (why the visualizer fell back to
    /// software rendering), or why it cannot draw at all.
    pub problem: Option<String>,
}

/// Reply to a [`Request`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    /// Done.
    Ok,
    /// Reply to [`Request::Ping`].
    Pong {
        /// Daemon version.
        version: String,
    },
    /// Reply to [`Request::Status`].
    Status(StatusInfo),
    /// Reply to [`Request::ListPresets`].
    Presets(Vec<PresetInfo>),
    /// Reply to [`Request::ListPalettes`].
    Palettes(Vec<PaletteInfo>),
    /// Reply to [`Request::ListInstances`].
    Instances(Vec<InstanceStatus>),
    /// Reply to [`Request::ListOutputs`].
    Outputs(Vec<OutputInfo>),
    /// Reply to [`Request::ReloadConfig`]: the new config is in effect,
    /// except for the listed keys, which need a restart of the daemon
    /// (for example `render.vsync`).
    Reloaded {
        /// Config keys whose new value only applies after a restart.
        restart_needed: Vec<String>,
    },
    /// Reply to [`Request::OpenStream`]: the stream is ready for a
    /// consumer to connect to.
    Stream(StreamInfo),
    /// Reply to [`Request::Usage`].
    Usage(Box<crate::usage::UsageReport>),
    /// The request failed.
    Error {
        /// Category.
        kind: ErrorKind,
        /// Message for humans.
        message: String,
    },
}

/// A stream instance ready to be connected to ([`Response::Stream`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamInfo {
    /// Instance name.
    pub instance: String,
    /// PipeWire node id (connect to it, or better to `serial`).
    pub node: u32,
    /// PipeWire `object.serial` of the node, when known (never reused,
    /// unlike node ids).
    #[serde(default)]
    pub serial: Option<u64>,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
}

/// Pushed to subscribed clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// An instance switched preset.
    PresetChanged {
        /// Instance.
        instance: String,
        /// New preset id.
        preset: String,
    },
    /// An instance started.
    InstanceStarted {
        /// Instance.
        instance: String,
    },
    /// An instance stopped.
    InstanceStopped {
        /// Instance.
        instance: String,
    },
    /// Pause state changed.
    PausedChanged {
        /// Instance.
        instance: String,
        /// New state.
        paused: bool,
    },
    /// An instance's palette selector changed.
    PaletteChanged {
        /// Instance.
        instance: String,
        /// New selector (`"preset"`, `"auto"`, `"accent"`, `"#rrggbb"` or an id).
        palette: String,
    },
    /// An instance's opacity changed.
    OpacityChanged {
        /// Instance.
        instance: String,
        /// New opacity 0..1.
        opacity: f32,
    },
    /// A parameter of an instance's current preset changed.
    ParamChanged {
        /// Instance.
        instance: String,
        /// Parameter id.
        name: String,
        /// New value (after coercion to the parameter's kind and range).
        value: ParamValue,
    },
    /// Config was reloaded.
    ConfigReloaded,
    /// Audio levels (only with `Subscribe { levels: true }`).
    Levels {
        /// Overall energy 0..1.
        energy: f32,
        /// Bass 0..1.
        bass: f32,
        /// Mids 0..1.
        mid: f32,
        /// Treble 0..1.
        treble: f32,
        /// Beat pulse 0..1.
        beat: f32,
    },
    /// The daemon is exiting.
    ShuttingDown,
}

/// Client → daemon envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientMessage {
    /// Protocol version.
    pub v: u32,
    /// Correlation id, echoed in the response.
    pub id: u64,
    /// The request.
    pub request: Request,
}

/// Daemon → client envelope: either a response (with `id`) or an event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerMessage {
    /// Protocol version.
    pub v: u32,
    /// Correlation id of the request this answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// Response payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Response>,
    /// Event payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<Event>,
}

impl ServerMessage {
    /// A response envelope.
    pub fn response(id: u64, response: Response) -> Self {
        Self { v: PROTOCOL_VERSION, id: Some(id), response: Some(response), event: None }
    }

    /// An event envelope.
    pub fn event(event: Event) -> Self {
        Self { v: PROTOCOL_VERSION, id: None, response: None, event: Some(event) }
    }
}

impl From<std::io::Error> for IpcError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => Self::Timeout,
            _ => Self::Io(e),
        }
    }
}

/// Write one message as a JSON line and flush.
pub fn write_message<W: Write, T: Serialize>(w: &mut W, msg: &T) -> Result<(), IpcError> {
    let mut line = serde_json::to_vec(msg).map_err(|e| IpcError::Protocol(e.to_string()))?;
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()?;
    Ok(())
}

/// Read one JSON-line message. `Ok(None)` on clean end of stream. Blank
/// lines are skipped; a line over [`MAX_MESSAGE_BYTES`] is discarded up to
/// its newline and reported as one error. Long-lived readers should keep a
/// [`LineReader`] instead, which also survives read timeouts mid-line.
pub fn read_message<R: BufRead, T: DeserializeOwned>(r: &mut R) -> Result<Option<T>, IpcError> {
    let mut reader = LineReader::new(r);
    let result = reader.read_message();
    // Finish skipping an oversized line so the stream stays in sync.
    reader.skip_rest_of_line()?;
    result
}

/// The error for an over-long line.
fn too_large() -> IpcError {
    IpcError::Protocol(format!("message too large (limit {MAX_MESSAGE_BYTES} bytes per line)"))
}

/// Splits a byte stream into newline-delimited messages.
///
/// * A line longer than [`MAX_MESSAGE_BYTES`] yields exactly one error; the
///   rest of it is discarded and reading resumes at the next newline, so a
///   crafted tail is never taken for a request.
/// * Blank lines are ignored.
/// * A read timeout (or `EINTR`) in the middle of a line keeps what was read,
///   so the next call continues the same line.
#[derive(Debug)]
pub struct LineReader<R> {
    inner: R,
    buf: Vec<u8>,
    discarding: bool,
}

impl<R: BufRead> LineReader<R> {
    /// Wrap a buffered reader.
    pub fn new(inner: R) -> Self {
        Self { inner, buf: Vec::new(), discarding: false }
    }

    /// The wrapped reader.
    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    /// The next non-blank line without its newline; `Ok(None)` at end of stream.
    pub fn read_line(&mut self) -> Result<Option<Vec<u8>>, IpcError> {
        loop {
            let available = match self.inner.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if available.is_empty() {
                self.discarding = false;
                let line = std::mem::take(&mut self.buf);
                return Ok((!line.trim_ascii().is_empty()).then_some(line));
            }
            let newline = available.iter().position(|&b| b == b'\n');
            let chunk = newline.unwrap_or(available.len());
            let used = newline.map_or(chunk, |i| i + 1);
            if self.discarding {
                self.inner.consume(used);
                self.discarding = newline.is_none();
                continue;
            }
            if self.buf.len() + chunk > MAX_MESSAGE_BYTES {
                self.buf.clear();
                self.inner.consume(used);
                self.discarding = newline.is_none();
                return Err(too_large());
            }
            self.buf.extend_from_slice(&available[..chunk]);
            self.inner.consume(used);
            if newline.is_some() {
                let line = std::mem::take(&mut self.buf);
                if !line.trim_ascii().is_empty() {
                    return Ok(Some(line));
                }
            }
        }
    }

    /// If an oversized line is being discarded, consume it up to and
    /// including its newline (or the end of the stream) now.
    fn skip_rest_of_line(&mut self) -> Result<(), IpcError> {
        while self.discarding {
            let available = match self.inner.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if available.is_empty() {
                self.discarding = false;
                break;
            }
            let newline = available.iter().position(|&b| b == b'\n');
            let used = newline.map_or(available.len(), |i| i + 1);
            self.inner.consume(used);
            self.discarding = newline.is_none();
        }
        Ok(())
    }

    /// The next message; `Ok(None)` at end of stream.
    pub fn read_message<T: DeserializeOwned>(&mut self) -> Result<Option<T>, IpcError> {
        match self.read_line()? {
            None => Ok(None),
            Some(line) => {
                serde_json::from_slice(&line).map(Some).map_err(|e| IpcError::Protocol(e.to_string()))
            }
        }
    }
}

/// The user id of the process at the other end of a Unix socket (`SO_PEERCRED`).
#[cfg(unix)]
pub fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the fd is valid while `stream` lives; getsockopt writes at most
    // `len` bytes into `cred`, a correctly sized and aligned `ucred`.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if rc == 0 {
        Ok(cred.uid)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Windows does not say who is at the other end. It checks the permissions of
/// the socket's file on connecting instead, and that file is in a folder only
/// this user can open ([`crate::paths::runtime_dir`]).
#[cfg(windows)]
pub fn peer_uid(_stream: &UnixStream) -> std::io::Result<u32> {
    Ok(crate::paths::current_uid())
}

/// Whether a peer with user id `uid` may be trusted: ourselves, or root.
pub fn is_trusted_uid(uid: u32) -> bool {
    uid == crate::paths::current_uid() || uid == 0
}

/// Blocking IPC client, shared by the CLI and the GUI.
///
/// Requests wait at most [`CLIENT_TIMEOUT`] (see [`Client::set_timeout`]).
/// Events that arrive on a subscribed client while a request waits for its
/// answer are kept for [`Client::next_event`]. For a connection that only
/// listens to events, use [`Client::subscribe`].
#[derive(Debug)]
pub struct Client {
    path: std::path::PathBuf,
    reader: LineReader<BufReader<UnixStream>>,
    writer: Arc<UnixStream>,
    next_id: u64,
    timeout: Option<Duration>,
    pending: VecDeque<Event>,
    subscribed: bool,
}

impl Client {
    /// Connect to the daemon at `path` (see [`crate::paths::socket_path`]).
    /// Refuses a socket served by another user ([`IpcError::Untrusted`]).
    pub fn connect(path: &Path) -> Result<Self, IpcError> {
        let stream = UnixStream::connect(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                IpcError::NotRunning(path.display().to_string())
            }
            // Windows calls a missing folder "a dead network".
            _ if cfg!(windows) && std::fs::symlink_metadata(path).is_err() => {
                IpcError::NotRunning(path.display().to_string())
            }
            _ => IpcError::Io(e),
        })?;
        let uid = peer_uid(&stream)?;
        if !is_trusted_uid(uid) {
            return Err(IpcError::Untrusted { path: path.display().to_string(), uid });
        }
        stream.set_read_timeout(Some(CLIENT_TIMEOUT))?;
        Ok(Self {
            path: path.to_owned(),
            reader: LineReader::new(BufReader::new(stream.try_clone()?)),
            writer: Arc::new(stream),
            next_id: 1,
            timeout: Some(CLIENT_TIMEOUT),
            pending: VecDeque::new(),
            subscribed: false,
        })
    }

    /// Connect to the default socket.
    pub fn connect_default() -> Result<Self, IpcError> {
        Self::connect(&crate::paths::socket_path())
    }

    /// How long [`Client::request`] waits for an answer (`None`: forever).
    pub fn set_timeout(&mut self, timeout: Option<Duration>) {
        self.timeout = timeout;
    }

    fn read_server_message(&mut self, timeout: Option<Duration>) -> Result<ServerMessage, IpcError> {
        self.writer.set_read_timeout(timeout.filter(|t| !t.is_zero()))?;
        self.reader.read_message()?.ok_or(IpcError::Closed)
    }

    /// Send a request and wait for its response. A [`Response::Error`] is
    /// turned into [`IpcError::Remote`].
    ///
    /// A daemon that restarts in place keeps its socket, so a request that
    /// meets the old process on its way out (the connection closes without
    /// an answer, or the answer is [`SHUTTING_DOWN`]) was not carried out:
    /// it is sent once more on a new connection, which the new process
    /// answers. A daemon that really quit has closed its socket: then the
    /// original error stands.
    pub fn request(&mut self, request: Request) -> Result<Response, IpcError> {
        let first = self.request_once(request.clone());
        let retry = match &first {
            Err(IpcError::Closed) => true,
            Err(IpcError::Remote { kind: ErrorKind::Internal, message }) => message == SHUTTING_DOWN,
            _ => false,
        };
        if !retry || self.subscribed || matches!(request, Request::Subscribe { .. }) {
            return first;
        }
        match Self::connect(&self.path) {
            Ok(fresh) => {
                let timeout = self.timeout;
                *self = fresh;
                self.timeout = timeout;
                self.request_once(request)
            }
            Err(_) => first,
        }
    }

    fn request_once(&mut self, request: Request) -> Result<Response, IpcError> {
        let id = self.next_id;
        self.next_id += 1;
        write_message(&mut &*self.writer, &ClientMessage { v: PROTOCOL_VERSION, id, request })?;
        loop {
            let msg = self.read_server_message(self.timeout)?;
            if let Some(event) = msg.event {
                self.pending.push_back(event);
                continue;
            }
            if msg.id == Some(id) {
                return match msg.response {
                    Some(Response::Error { kind, message }) => Err(IpcError::Remote { kind, message }),
                    Some(r) => Ok(r),
                    None => Err(IpcError::Protocol("response without payload".into())),
                };
            }
        }
    }

    /// Block until the next pushed event (after [`Request::Subscribe`]).
    /// `timeout: None` waits forever; on timeout the result is
    /// [`IpcError::Timeout`] and the client stays usable.
    pub fn next_event(&mut self, timeout: Option<Duration>) -> Result<Event, IpcError> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(event);
        }
        loop {
            if let Some(event) = self.read_server_message(timeout)?.event {
                return Ok(event);
            }
        }
    }

    /// Turn this connection into an event stream: subscribe (with audio
    /// levels if `levels`) and return the stream once the daemon agreed.
    pub fn subscribe(mut self, levels: bool) -> Result<EventStream, IpcError> {
        self.request(Request::Subscribe { levels })?;
        self.subscribed = true;
        let shutdown = ShutdownHandle(self.writer.clone());
        Ok(EventStream { client: self, shutdown })
    }
}

/// Events pushed by the daemon on a subscribed connection (see
/// [`Client::subscribe`]).
#[derive(Debug)]
pub struct EventStream {
    client: Client,
    shutdown: ShutdownHandle,
}

impl EventStream {
    /// The next event. `timeout: None` waits forever; a timeout gives
    /// [`IpcError::Timeout`], the end of the connection [`IpcError::Closed`].
    pub fn next(&mut self, timeout: Option<Duration>) -> Result<Event, IpcError> {
        self.client.next_event(timeout)
    }

    /// A handle that ends a blocking [`EventStream::next`] from another thread.
    pub fn shutdown_handle(&self) -> ShutdownHandle {
        self.shutdown.clone()
    }
}

/// Closes an [`EventStream`]'s connection from any thread; the stream's
/// pending and future `next` calls then return [`IpcError::Closed`].
#[derive(Debug, Clone)]
pub struct ShutdownHandle(Arc<UnixStream>);

impl ShutdownHandle {
    /// Close the connection (idempotent).
    pub fn shutdown(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
        #[cfg(windows)]
        crate::windows::cancel_io(&*self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_json_shape_is_stable() {
        let msg = ClientMessage {
            v: 1,
            id: 7,
            request: Request::SetPreset { instance: None, preset: "aurora".into() },
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(
            json,
            r#"{"v":1,"id":7,"request":{"type":"set_preset","instance":null,"preset":"aurora"}}"#
        );
        let minimal: ClientMessage =
            serde_json::from_str(r#"{"v":1,"id":1,"request":{"type":"next"}}"#).unwrap();
        assert_eq!(minimal.request, Request::Next { instance: None });
        let layer: ClientMessage =
            serde_json::from_str(r#"{"v":1,"id":2,"request":{"type":"set_layer","layer":"desktop"}}"#)
                .unwrap();
        assert_eq!(layer.request, Request::SetLayer { instance: None, layer: crate::config::Layer::Bottom });
    }

    #[test]
    fn usage_round_trips() {
        let msg: ClientMessage =
            serde_json::from_str(r#"{"v":1,"id":3,"request":{"type":"usage"}}"#).unwrap();
        assert_eq!(msg.request, Request::Usage);
        let report = crate::usage::UsageReport { cpus: 8, software: true, at: 5, ..Default::default() };
        let text = serde_json::to_string(&Response::Usage(Box::new(report.clone()))).unwrap();
        assert!(text.starts_with(r#"{"type":"usage","data":{"#), "{text}");
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), Response::Usage(Box::new(report)));
        // Fields added later default.
        let old: Response = serde_json::from_str(r#"{"type":"usage","data":{"cpus":4}}"#).unwrap();
        assert!(matches!(old, Response::Usage(r) if r.cpus == 4 && r.slots.is_empty()));
    }

    #[test]
    fn framing_round_trips() {
        let mut buf = Vec::new();
        let sent =
            ServerMessage::event(Event::PresetChanged { instance: "desktop".into(), preset: "bars".into() });
        write_message(&mut buf, &sent).unwrap();
        write_message(&mut buf, &ServerMessage::response(3, Response::Ok)).unwrap();
        let mut r = std::io::Cursor::new(buf);
        let a: ServerMessage = read_message(&mut r).unwrap().unwrap();
        let b: ServerMessage = read_message(&mut r).unwrap().unwrap();
        assert_eq!(a, sent);
        assert_eq!(b.response, Some(Response::Ok));
        assert!(read_message::<_, ServerMessage>(&mut r).unwrap().is_none());
    }

    #[test]
    fn preset_info_palette_is_optional() {
        let json = r#"{"id":"a","name":"A","description":"","author":"x","category":"modern","tags":[],
            "transparent":true,"cost":"low","params":[],"origin":"builtin"}"#;
        let info: PresetInfo = serde_json::from_str(json).unwrap();
        assert_eq!(info.palette, None);
        let text = serde_json::to_string(&info).unwrap();
        assert!(!text.contains("palette"));
    }

    #[test]
    fn oversized_lines_give_one_error_then_resync() {
        let big = "x".repeat(3 * MAX_MESSAGE_BYTES);
        let tail = r#"{"v":1,"id":5,"request":{"type":"quit"}}"#;
        let ping = r#"{"v":1,"id":6,"request":{"type":"ping"}}"#;
        // The crafted tail of the long line must not run as a request.
        let input = format!("{big}{tail}\n\n   \n{ping}\n");
        let mut r = LineReader::new(std::io::BufReader::with_capacity(4096, input.as_bytes()));
        assert!(
            matches!(r.read_message::<ClientMessage>(), Err(IpcError::Protocol(m)) if m.contains("too large"))
        );
        let next: ClientMessage = r.read_message().unwrap().unwrap();
        assert_eq!(next.id, 6, "blank lines skipped, resynced at the next newline");
        assert!(r.read_message::<ClientMessage>().unwrap().is_none());

        // The free function behaves the same on a shared reader.
        let mut shared = std::io::BufReader::with_capacity(4096, input.as_bytes());
        assert!(read_message::<_, ClientMessage>(&mut shared).is_err());
        assert_eq!(read_message::<_, ClientMessage>(&mut shared).unwrap().unwrap().id, 6);

        // A line of exactly the limit is fine.
        let exact = format!("\"{}\"\n", "y".repeat(MAX_MESSAGE_BYTES - 2));
        let mut r = LineReader::new(exact.as_bytes());
        assert!(r.read_message::<String>().unwrap().is_some());
    }

    #[test]
    fn lines_survive_timeouts_in_the_middle() {
        /// Yields its chunks, with a timeout error between them.
        struct Choppy(Vec<&'static [u8]>, bool);
        impl std::io::Read for Choppy {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.1 = !self.1;
                if self.1 {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                let Some(chunk) = (!self.0.is_empty()).then(|| self.0.remove(0)) else { return Ok(0) };
                buf[..chunk.len()].copy_from_slice(chunk);
                Ok(chunk.len())
            }
        }
        let src = Choppy(vec![br#"{"v":1,"#, br#""event":{"type":"#, b"\"config_reloaded\"}}\n"], false);
        let mut r = LineReader::new(BufReader::new(src));
        let mut timeouts = 0;
        let msg: ServerMessage = loop {
            match r.read_message() {
                Ok(Some(m)) => break m,
                Err(IpcError::Timeout) => timeouts += 1,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(msg.event, Some(Event::ConfigReloaded));
        assert_eq!(timeouts, 3);
    }

    #[test]
    fn client_talks_to_a_server() {
        let dir = std::env::temp_dir().join(format!("sonolux-ipc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let msg: ClientMessage = read_message(&mut reader).unwrap().unwrap();
            assert_eq!(msg.request, Request::Ping);
            write_message(
                &mut writer,
                &ServerMessage::response(msg.id, Response::Pong { version: "x".into() }),
            )
            .unwrap();
        });
        let mut client = Client::connect(&path).unwrap();
        assert_eq!(client.request(Request::Ping).unwrap(), Response::Pong { version: "x".into() });
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_socket_and_no_folder_both_mean_not_running() {
        let dir = std::env::temp_dir().join(format!("sonolux-ipc-none-{}", std::process::id()));
        for path in [std::env::temp_dir().join("sonolux-no.sock"), dir.join("missing/s.sock")] {
            assert!(matches!(Client::connect(&path), Err(IpcError::NotRunning(_))), "{}", path.display());
        }
    }

    #[test]
    fn a_request_follows_a_daemon_that_restarts_in_place() {
        let dir = std::env::temp_dir().join(format!("sonolux-ipc-restart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let answer = |stream: &UnixStream, response: Option<Response>| {
            let msg: ClientMessage = read_message(&mut BufReader::new(stream)).unwrap().unwrap();
            if let Some(r) = response {
                write_message(&mut &*stream, &ServerMessage::response(msg.id, r)).unwrap();
            }
        };
        let server = std::thread::spawn(move || {
            let refused = Response::Error { kind: ErrorKind::Internal, message: SHUTTING_DOWN.into() };
            // First request: the old process refuses it on its way out; the
            // new one, on the same socket, answers the retry.
            answer(&listener.accept().unwrap().0, Some(refused));
            answer(&listener.accept().unwrap().0, Some(Response::Ok));
            // Second: the connection closes without an answer, then the retry.
            answer(&listener.accept().unwrap().0, None);
            answer(&listener.accept().unwrap().0, Some(Response::Ok));
            // Third: a daemon that really quits closes its socket first.
            let (last, _) = listener.accept().unwrap();
            drop(listener);
            answer(&last, None);
        });
        for _ in 0..2 {
            let mut client = Client::connect(&path).unwrap();
            assert_eq!(client.request(Request::Next { instance: None }).unwrap(), Response::Ok);
        }
        let mut client = Client::connect(&path).unwrap();
        let err = client.request(Request::Next { instance: None }).unwrap_err();
        assert!(matches!(err, IpcError::Closed), "{err:?}");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_streams_keep_early_events_and_can_be_shut_down() {
        let dir = std::env::temp_dir().join(format!("sonolux-ipc-events-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            assert_eq!(peer_uid(&stream).unwrap(), crate::paths::current_uid());
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let msg: ClientMessage = read_message(&mut reader).unwrap().unwrap();
            assert_eq!(msg.request, Request::Subscribe { levels: true });
            // An event that races ahead of the reply must not be lost.
            write_message(&mut writer, &ServerMessage::event(Event::ConfigReloaded)).unwrap();
            write_message(&mut writer, &ServerMessage::response(msg.id, Response::Ok)).unwrap();
            write_message(&mut writer, &ServerMessage::event(Event::ShuttingDown)).unwrap();
            // Wait for the client to hang up.
            let _ = read_message::<_, ClientMessage>(&mut reader);
        });
        let mut events = Client::connect(&path).unwrap().subscribe(true).unwrap();
        assert_eq!(events.next(None).unwrap(), Event::ConfigReloaded);
        assert_eq!(events.next(Some(Duration::from_secs(5))).unwrap(), Event::ShuttingDown);
        assert!(matches!(events.next(Some(Duration::from_millis(50))), Err(IpcError::Timeout)));
        let handle = events.shutdown_handle();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            handle.shutdown();
        });
        assert!(matches!(events.next(None), Err(IpcError::Closed)));
        stopper.join().unwrap();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
