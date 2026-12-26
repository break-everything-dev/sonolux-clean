//! User configuration (`$XDG_CONFIG_HOME/sonolux/config.toml`).
//!
//! Every field has a default, so a missing or empty file is a valid
//! configuration. Command-line flags override values loaded from the file.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::preset::ParamValue;

/// Errors raised while loading or saving configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read or written.
    #[error("cannot access config file {path}: {source}")]
    Io {
        /// File involved.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The file is not valid TOML or does not match the schema.
    #[error("invalid config file {path}: {source}")]
    Parse {
        /// File involved.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: Box<toml::de::Error>,
    },
    /// Serialising the configuration failed.
    #[error("cannot serialise config: {0}")]
    Serialize(#[from] toml::ser::Error),
    /// A value is out of range or inconsistent.
    #[error("invalid config value: {0}")]
    Invalid(String),
}

/// Complete Sonolux configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Without any `[[instance]]` table, start the default desktop instance.
    /// `false` starts nothing (removing the last instance sets it).
    pub default_instance: bool,
    /// Where audio comes from.
    pub audio: AudioConfig,
    /// How audio is analysed.
    pub analysis: AnalysisConfig,
    /// Rendering, efficiency and post-processing.
    pub render: RenderConfig,
    /// Which presets rotate and how.
    pub playlist: PlaylistConfig,
    /// What Sonolux records about itself.
    pub usage: UsageConfig,
    /// Visualizer instances started by the daemon (`[[instance]]` tables).
    #[serde(rename = "instance")]
    pub instances: Vec<InstanceConfig>,
    /// Per-preset parameter overrides: `[presets.aurora] speed = 1.2`.
    pub presets: BTreeMap<String, BTreeMap<String, ParamValue>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_instance: true,
            audio: AudioConfig::default(),
            analysis: AnalysisConfig::default(),
            render: RenderConfig::default(),
            playlist: PlaylistConfig::default(),
            usage: UsageConfig::default(),
            instances: Vec::new(),
            presets: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Load from `path`. A missing file yields the defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text).map_err(|e| match e {
                ConfigError::Parse { source, .. } => ConfigError::Parse { path: path.to_owned(), source },
                other => other,
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Io { path: path.to_owned(), source }),
        }
    }

    /// Parse from a TOML string and validate.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(text)
            .map_err(|e| ConfigError::Parse { path: PathBuf::new(), source: Box::new(e) })?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Serialise to pretty TOML.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Save to `path` without losing anything the user wrote: only the values
    /// that differ from what the file currently says are changed, so
    /// comments, formatting and unknown keys survive (see
    /// [`crate::config_edit`]). A missing file is created with just the
    /// non-default values. An existing file that is invalid is left untouched
    /// and reported. The write is atomic and follows a symlinked file.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(ConfigError::Io { path: path.to_owned(), source }),
        };
        let current = Self::from_toml(&text).map_err(|e| match e {
            ConfigError::Parse { source, .. } => ConfigError::Parse { path: path.to_owned(), source },
            other => other,
        })?;
        self.validate()?;
        let edit_error = |e: crate::config_edit::EditError| match e {
            crate::config_edit::EditError::Io(m) => {
                ConfigError::Io { path: path.to_owned(), source: std::io::Error::other(m) }
            }
            crate::config_edit::EditError::Invalid(m) => ConfigError::Invalid(m),
        };
        let merged = crate::config_edit::merge_into(&text, &current, self).map_err(edit_error)?;
        crate::config_edit::write_atomically(path, &merged).map_err(edit_error)
    }

    /// The configured instances, or a single default desktop instance when
    /// there is no table and [`Config::default_instance`] is on.
    pub fn effective_instances(&self) -> Vec<InstanceConfig> {
        if self.instances.is_empty() && self.default_instance {
            vec![InstanceConfig::default()]
        } else {
            self.instances.clone()
        }
    }

    /// Write out the implicit default instance, if that is what runs, so a
    /// change to the list does not silently drop it.
    pub fn make_instances_explicit(&mut self) {
        if self.instances.is_empty() {
            self.instances = self.effective_instances();
        }
    }

    /// Remove an instance. Removing the last one, the implicit default
    /// included, leaves none: nothing comes back in its place.
    pub fn remove_instance(&mut self, name: &str) {
        self.make_instances_explicit();
        let before = self.instances.len();
        self.instances.retain(|i| i.name != name);
        if self.instances.is_empty() && before > 0 {
            self.default_instance = false;
        }
    }

    /// Check ranges and consistency: the one gate every entry point uses
    /// (`config check`, `run`, `daemon`, `reload`, the GUI). Reports every
    /// problem at once.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let problems = self.problems();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(problems.join("; ")))
        }
    }

    /// Every out-of-range or inconsistent value, one message per problem
    /// (`"render.fps must be 1..=360, got 0"`). Empty when the config is valid.
    ///
    /// Floats must be finite: TOML accepts `nan` and `inf`, which would
    /// otherwise reach timers and GPU code.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Problems::default();
        let au = &self.audio;
        p.int("audio.sample_rate", au.sample_rate, SAMPLE_RATES);
        p.int("audio.fifo_sample_rate", au.fifo_sample_rate, SAMPLE_RATES);
        p.int("audio.latency_ms", au.latency_ms, LATENCY_MS);

        let a = &self.analysis;
        if !a.fft_size.is_power_of_two() || !FFT_SIZES.contains(&a.fft_size) {
            p.push(format!("analysis.fft_size must be a power of two in 256..=16384, got {}", a.fft_size));
        }
        let freqs_ok =
            p.float("analysis.min_freq", a.min_freq, FREQS) & p.float("analysis.max_freq", a.max_freq, FREQS);
        if freqs_ok && a.max_freq <= a.min_freq {
            p.push(format!(
                "analysis.max_freq ({}) must be above analysis.min_freq ({})",
                a.max_freq, a.min_freq
            ));
        }
        p.float("analysis.sensitivity", a.sensitivity, SENSITIVITY);
        p.float("analysis.attack", a.attack, UNIT);
        p.float("analysis.decay", a.decay, UNIT);
        p.float("analysis.beat_sensitivity", a.beat_sensitivity, BEAT_SENSITIVITY);
        p.float("analysis.music_time_reactivity", a.music_time_reactivity, REACTIVITY);
        p.float("analysis.silence_threshold_secs", a.silence_threshold_secs, SILENCE_THRESHOLD);

        let r = &self.render;
        p.int("render.fps", r.fps, FPS);
        p.int("render.desktop_fps", r.desktop_fps, FPS);
        p.float("render.render_scale", r.render_scale, RENDER_SCALE);
        p.float("render.silence_timeout", r.silence_timeout, DAY_SECS);
        p.float("render.idle_poll_hz", r.idle_poll_hz, IDLE_POLL_HZ);
        p.float("render.transition_secs", r.transition_secs, TRANSITION_SECS);
        if let Err(e) = r.palette.parse::<crate::palette::PaletteChoice>() {
            p.push(format!("render.palette: {e}"));
        }
        let post = &r.post;
        for (key, value, range) in [
            ("render.post.bloom", post.bloom, BLOOM),
            ("render.post.vignette", post.vignette, UNIT),
            ("render.post.grain", post.grain, UNIT),
            ("render.post.chromatic_aberration", post.chromatic_aberration, UNIT),
        ] {
            if let Some(v) = value {
                p.float(key, v, range);
            }
        }
        p.float("render.post.saturation", post.saturation, SATURATION);

        p.float("playlist.duration_secs", self.playlist.duration_secs, DAY_SECS);
        for id in self.playlist.presets.iter().chain(&self.playlist.exclude) {
            if id.trim().is_empty() {
                p.push("playlist: preset ids must not be empty".into());
            }
        }

        let mut names = std::collections::HashSet::new();
        for (i, inst) in self.instances.iter().enumerate() {
            if !names.insert(inst.name.as_str()) {
                p.push(format!("duplicate instance name {:?}", inst.name));
            }
            let label = if check_instance_name(&inst.name).is_ok() {
                format!("instance {:?}", inst.name)
            } else {
                format!("instance #{}", i + 1)
            };
            p.0.extend(inst.problems().into_iter().map(|e| format!("{label}: {e}")));
        }

        for (preset, params) in &self.presets {
            for (name, value) in params {
                if let ParamValue::Float(f) = value {
                    if !f.is_finite() {
                        p.push(format!("presets.{preset}.{name} must be a finite number, got {f}"));
                    }
                }
            }
        }
        p.0
    }
}

