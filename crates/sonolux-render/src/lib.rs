//! OpenGL 3.3 renderer for Sonolux presets.
//!
//! The renderer runs a preset's passes (full-screen fragment passes and
//! procedural geometry passes, with offscreen and feedback buffers) into an
//! HDR target, then applies bloom and a premultiplied-alpha composite to the
//! caller's framebuffer. It only needs a current [`glow::Context`]; windowing
//! lives in `sonolux-platform`.
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use sonolux_core::{audio::AudioFrame, preset::PresetLibrary};
//! # use sonolux_render::*;
//! # fn demo(gl: Arc<glow::Context>) -> Result<(), RenderError> {
//! let library = Arc::new(PresetLibrary::builtin());
//! let mut r = Renderer::new(gl, library, RenderSettings::default())?;
//! r.set_preset("bars", Transition::Cut)?;
//! let info = FrameInfo { time: 0.0, delta: 1.0 / 60.0, width: 1920, height: 400, opacity: 1.0, transparent: true, backdrop: 0.0, background_opacity: 1.0 };
//! r.render(&AudioFrame::silent(), &info, None)?;
//! r.destroy();
//! # Ok(()) }
//! ```
//!
//! Headless rendering (feature `headless`, on by default) uses EGL on Linux
//! and a hidden window on Windows:
//! [`OfflineRenderer`] returns [`RgbaImage`]s.
//!
//! The preset/shader contract is documented in `docs/dev/presets.md`; the
//! GLSL assembly is in [`shader`].
#![warn(missing_docs)]

mod audio_tex;
mod error;
mod gl_util;
#[cfg(all(unix, feature = "headless"))]
mod headless_egl;
#[cfg(all(windows, feature = "headless"))]
mod headless_wgl;
mod image;
#[cfg(feature = "headless")]
mod offline;
mod osd;
mod palette;
mod post;
mod renderer;
mod runtime;
mod settings;
pub mod shader;
mod throttle;
mod transition;
mod ubo;

pub use error::RenderError;
pub use image::RgbaImage;
#[cfg(feature = "headless")]
pub use offline::OfflineRenderer;
pub use palette::{PaletteSelector, DEFAULT_ACCENT};
pub use renderer::{FrameInfo, Renderer};
pub use settings::{RenderSettings, DEFAULT_REFRESH_AFTER};
pub use sonolux_core::palette::Rgb;
pub use sonolux_core::preset::ParamValue;
pub use throttle::{ErrorThrottle, DEFAULT_ERROR_INTERVAL};
pub use transition::Transition;

/// Re-export of the GL binding crate used in the public API.
pub use glow;

#[cfg(test)]
#[cfg(feature = "headless")]
mod gl_post_tests;
#[cfg(test)]
#[cfg(feature = "headless")]
mod gl_stereo_tests;
#[cfg(test)]
#[cfg(feature = "headless")]
mod gl_tests;
