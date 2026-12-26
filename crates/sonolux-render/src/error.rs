//! Error type of the renderer.

/// Errors raised by the renderer.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RenderError {
    /// No preset with this id exists in the library.
    #[error("unknown preset {0:?}")]
    UnknownPreset(String),
    /// A preset's shader failed to compile or link. `log` has file names and
    /// line numbers already mapped back to the preset's files.
    #[error("preset {preset:?}, pass {pass:?} ({file}): shader error:\n{log}")]
    Shader {
        /// Preset id.
        preset: String,
        /// Pass label (its `name`, or `pass <index>`).
        pass: String,
        /// File (or files, for link errors) involved.
        file: String,
        /// Compiler or linker output, mapped to preset file names.
        log: String,
    },
    /// The preset could not be prepared (e.g. an `#include` is missing).
    #[error("preset {preset:?}: {message}")]
    Preset {
        /// Preset id.
        preset: String,
        /// What went wrong.
        message: String,
    },
    /// `set_param` named a parameter the active preset does not have.
    #[error("preset {preset:?} has no parameter {param:?}")]
    UnknownParam {
        /// Preset id.
        preset: String,
        /// Parameter id.
        param: String,
    },
    /// A parameter value has the wrong type.
    #[error("invalid parameter value: {0}")]
    InvalidParam(String),
    /// No preset is active (call `set_preset` first).
    #[error("no preset is active")]
    NoPreset,
    /// An OpenGL object could not be created or the driver reported an error.
    #[error("OpenGL: {0}")]
    Gl(String),
    /// No OpenGL context could be made without a window.
    #[cfg_attr(unix, error("headless EGL: {0}"))]
    #[cfg_attr(not(unix), error("headless OpenGL: {0}"))]
    Context(String),
    /// Reading or writing a file failed.
    #[error("{path}: {message}")]
    Io {
        /// File involved.
        path: String,
        /// Error text.
        message: String,
    },
    /// The renderer was used after `destroy()`.
    #[error("the renderer has been destroyed")]
    Destroyed,
}