/// Valid range for sample rates, Hz.
const SAMPLE_RATES: (u32, u32) = (8_000, 192_000);
/// Valid range for the capture latency, ms.
const LATENCY_MS: (u32, u32) = (1, 1_000);
/// Valid FFT sizes (also powers of two).
const FFT_SIZES: std::ops::RangeInclusive<usize> = 256..=16_384;
/// Shown frequency range, Hz.
const FREQS: (f32, f32) = (1.0, 96_000.0);
/// Analyzer gain multiplier.
const SENSITIVITY: (f32, f32) = (0.01, 100.0);
/// Smoothing and post-processing strengths.
const UNIT: (f32, f32) = (0.0, 1.0);
/// Beat detector multiplier.
const BEAT_SENSITIVITY: (f32, f32) = (0.05, 20.0);
/// How strongly music speeds up `music_time`.
const REACTIVITY: (f32, f32) = (0.0, 4.0);
/// Seconds before the music counts as stopped.
const SILENCE_THRESHOLD: (f32, f32) = (0.0, 3_600.0);
/// Frame-rate cap.
const FPS: (u32, u32) = (1, 360);
/// Render resolution factor.
const RENDER_SCALE: (f32, f32) = (0.1, 2.0);
/// Timeouts and playlist durations: up to a day.
const DAY_SECS: (f32, f32) = (0.0, 86_400.0);
/// Idle poll rate, Hz.
const IDLE_POLL_HZ: (f32, f32) = (0.1, 60.0);
/// Transition length, seconds.
const TRANSITION_SECS: (f32, f32) = (0.0, 60.0);
/// Bloom strength.
const BLOOM: (f32, f32) = (0.0, 4.0);
/// Saturation multiplier.
const SATURATION: (f32, f32) = (0.0, 3.0);
/// Desktop margins, logical pixels.
const MARGIN: i32 = 10_000;
/// Largest pixel dimension of a desktop instance.
const MAX_PX: u32 = 16_384;

/// Collects validation messages.
#[derive(Debug, Default)]
struct Problems(Vec<String>);

impl Problems {
    fn push(&mut self, message: String) {
        self.0.push(message);
    }

    /// Check a float is finite and within `range` (inclusive); returns whether it is.
    fn float(&mut self, key: &str, value: f32, (lo, hi): (f32, f32)) -> bool {
        let ok = value.is_finite() && (lo..=hi).contains(&value);
        if !ok {
            self.push(format!("{key} must be a number from {lo} to {hi}, got {value}"));
        }
        ok
    }

    fn int(&mut self, key: &str, value: u32, (lo, hi): (u32, u32)) {
        if !(lo..=hi).contains(&value) {
            self.push(format!("{key} must be {lo}..={hi}, got {value}"));
        }
    }
}

