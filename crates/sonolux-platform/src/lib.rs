//! Windowing for Sonolux: surfaces and OpenGL contexts on X11, Wayland and
//! Windows.
//!
//! One event loop on the calling thread hosts any number of surfaces:
//!
//! * **desktop** surfaces: transparent, click-through, below normal windows
//!   (Wayland `zwlr_layer_shell_v1` with an empty input region, or an X11
//!   ARGB window with EWMH "below" hints and an empty XShape input region, or
//!   a layered window on Windows);
//! * **window** and **full-screen** surfaces: ordinary toplevels.
//!
//! The backend is chosen per session ([`BackendChoice::Auto`], table in
//! `docs/dev/platform.md`): layer-shell (smithay-client-toolkit) on KDE
//! Plasma / wlroots, winit + XWayland for desktop mode on GNOME, winit on X11.
//!
//! The application implements [`AppHandler`]; the platform makes each
//! surface's GL context current and calls [`AppHandler::draw`] at the frame
//! rate (Wayland frame callbacks, an fps cap, idling when asked).
//!
//! ```no_run
//! use std::time::Instant;
//! use sonolux_platform::*;
//!
//! struct App;
//! impl AppHandler<()> for App {
//!     fn surface_ready(&mut self, _ctx: &mut SurfaceContext<'_>) {}
//!     fn surface_resized(&mut self, _id: SurfaceId, _size: Size) {}
//!     fn surface_closed(&mut self, _id: SurfaceId) {}
//!     fn draw(&mut self, ctx: &mut SurfaceContext<'_>, _now: Instant) -> DrawResult {
//!         use glow::HasContext;
//!         // SAFETY: the surface's context is current during `draw`.
//!         unsafe {
//!             ctx.gl().clear_color(0.0, 0.0, 0.0, 0.0);
//!             ctx.gl().clear(glow::COLOR_BUFFER_BIT);
//!         }
//!         DrawResult::Continue
//!     }
//!     fn user_event(&mut self, _event: (), _proxy: &PlatformProxy<()>) {}
//!     fn idle_tick(&mut self, _now: Instant) -> DrawResult { DrawResult::Idle }
//! }
//!
//! let instance = sonolux_core::config::InstanceConfig::default();
//! let outputs = list_outputs().unwrap_or_default();
//! let specs = SurfaceSpec::for_instance(&instance, &outputs);
//! run(specs, PlatformOptions::default(), App).unwrap();
//! ```
#![warn(missing_docs)]

#[cfg(unix)]
mod env;
mod error;
mod gl;
mod handler;
mod options;
mod pacing;
mod probe;
mod proxy;
mod session;
mod spec;
mod types;
#[cfg(unix)]
mod wayland;
#[cfg(windows)]
mod windows;
mod winit_backend;
#[cfg(unix)]
mod x11;

/// The system's own window calls, for the winit backend: the same names on
/// every system.
#[cfg(windows)]
use windows as native;
#[cfg(unix)]
use x11 as native;

#[cfg(unix)]
use sonolux_core::config::Mode;

#[cfg(unix)]
pub use env::{detect_environment, list_outputs};
pub use error::PlatformError;
pub use handler::{AppHandler, SurfaceContext};
#[cfg(windows)]
pub use native::env::{detect_environment, list_outputs};
pub use native::resolve_x11_window_type;
pub use options::{BackendChoice, BufferScale, PlatformOptions, X11GlApi};
pub use probe::with_probe_context;
pub use proxy::PlatformProxy;
pub use session::{EnvironmentInfo, SessionType};
pub use spec::{desktop_rect, Rect, SurfaceSpec, DEFAULT_WINDOW_SIZE};
pub use types::{DrawResult, GlApi, Key, Size, SurfaceId};

/// Re-exports so applications need not depend on these crates directly.
pub use glow;
pub use sonolux_core::output::OutputInfo;

/// Run the platform event loop on the current thread until
/// [`PlatformProxy::quit`] is called (or, with
/// [`PlatformOptions::exit_when_no_surfaces`], the last surface closes).
///
/// `initial` surfaces are created before [`AppHandler::started`] returns
/// control to the loop. Must be called from the main thread (winit requires
/// it on some platforms) and only once per process.
pub fn run<E, H>(initial: Vec<SurfaceSpec>, opts: PlatformOptions, handler: H) -> Result<(), PlatformError>
where
    E: Send + 'static,
    H: AppHandler<E>,
{
    #[cfg(windows)]
    {
        if !matches!(opts.backend, BackendChoice::Auto | BackendChoice::Windows) {
            let wanted = opts.backend;
            return Err(PlatformError::Unsupported(format!("the {wanted} backend needs Linux")));
        }
        winit_backend::run(initial, opts, handler, winit_backend::Flavor::Windows, None)
    }
    #[cfg(unix)]
    run_linux(initial, opts, handler)
}

/// [`run`] on Linux: pick the backend for the session.
#[cfg(unix)]
fn run_linux<E, H>(initial: Vec<SurfaceSpec>, opts: PlatformOptions, handler: H) -> Result<(), PlatformError>
where
    E: Send + 'static,
    H: AppHandler<E>,
{
    let needs_desktop = opts.expect_desktop || initial.iter().any(|s| s.mode == Mode::Desktop);
    // Only probe Wayland when it matters; X11 is probed lazily inside
    // `resolve` because connecting can start XWayland on GNOME.
    let wayland = match opts.backend {
        options::BackendChoice::X11 => None,
        _ => env::probe_wayland(),
    };
    // The X11 probe connection is kept and handed to the backend: while it
    // is open the X server has a client, so it cannot reset between our
    // probe and winit's own connection (see `x11::connect_display`).
    let mut x11_probe = None;
    let resolved = env::resolve(opts.backend, needs_desktop, wayland.as_ref(), || {
        if std::env::var_os("DISPLAY").is_none() {
            return false;
        }
        x11_probe = x11::X11Helper::connect(None).ok();
        x11_probe.is_some()
    })?;
    tracing::info!(backend = ?resolved, "starting platform backend");
    match resolved {
        env::Resolved::LayerShell => wayland::run(initial, opts, handler),
        env::Resolved::WinitX11 => {
            winit_backend::run(initial, opts, handler, winit_backend::Flavor::X11, x11_probe)
        }
        env::Resolved::WinitWayland => {
            winit_backend::run(initial, opts, handler, winit_backend::Flavor::Wayland, None)
        }
    }
}
