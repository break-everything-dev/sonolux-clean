//! Audio capture and music analysis for Sonolux.
//!
//! * [`Analyzer`]: pure, deterministic DSP that turns interleaved samples into
//!   a [`sonolux_core::audio::AudioFrame`] (log spectrum, bands, beats, tempo,
//!   `music_time`, silence, waveforms).
//! * [`Capture`]: a backend thread (PipeWire, PulseAudio, FIFO, file,
//!   synthetic) feeding a lock-free ring buffer.
//! * [`AudioEngine`]: both together, for the app.
//! * [`decode_file`] (feature `file`): decode WAV/FLAC/MP3/Ogg into memory.
//! * [`SyntheticSong`]: a built-in 120 BPM test song for demos and tests.
//! * [`available_backends`] and [`list_sources`] for `sonolux doctor` and
//!   device pickers.
//!
//! ```no_run
//! use sonolux_audio::AudioEngine;
//! use sonolux_core::config::Config;
//!
//! let cfg = Config::default();
//! let mut engine = AudioEngine::start(&cfg.audio, &cfg.analysis)?;
//! loop {
//!     let frame = engine.tick(1.0 / 60.0);
//!     println!("energy {:.2} beat {:.2}", frame.features.energy, frame.features.beat);
//!     std::thread::sleep(std::time::Duration::from_millis(16));
//! }
//! # Ok::<(), sonolux_audio::AudioError>(())
//! ```
//!
//! See `docs/dev/audio.md` for the design and tuning notes.
#![warn(missing_docs)]

pub mod analyzer;
mod capture;
#[cfg(feature = "file")]
mod decode;
mod engine;
pub mod synth;

use std::path::PathBuf;

use sonolux_core::config::AudioBackendKind;

pub use analyzer::Analyzer;
pub use capture::{backend_name, Capture, CaptureStatus};
#[cfg(feature = "file")]
pub use decode::{decode_file, DecodedAudio, FileDecoder};
pub use engine::AudioEngine;
pub use synth::SyntheticSong;

/// Errors from capture backends and file decoding.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    /// The requested backend was not compiled in (cargo feature disabled).
    #[error("audio backend `{0}` is not available in this build")]
    NotCompiled(&'static str),
    /// No backend could be used (e.g. `auto` with no sound server running).
    #[error("no usable audio backend: {0}")]
    NoBackend(String),
    /// Talking to the sound server failed.
    #[error("cannot connect to {backend}: {message}")]
    Connect {
        /// Backend name.
        backend: &'static str,
        /// Reason.
        message: String,
    },
    /// The configuration is incomplete or inconsistent (e.g. `file` without a path).
    #[error("invalid audio configuration: {0}")]
    Config(String),
    /// A file could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// File involved.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A file could not be decoded.
    #[error("cannot decode {path}: {message}")]
    Decode {
        /// File involved.
        path: PathBuf,
        /// Reason.
        message: String,
    },
    /// The capture thread could not be started.
    #[error("cannot start the audio capture thread: {0}")]
    Thread(#[source] std::io::Error),
}

/// A capture backend and whether it can be used right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendInfo {
    /// Which backend.
    pub kind: AudioBackendKind,
    /// Short name (`pipewire`, `pulse`, ...).
    pub name: &'static str,
    /// Built into this binary (cargo feature enabled).
    pub compiled: bool,
    /// Usable now: the server answered, the FIFO exists, etc.
    pub available: bool,
    /// Server name/version, or why it is unavailable.
    pub detail: String,
}

/// Every backend with its build and reachability status, for `sonolux doctor`.
/// Probing connects briefly to the sound servers (a few milliseconds each).
pub fn available_backends() -> Vec<BackendInfo> {
    let info = |kind, compiled, result: Result<String, String>| {
        let (available, detail) = match result {
            Ok(d) => (true, d),
            Err(e) => (false, e),
        };
        BackendInfo { kind, name: backend_name(kind), compiled, available, detail }
    };
    #[allow(unused_variables)] // only used when a backend feature is disabled
    let not_compiled = || Err::<String, String>("not compiled into this build".into());
    #[cfg(unix)]
    let fifo_state = {
        let fifo = sonolux_core::config::AudioConfig::default().fifo_path;
        use std::os::unix::fs::FileTypeExt;
        match std::fs::metadata(&fifo) {
            Ok(m) if m.file_type().is_fifo() => Ok(format!("{} exists", fifo.display())),
            Ok(_) => Err(format!("{} is not a FIFO", fifo.display())),
            Err(_) => Err(format!("no FIFO at {} (configure audio.fifo_path)", fifo.display())),
        }
    };
    vec![
        // Only the ones this system can have.
        #[cfg(windows)]
        info(AudioBackendKind::Wasapi, true, capture::wasapi::probe()),
        #[cfg(all(unix, feature = "pipewire"))]
        info(AudioBackendKind::Pipewire, true, capture::pipewire::probe()),
        #[cfg(all(unix, not(feature = "pipewire")))]
        info(AudioBackendKind::Pipewire, false, not_compiled()),
        #[cfg(all(unix, feature = "pulse"))]
        info(AudioBackendKind::Pulse, true, capture::pulse::probe()),
        #[cfg(all(unix, not(feature = "pulse")))]
        info(AudioBackendKind::Pulse, false, not_compiled()),
        #[cfg(unix)]
        info(AudioBackendKind::Fifo, true, fifo_state),
        #[cfg(feature = "file")]
        info(AudioBackendKind::File, true, Ok("WAV, FLAC, MP3, Ogg Vorbis".into())),
        #[cfg(not(feature = "file"))]
        info(AudioBackendKind::File, false, not_compiled()),
        info(AudioBackendKind::Synthetic, true, Ok("built-in 120 BPM demo song".into())),
    ]
}

/// An audio source that can be captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// Name to put in `audio.device`.
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// A monitor of an output (what is playing), as opposed to an input
    /// such as a microphone.
    pub is_monitor: bool,
    /// The monitor of the current default output.
    pub is_default: bool,
}

/// Sources the sound server offers, best effort: PulseAudio introspection
/// (works on PipeWire through pipewire-pulse), else the PipeWire registry;
/// the outputs and inputs of Windows.
pub fn list_sources() -> Result<Vec<SourceInfo>, AudioError> {
    #[allow(unused_mut)]
    let mut errors: Vec<String> = Vec::new();
    #[cfg(windows)]
    match capture::wasapi::list_sources() {
        Ok(list) => return Ok(list),
        Err(e) => errors.push(format!("wasapi: {e}")),
    }
    #[cfg(all(unix, feature = "pulse"))]
    match capture::pulse::list_sources() {
        Ok(list) => return Ok(list),
        Err(e) => errors.push(format!("pulse: {e}")),
    }
    #[cfg(all(unix, feature = "pipewire"))]
    match capture::pipewire::list_sources() {
        Ok(list) => return Ok(list),
        Err(e) => errors.push(format!("pipewire: {e}")),
    }
    if errors.is_empty() {
        errors.push("no sound server backend compiled in".into());
    }
    Err(AudioError::NoBackend(errors.join("; ")))
}