/// Longest instance name.
pub const MAX_INSTANCE_NAME: usize = 64;

/// Check an instance name: 1 to 64 characters from `A-Z a-z 0-9 _ . -`,
/// starting with a letter or digit. Names appear in terminal output, logs,
/// Wayland layer namespaces and the GUI, so control characters and spaces
/// are refused everywhere (config file and IPC alike).
pub fn check_instance_name(name: &str) -> Result<(), String> {
    let valid_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    let printable: String = name.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect();
    if name.is_empty() {
        return Err("instance name is empty".into());
    }
    if name.len() > MAX_INSTANCE_NAME {
        return Err(format!("instance name {printable:?} is longer than {MAX_INSTANCE_NAME} characters"));
    }
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(valid_char) {
        return Err(format!(
            "instance name {printable:?} is not allowed: use letters, digits, '_', '.' and '-', \
             starting with a letter or digit"
        ));
    }
    Ok(())
}

/// Audio capture backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioBackendKind {
    /// Native PipeWire if available, else PulseAudio (which also works on
    /// PipeWire systems through pipewire-pulse). On Windows: `wasapi`.
    #[default]
    Auto,
    /// PulseAudio protocol (PulseAudio or pipewire-pulse).
    Pulse,
    /// Native PipeWire.
    Pipewire,
    /// What Windows is playing (WASAPI loopback; Windows only).
    Wasapi,
    /// Raw PCM from a named pipe (e.g. MPD's fifo output).
    Fifo,
    /// Decode an audio file (used by `sonolux render` and tests).
    File,
    /// Built-in generated test signal; no audio system needed.
    Synthetic,
}

/// Where audio comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Capture backend.
    pub backend: AudioBackendKind,
    /// Source/device name. `None` means "monitor of the default output", i.e.
    /// whatever is playing on the speakers.
    pub device: Option<String>,
    /// FIFO path for the `fifo` backend.
    pub fifo_path: PathBuf,
    /// Sample rate of FIFO data (FIFO carries no header).
    pub fifo_sample_rate: u32,
    /// Audio file for the `file` backend.
    pub file: Option<PathBuf>,
    /// Requested capture sample rate.
    pub sample_rate: u32,
    /// Requested capture latency in milliseconds (lower = snappier, more wakeups).
    pub latency_ms: u32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            backend: AudioBackendKind::Auto,
            device: None,
            fifo_path: PathBuf::from("/tmp/mpd.fifo"),
            fifo_sample_rate: 44_100,
            file: None,
            sample_rate: 48_000,
            latency_ms: 22,
        }
    }
}

/// How samples become an [`crate::audio::AudioFrame`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalysisConfig {
    /// FFT window size in samples (power of two).
    pub fft_size: usize,
    /// Lowest frequency shown, Hz.
    pub min_freq: f32,
    /// Highest frequency shown, Hz.
    pub max_freq: f32,
    /// Overall gain multiplier applied after automatic gain control.
    pub sensitivity: f32,
    /// Automatic gain control: keep visuals lively at any volume.
    pub auto_gain: bool,
    /// Rise smoothing 0..1 (0 = instant). Anything above 0 delays rising
    /// levels: 0.35 is a 30 ms time constant.
    pub attack: f32,
    /// Fall smoothing 0..1 (higher = slower fall).
    pub decay: f32,
    /// Beat detector sensitivity multiplier (higher = more beats).
    pub beat_sensitivity: f32,
    /// How strongly music energy speeds up `music_time` (0 = plain clock).
    pub music_time_reactivity: f32,
    /// Seconds below the noise floor before `silence` starts rising.
    pub silence_threshold_secs: f32,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            // With the low-latency window, 8192 samples resolve bass better
            // than a 4096-sample Hann window and still show a sound ~13 ms
            // after it arrives.
            fft_size: 8192,
            min_freq: 30.0,
            max_freq: 16_000.0,
            sensitivity: 1.5,
            auto_gain: true,
            // Instant rise: any rise smoothing delays what you see.
            attack: 0.0,
            decay: 0.5,
            beat_sensitivity: 0.75,
            music_time_reactivity: 1.0,
            silence_threshold_secs: 2.0,
        }
    }
}

/// Global post-processing settings (presets may suggest their own defaults).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostConfig {
    /// Bloom (glow) strength, 0 disables. `None` = use the preset's default.
    pub bloom: Option<f32>,
    /// Vignette strength 0..1 (opaque modes only).
    pub vignette: Option<f32>,
    /// Film grain strength 0..1.
    pub grain: Option<f32>,
    /// Chromatic aberration strength 0..1.
    pub chromatic_aberration: Option<f32>,
    /// Saturation multiplier (1 = unchanged).
    pub saturation: f32,
}

impl Default for PostConfig {
    fn default() -> Self {
        Self { bloom: None, vignette: None, grain: None, chromatic_aberration: None, saturation: 1.0 }
    }
}

