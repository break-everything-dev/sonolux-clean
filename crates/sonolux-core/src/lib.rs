//! Shared contracts for Sonolux.
//!
//! This crate is deliberately free of GL, audio I/O and windowing so every
//! other crate (and third-party tools) can depend on it cheaply:
//!
//! * [`audio`]: the [`audio::AudioFrame`] that the analyzer produces and the
//!   renderer consumes.
//! * [`config`]: the user configuration schema (`config.toml`).
//! * [`config_edit`]: comment-preserving edits of `config.toml`.
//! * [`graphics`]: software rendering on request (`render.gpu`).
//! * [`preset`]: preset manifests and the [`preset::PresetLibrary`] loader.
//! * [`palette`]: colour palettes with perceptual (OKLab) interpolation.
//! * [`ipc`]: the daemon's JSON-lines protocol and framing helpers.
//! * [`paths`]: XDG locations (config, data, cache, runtime socket).
//! * [`playlist`]: preset rotation logic.
//! * [`output`]: monitor/output descriptions shared by platform, CLI and GUI.
//! * `windows` (only there): the few system calls Sonolux makes on Windows.
#![warn(missing_docs)]

pub mod audio;
pub mod config;
pub mod config_edit;
pub mod graphics;
pub mod ipc;
pub mod output;
pub mod palette;
pub mod paths;
pub mod playlist;
pub mod preset;
pub mod usage;
#[cfg(windows)]
pub mod windows;

/// Crate version, reported over IPC and by `sonolux --version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