/// Rendering, efficiency and look.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderConfig {
    /// Which processor draws: the compositor's GPU (`auto`) or the CPU
    /// (`software`, which leaves the GPU to other programs).
    pub gpu: GpuMode,
    /// Frame-rate cap for window and full-screen instances.
    pub fps: u32,
    /// Frame-rate cap for desktop-mode instances (a background layer does not
    /// need 60 fps; 30 halves its cost).
    pub desktop_fps: u32,
    /// Wait for vertical sync.
    pub vsync: bool,
    /// Render resolution relative to the surface (lower = cheaper).
    pub render_scale: f32,
    /// How many pixels to draw on a high-DPI screen (Wayland desktop scale 2
    /// or more): every physical pixel, or the desktop's logical pixels.
    pub hidpi: HiDpi,
    /// Seconds of silence before fading out and idling. 0 disables idling.
    pub silence_timeout: f32,
    /// Poll rate while idle (checks whether sound came back).
    pub idle_poll_hz: f32,
    /// Pause desktop instances while a full-screen application is focused (X11).
    pub pause_on_fullscreen_app: bool,
    /// Palette override: `"preset"` (preset's choice), `"auto"` (slowly
    /// cycling), `"accent"` (desktop accent colour) or a palette id.
    pub palette: String,
    /// Default transition length between presets, seconds.
    pub transition_secs: f32,
    /// Show the preset name briefly when it changes (window/full-screen modes).
    pub osd: bool,
    /// Post-processing.
    pub post: PostConfig,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            gpu: GpuMode::Auto,
            fps: 60,
            desktop_fps: 30,
            vsync: true,
            render_scale: 1.0,
            hidpi: HiDpi::Auto,
            silence_timeout: 10.0,
            idle_poll_hz: 4.0,
            pause_on_fullscreen_app: true,
            palette: "preset".into(),
            transition_secs: 2.0,
            osd: true,
            post: PostConfig::default(),
        }
    }
}

/// What Sonolux records about itself (see [`crate::usage`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageConfig {
    /// Keep a history of the CPU time used, on this computer only. `false`
    /// writes nothing to disk.
    pub history: bool,
}

impl Default for UsageConfig {
    fn default() -> Self {
        Self { history: true }
    }
}

/// Preset rotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistConfig {
    /// Presets to rotate through; empty = all suitable presets.
    pub presets: Vec<String>,
    /// Presets never to use.
    pub exclude: Vec<String>,
    /// Random order instead of list order.
    pub shuffle: bool,
    /// Seconds per preset; 0 = never change automatically.
    pub duration_secs: f32,
    /// When the time is up, wait (up to a few seconds) for a beat to switch on.
    pub switch_on_beat: bool,
}

impl Default for PlaylistConfig {
    fn default() -> Self {
        Self {
            presets: Vec::new(),
            exclude: Vec::new(),
            shuffle: true,
            duration_secs: 60.0,
            switch_on_beat: true,
        }
    }
}

/// How many pixels a surface draws on a high-DPI screen.
///
/// At desktop scale 2 a full-resolution surface has four times the pixels of
/// its logical size. A GPU draws them easily; software rendering pays for
/// every one, so by default it draws the logical size and lets the
/// compositor scale the picture up. Applies to Wayland compositors with the
/// layer-shell protocol (KDE Plasma, sway, Hyprland, ...). X11 windows, and
/// GNOME's, always draw every physical pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HiDpi {
    /// `Full` on the GPU, `Logical` with software rendering.
    #[default]
    Auto,
    /// Every physical pixel: sharpest, four times the work at scale 2.
    Full,
    /// The desktop's logical pixels, scaled up by the compositor.
    Logical,
}

impl HiDpi {
    /// The config-file spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Full => "full",
            Self::Logical => "logical",
        }
    }
}

impl fmt::Display for HiDpi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which processor renders the visualizations (`render.gpu`).
///
/// Sonolux never chooses a graphics card itself. On screen it draws through
/// the compositor's (or X server's) connection, so with `Auto` the OpenGL
/// driver uses the GPU the desktop already runs on (and whatever the user
/// set up for that, such as `DRI_PRIME`). `Software` keeps the visualizer
/// off the GPU entirely; see [`crate::graphics`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuMode {
    /// Follow the compositor: render on the GPU the desktop uses.
    #[default]
    #[serde(alias = "gpu")]
    Auto,
    /// Render on the CPU (Mesa's llvmpipe) and leave the GPU alone.
    #[serde(alias = "cpu")]
    Software,
}

impl GpuMode {
    /// The config-file spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Software => "software",
        }
    }
}

impl fmt::Display for GpuMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GpuMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "gpu" => Ok(Self::Auto),
            "software" | "cpu" => Ok(Self::Software),
            other => Err(format!("unknown graphics mode {other:?}: use auto or software")),
        }
    }
}

/// How an instance is presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Transparent, click-through layer on the desktop, below normal windows.
    #[default]
    Desktop,
    /// A normal resizable window.
    Window,
    /// Opaque full-screen visualizer.
    Fullscreen,
    /// No window at all: a PipeWire video stream that another program
    /// shows, such as the Sonolux wallpaper for KDE Plasma. `width` and
    /// `height` in pixels set its size (default 1920x1080).
    Stream,
}

/// Default size of a stream instance (when `width`/`height` are not pixels).
pub const DEFAULT_STREAM_SIZE: (u32, u32) = (1920, 1080);

/// Largest stream side, in pixels.
pub const MAX_STREAM_SIDE: u32 = 8192;

impl InstanceConfig {
    /// The size of a [`Mode::Stream`] instance: `width` and `height` when
    /// they are pixel sizes, else [`DEFAULT_STREAM_SIZE`]; at least 16 and
    /// at most [`MAX_STREAM_SIDE`] pixels each way.
    pub fn stream_size(&self) -> (u32, u32) {
        let side = |d: Dimension, default: u32| match d {
            Dimension::Px(px) => px.clamp(16, MAX_STREAM_SIDE),
            _ => default,
        };
        (side(self.width, DEFAULT_STREAM_SIZE.0), side(self.height, DEFAULT_STREAM_SIZE.1))
    }
}

/// Stacking layer for desktop-mode instances.
///
/// The two everyday choices are `Top` ("on top": above your windows,
/// click-through, stepping aside for full-screen apps) and `Bottom` ("on
/// the desktop": a widget behind every window); the config and the command
/// line accept `desktop` for the latter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layer {
    /// With the wallpaper (may be hidden by desktop shells that draw their own wallpaper).
    #[serde(alias = "wallpaper")]
    Background,
    /// On the desktop: above the wallpaper, below all windows.
    #[serde(
        alias = "desktop",
        alias = "below",
        alias = "behind",
        alias = "on-the-desktop",
        alias = "on the desktop"
    )]
    Bottom,
    /// On top: above normal windows, below full-screen windows. The default.
    #[default]
    #[serde(alias = "above", alias = "on-top", alias = "on top")]
    Top,
    /// Above everything, full-screen windows included.
    Overlay,
}

impl Layer {
    /// The config-file spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Bottom => "bottom",
            Self::Top => "top",
            Self::Overlay => "overlay",
        }
    }

    /// How people call it: "on top", "on the desktop"...
    pub fn describe(self) -> &'static str {
        match self {
            Self::Background => "with the wallpaper",
            Self::Bottom => "on the desktop",
            Self::Top => "on top",
            Self::Overlay => "above everything",
        }
    }
}

impl fmt::Display for Layer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Layer {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "top" | "on-top" | "above" => Ok(Self::Top),
            "desktop" | "bottom" | "below" | "behind" | "on-the-desktop" => Ok(Self::Bottom),
            "background" | "wallpaper" => Ok(Self::Background),
            "overlay" => Ok(Self::Overlay),
            other => Err(format!("unknown layer {other:?}: use top or desktop (also: background, overlay)")),
        }
    }
}

/// How a background image fills a desktop visualizer
/// (`background_fit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackgroundFit {
    /// Fill the area, cropping what does not fit (like most wallpapers).
    #[default]
    Cover,
    /// Show the whole image, with black bars where it does not fill.
    Contain,
    /// Stretch to the area's shape.
    Stretch,
    /// Unscaled, centred, black around it.
    Center,
}

impl BackgroundFit {
    /// The config-file spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Stretch => "stretch",
            Self::Center => "center",
        }
    }
}

impl fmt::Display for BackgroundFit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BackgroundFit {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cover" | "fill" | "crop" => Ok(Self::Cover),
            "contain" | "fit" => Ok(Self::Contain),
            "stretch" => Ok(Self::Stretch),
            "center" | "centre" => Ok(Self::Center),
            other => Err(format!("unknown fit {other:?}: use cover, contain, stretch or center")),
        }
    }
}

/// `background_image = "wallpaper"`: the desktop's own wallpaper.
pub const DESKTOP_WALLPAPER: &str = "wallpaper";

/// Where a desktop-mode instance sits on its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    /// Whole output.
    Fill,
    /// Top edge, full width.
    Top,
    /// Bottom edge, full width.
    #[default]
    Bottom,
    /// Left edge, full height.
    Left,
    /// Right edge, full height.
    Right,
    /// Centred.
    Center,
    /// Top-left corner.
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom-right corner.
    BottomRight,
}

impl Anchor {
    /// The order in which new desktop instances look for an unused spot.
    pub const PREFERENCE: [Anchor; 9] = [
        Anchor::Bottom,
        Anchor::Top,
        Anchor::Left,
        Anchor::Right,
        Anchor::Center,
        Anchor::BottomRight,
        Anchor::BottomLeft,
        Anchor::TopRight,
        Anchor::TopLeft,
    ];

    /// The first spot in [`Anchor::PREFERENCE`] that is not in `taken`, so a
    /// new instance does not stack exactly on top of an existing one. When
    /// every spot is taken it falls back to the default (bottom).
    pub fn first_free(taken: impl IntoIterator<Item = Anchor>) -> Anchor {
        let taken: Vec<Anchor> = taken.into_iter().collect();
        Self::PREFERENCE.into_iter().find(|a| !taken.contains(a)).unwrap_or_default()
    }
}

/// X11 window type strategy for desktop mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum X11WindowType {
    /// Pick per window manager (detected at runtime).
    #[default]
    Auto,
    /// `_NET_WM_WINDOW_TYPE_DESKTOP`.
    Desktop,
    /// Normal window kept below others (`_NET_WM_STATE_BELOW`).
    NormalBelow,
    /// `_NET_WM_WINDOW_TYPE_DOCK`.
    Dock,
    /// Unmanaged override-redirect window (for window managers without EWMH).
    OverrideRedirect,
}

/// A length: pixels, percent of the output, or the full output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dimension {
    /// Logical pixels.
    Px(u32),
    /// Percent of the output's size (0..=100).
    Percent(f32),
    /// The full size of the output.
    Full,
}

impl Dimension {
    /// Resolve against an output length in logical pixels.
    pub fn resolve(self, full: u32) -> u32 {
        match self {
            Self::Px(px) => px.min(full),
            Self::Percent(p) => ((full as f32) * p.clamp(0.0, 100.0) / 100.0).round() as u32,
            Self::Full => full,
        }
    }
}

impl fmt::Display for Dimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Px(px) => write!(f, "{px}px"),
            Self::Percent(p) => write!(f, "{p}%"),
            Self::Full => f.write_str("full"),
        }
    }
}

impl FromStr for Dimension {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("full") {
            return Ok(Self::Full);
        }
        if let Some(p) = s.strip_suffix('%') {
            return p
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|p| (0.0..=100.0).contains(p))
                .map(Self::Percent)
                .ok_or_else(|| format!("invalid percentage {s:?}"));
        }
        s.strip_suffix("px")
            .unwrap_or(s)
            .trim()
            .parse::<u32>()
            .map(Self::Px)
            .map_err(|_| format!("invalid dimension {s:?}: use e.g. 300, \"300px\", \"35%\" or \"full\""))
    }
}

impl Serialize for Dimension {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Dimension {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Int(u32),
            Str(String),
        }
        match Raw::deserialize(d)? {
            Raw::Int(px) => Ok(Self::Px(px)),
            Raw::Str(s) => s.parse().map_err(serde::de::Error::custom),
        }
    }
}

/// Which output(s) an instance uses: `"all"`, `"primary"` or a connector
/// name such as `"DP-1"`.
pub type OutputSelector = String;

/// One visualizer instance (a surface per selected output).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceConfig {
    /// Unique name used by the CLI (`sonolux next --instance desktop`).
    pub name: String,
    /// Presentation mode.
    pub mode: Mode,
    /// Output selection.
    pub output: OutputSelector,
    /// Fixed preset; `None` follows the playlist.
    pub preset: Option<String>,
    /// Desktop mode: stacking layer.
    pub layer: Layer,
    /// Desktop mode: placement on the output.
    pub anchor: Anchor,
    /// Desktop mode: width (ignored for full-width anchors).
    pub width: Dimension,
    /// Desktop mode: height (ignored for full-height anchors).
    pub height: Dimension,
    /// Desktop mode: margins in logical pixels, `[top, right, bottom, left]`.
    pub margin: [i32; 4],
    /// Overall opacity 0..1 (desktop mode).
    pub opacity: f32,
    /// Desktop mode: a soft dark halo drawn behind the visuals, 0..1 (0 = off).
    /// It keeps additive glows readable on light wallpapers.
    pub backdrop: f32,
    /// Let mouse clicks pass through to whatever is behind (desktop mode).
    pub click_through: bool,
    /// Allow presets without transparency support in desktop mode.
    pub allow_opaque_presets: bool,
    /// Desktop mode: an image drawn under the visuals (a path, or
    /// `"wallpaper"` for the desktop's own wallpaper). The visualizer then
    /// covers what is behind it, like a wallpaper.
    pub background_image: Option<String>,
    /// How the background image fills the visualizer.
    pub background_fit: BackgroundFit,
    /// X11 only: window type strategy.
    pub x11_window_type: X11WindowType,
    /// Start this instance when the daemon starts.
    pub autostart: bool,
}

impl InstanceConfig {
    /// Every problem with this instance's values (name, sizes, opacity,
    /// margins, output). Used for config files and for instances started
    /// over IPC alike.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Problems::default();
        if let Err(e) = check_instance_name(&self.name) {
            p.push(e);
        }
        p.float("opacity", self.opacity, UNIT);
        p.float("backdrop", self.backdrop, UNIT);
        for (key, dim) in [("width", self.width), ("height", self.height)] {
            match dim {
                Dimension::Percent(v) => {
                    p.float(key, v, (0.0, 100.0));
                }
                Dimension::Px(px) if px > MAX_PX => {
                    p.push(format!("{key} must be at most {MAX_PX} pixels, got {px}"));
                }
                Dimension::Px(_) | Dimension::Full => {}
            }
        }
        if self.margin.iter().any(|m| m.unsigned_abs() > MARGIN as u32) {
            p.push(format!("margin values must be within -{MARGIN}..={MARGIN}, got {:?}", self.margin));
        }
        let output = self.output.trim();
        if output.is_empty() || output.len() > 128 || output.chars().any(char::is_control) {
            p.push("output must be \"all\", \"primary\" or a connector name such as \"DP-1\"".into());
        }
        if self.preset.as_deref().is_some_and(|id| id.trim().is_empty()) {
            p.push("preset must not be empty (leave it out to follow the playlist)".into());
        }
        if self
            .background_image
            .as_deref()
            .is_some_and(|i| i.trim().is_empty() || i.chars().any(char::is_control))
        {
            p.push("background_image must be a file path or \"wallpaper\" (leave it out for none)".into());
        }
        p.0
    }
}

impl Default for InstanceConfig {
    fn default() -> Self {
        Self {
            name: "desktop".into(),
            mode: Mode::Desktop,
            output: "all".into(),
            preset: None,
            layer: Layer::Top,
            anchor: Anchor::Bottom,
            width: Dimension::Full,
            height: Dimension::Percent(35.0),
            margin: [0, 0, 0, 0],
            opacity: 1.0,
            backdrop: 0.0,
            click_through: true,
            allow_opaque_presets: false,
            background_image: None,
            background_fit: BackgroundFit::Cover,
            x11_window_type: X11WindowType::Auto,
            autostart: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_free_anchor_skips_taken_spots() {
        assert_eq!(Anchor::first_free([]), Anchor::Bottom);
        assert_eq!(Anchor::first_free([Anchor::Bottom]), Anchor::Top);
        assert_eq!(Anchor::first_free([Anchor::Top, Anchor::Bottom]), Anchor::Left);
        assert_eq!(
            Anchor::first_free([Anchor::Bottom, Anchor::Top, Anchor::Left, Anchor::Right]),
            Anchor::Center
        );
        assert_eq!(Anchor::first_free(Anchor::PREFERENCE), Anchor::Bottom);
    }

    #[test]
    fn empty_config_is_default() {
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn default_config_round_trips() {
        let cfg = Config { instances: vec![InstanceConfig::default()], ..Config::default() };
        let text = cfg.to_toml().unwrap();
        assert_eq!(Config::from_toml(&text).unwrap(), cfg);
    }

    #[cfg(unix)]
    #[test]
    fn save_keeps_comments_and_follows_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("sonolux-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let real = dir.join("dotfiles/sonolux.toml");
        let link = dir.join("config.toml");
        std::fs::write(&real, "# mine\n[render]\nfps = 30 # laptop\nmystery = 1\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let mut cfg = Config::load(&link).unwrap();
        cfg.render.vsync = false;
        cfg.save(&link).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "link kept");
        let text = std::fs::read_to_string(&real).unwrap();
        assert!(text.starts_with("# mine\n") && text.contains("fps = 30 # laptop"), "{text}");
        assert!(text.contains("mystery = 1") && text.contains("vsync = false"), "{text}");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);

        // A new file only gets what differs from the defaults.
        let fresh = dir.join("new/config.toml");
        cfg.save(&fresh).unwrap();
        assert_eq!(Config::load(&fresh).unwrap(), cfg);
        assert!(!std::fs::read_to_string(&fresh).unwrap().contains("fft_size"));

        // An invalid file on disk is never overwritten.
        std::fs::write(&real, "[render\n").unwrap();
        assert!(cfg.save(&link).is_err());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "[render\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_image_settings() {
        let cfg = Config::from_toml(
            "[[instance]]\nname = \"a\"\nbackground_image = \"~/Pictures/sea.jpg\"\nbackground_fit = \"contain\"\n",
        )
        .unwrap();
        assert_eq!(cfg.instances[0].background_image.as_deref(), Some("~/Pictures/sea.jpg"));
        assert_eq!(cfg.instances[0].background_fit, BackgroundFit::Contain);
        assert_eq!(InstanceConfig::default().background_image, None);
        assert!(Config::from_toml("[[instance]]\nname = \"a\"\nbackground_image = \"\"\n").is_err());
        assert!(Config::from_toml("[[instance]]\nname = \"a\"\nbackground_fit = \"tile\"\n").is_err());
        assert_eq!("fill".parse::<BackgroundFit>(), Ok(BackgroundFit::Cover));
        assert_eq!("Centre".parse::<BackgroundFit>(), Ok(BackgroundFit::Center));
    }

    #[test]
    fn layers_parse_in_plain_words() {
        assert_eq!(InstanceConfig::default().layer, Layer::Top);
        let cfg = Config::from_toml("[[instance]]\nname = \"a\"\n").unwrap();
        assert_eq!(cfg.instances[0].layer, Layer::Top);
        for (text, layer) in [
            ("desktop", Layer::Bottom),
            ("bottom", Layer::Bottom),
            ("on the desktop", Layer::Bottom),
            ("top", Layer::Top),
            ("on-top", Layer::Top),
            ("on top", Layer::Top),
        ] {
            let cfg =
                Config::from_toml(&format!("[[instance]]\nname = \"a\"\nlayer = \"{text}\"\n")).unwrap();
            assert_eq!(cfg.instances[0].layer, layer, "{text}");
        }
        assert!(Config::from_toml("[[instance]]\nname = \"a\"\nlayer = \"middle\"\n").is_err());
        assert_eq!("On the desktop".parse::<Layer>(), Ok(Layer::Bottom));
        assert_eq!("ABOVE".parse::<Layer>(), Ok(Layer::Top));
        assert!("sideways".parse::<Layer>().is_err());
        for layer in [Layer::Background, Layer::Bottom, Layer::Top, Layer::Overlay] {
            assert_eq!(layer.to_string().parse::<Layer>(), Ok(layer));
        }
    }

    #[test]
    fn gpu_mode_parses() {
        assert_eq!(Config::from_toml("").unwrap().render.gpu, GpuMode::Auto);
        let cfg = Config::from_toml("[render]\ngpu = \"software\"\n").unwrap();
        assert_eq!(cfg.render.gpu, GpuMode::Software);
        assert!(Config::from_toml("[render]\ngpu = \"nvidia\"\n").is_err());
        // The command line's spellings work in the file too.
        assert_eq!(Config::from_toml("[render]\ngpu = \"cpu\"\n").unwrap().render.gpu, GpuMode::Software);
        assert_eq!("CPU".parse::<GpuMode>(), Ok(GpuMode::Software));
        assert_eq!(" auto ".parse::<GpuMode>(), Ok(GpuMode::Auto));
        assert!("discrete".parse::<GpuMode>().is_err());
        assert_eq!(GpuMode::Software.to_string(), "software");
    }

    #[test]
    fn dimensions_parse() {
        assert_eq!("300".parse::<Dimension>().unwrap(), Dimension::Px(300));
        assert_eq!("300px".parse::<Dimension>().unwrap(), Dimension::Px(300));
        assert_eq!("35%".parse::<Dimension>().unwrap(), Dimension::Percent(35.0));
        assert_eq!("full".parse::<Dimension>().unwrap(), Dimension::Full);
        assert!("abc".parse::<Dimension>().is_err());
        assert!("150%".parse::<Dimension>().is_err());
        assert_eq!(Dimension::Percent(50.0).resolve(1080), 540);
    }

    #[test]
    fn instances_and_overrides_parse() {
        let cfg = Config::from_toml(
            r#"
            [render]
            fps = 30
            [[instance]]
            name = "bar"
            mode = "desktop"
            anchor = "top"
            height = 200
            [presets.aurora]
            speed = 1.5
            mirror = true
            "#,
        )
        .unwrap();
        assert_eq!(cfg.render.fps, 30);
        assert_eq!(cfg.instances[0].height, Dimension::Px(200));
        assert_eq!(cfg.instances[0].anchor, Anchor::Top);
        assert_eq!(cfg.presets["aurora"]["speed"], ParamValue::Float(1.5));
        assert_eq!(cfg.presets["aurora"]["mirror"], ParamValue::Bool(true));
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::from_toml("[render]\nfps = 0").is_err());
        assert!(Config::from_toml("[render]\ndesktop_fps = 0").is_err());
        assert_eq!(Config::from_toml("").unwrap().render.desktop_fps, 30);
        assert!(Config::from_toml("[analysis]\nfft_size = 1000").is_err());
        assert!(Config::from_toml("[[instance]]\nname='a'\n[[instance]]\nname='a'").is_err());
    }

    #[test]
    fn hidpi_spellings() {
        assert_eq!(Config::from_toml("").unwrap().render.hidpi, HiDpi::Auto);
        for (text, want) in [("auto", HiDpi::Auto), ("full", HiDpi::Full), ("logical", HiDpi::Logical)] {
            let cfg = Config::from_toml(&format!("[render]\nhidpi = \"{text}\"")).unwrap();
            assert_eq!(cfg.render.hidpi, want);
            assert_eq!(want.to_string(), text);
        }
        for bad in ["\"Logical!\"", "2", "\"\"", "\"full\\u0000\""] {
            assert!(Config::from_toml(&format!("[render]\nhidpi = {bad}")).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_float_must_be_finite_and_in_range() {
        // TOML accepts nan and inf; none of them may get past validation.
        for (table, key) in [
            ("analysis", "min_freq"),
            ("analysis", "max_freq"),
            ("analysis", "sensitivity"),
            ("analysis", "attack"),
            ("analysis", "decay"),
            ("analysis", "beat_sensitivity"),
            ("analysis", "music_time_reactivity"),
            ("analysis", "silence_threshold_secs"),
            ("render", "render_scale"),
            ("render", "silence_timeout"),
            ("render", "idle_poll_hz"),
            ("render", "transition_secs"),
            ("render.post", "bloom"),
            ("render.post", "vignette"),
            ("render.post", "grain"),
            ("render.post", "chromatic_aberration"),
            ("render.post", "saturation"),
            ("playlist", "duration_secs"),
        ] {
            for bad in ["nan", "inf", "-inf", "1e20", "-1"] {
                let text = format!("[{table}]\n{key} = {bad}\n");
                let err = Config::from_toml(&text).expect_err(&text).to_string();
                assert!(err.contains(&format!("{table}.{key}")), "{text}: {err}");
            }
        }
        for text in [
            "[[instance]]\nopacity = nan",
            "[[instance]]\nbackdrop = nan",
            "[[instance]]\nbackdrop = 1.5",
            "[[instance]]\nbackdrop = -0.1",
            "[[instance]]\nheight = \"nan%\"",
            "[[instance]]\nmargin = [0, 0, 99999, 0]",
            "[[instance]]\nwidth = 99999",
            "[[instance]]\noutput = \"\"",
            "[audio]\nsample_rate = 0",
            "[audio]\nfifo_sample_rate = 1000000",
            "[audio]\nlatency_ms = 0",
            "[presets.bars]\nspeed = nan",
            "[render]\npalette = \"#12\"",
        ] {
            assert!(Config::from_toml(text).is_err(), "{text}");
        }
    }

    #[test]
    fn all_problems_are_reported_at_once() {
        let cfg = Config::from_toml("").unwrap();
        assert!(cfg.problems().is_empty());
        let mut bad = cfg;
        bad.render.fps = 0;
        bad.render.render_scale = 99.0;
        bad.analysis.fft_size = 1000;
        bad.analysis.min_freq = 500.0;
        bad.analysis.max_freq = 100.0;
        bad.render.transition_secs = f32::NAN;
        let problems = bad.problems();
        assert_eq!(problems.len(), 5, "{problems:#?}");
        assert!(problems.iter().any(|p| p.contains("render.fps")));
        assert!(problems.iter().any(|p| p.contains("analysis.max_freq")));
        let joined = bad.validate().unwrap_err().to_string();
        assert!(joined.contains("render.render_scale") && joined.contains("transition_secs"), "{joined}");
    }

    #[test]
    fn extreme_but_valid_values_pass() {
        let text = "[analysis]\nmin_freq = 1.0\nmax_freq = 96000.0\nattack = 1.0\ndecay = 0.0\n\
                    [render]\nfps = 360\nrender_scale = 0.1\ntransition_secs = 60\nidle_poll_hz = 0.1\n\
                    silence_timeout = 0\npalette = \"#ff8800\"\n[playlist]\nduration_secs = 86400\n\
                    [[instance]]\nname = \"x\"\nmargin = [-10000, 10000, 0, 0]\nheight = \"100%\"\n";
        Config::from_toml(text).unwrap();
    }

    #[test]
    fn backdrop_is_opt_in_and_validated() {
        assert_eq!(InstanceConfig::default().backdrop, 0.0);
        let cfg = Config::from_toml("[[instance]]\nname = \"x\"\nbackdrop = 0.6").unwrap();
        assert_eq!(cfg.instances[0].backdrop, 0.6);
        let err = Config::from_toml("[[instance]]\nbackdrop = 2").unwrap_err().to_string();
        assert!(err.contains("backdrop"), "{err}");
    }

    #[test]
    fn instance_names_are_checked() {
        for good in ["desktop", "DP-1.bar", "a", "x_2", &"n".repeat(64)] {
            assert!(check_instance_name(good).is_ok(), "{good}");
        }
        for bad in ["", " a", "-a", "a b", "\u{1b}[31mred", "caf\u{e9}", &"n".repeat(65)] {
            let err = check_instance_name(bad).unwrap_err();
            assert!(!err.contains('\u{1b}'), "control characters are not echoed: {err:?}");
        }
        let err = Config::from_toml("[[instance]]\nname = \"my bar\"").unwrap_err().to_string();
        assert!(err.contains("not allowed"), "{err}");
    }
}
