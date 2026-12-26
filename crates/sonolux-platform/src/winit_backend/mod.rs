//! winit backend: X11 sessions, XWayland desktop mode on Wayland compositors
//! without layer-shell (GNOME/Mutter), native Wayland toplevels there, and
//! Windows.
//!
//! What winit does not offer (monitors with their panels, desktop hints, a
//! watcher for full-screen applications) comes from `crate::native`: `x11`
//! on Linux, `windows` on Windows, with the same names.
//!
//! X11 desktop surfaces are created unmapped by winit with an ARGB visual,
//! then [`Helper::prepare_desktop`] sets the EWMH/ICCCM hints and the
//! empty input shape on our own x11rb connection before mapping, so the
//! window manager sees the final state when it first manages the window.
//!
//! Modules: `setup` (display connection, GL configs), `create` (windows and
//! their GL surfaces), `events` (commands and window events), `outputs`
//! (monitors, hotplug, occlusion) and `frame` (drawing and scheduling).

mod create;
mod events;
mod frame;
mod outputs;
mod setup;

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use glutin::config::Config;
use glutin::display::Display;
use sonolux_core::config::{Mode, X11WindowType};
use sonolux_core::output::OutputInfo;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
#[cfg(unix)]
use winit::platform::wayland::EventLoopBuilderExtWayland;
#[cfg(unix)]
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::window::{Window, WindowId};

use crate::error::PlatformError;
use crate::gl::GlTarget;
use crate::handler::AppHandler;
use crate::native::outputs::Monitor;
use crate::native::watcher::Watcher;
use crate::native::{Helper, NativeWindow};
use crate::options::PlatformOptions;
use crate::pacing::{CursorAutoHide, DoubleClick, FrameTimer};
use crate::proxy::{Command, PlatformProxy};
use crate::spec::{Rect, SurfaceSpec};
use crate::types::{Size, SurfaceId};

/// Which winit platform to force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    #[cfg(unix)]
    X11,
    #[cfg(unix)]
    Wayland,
    #[cfg(windows)]
    Windows,
}

impl Flavor {
    /// The system's own helper knows the monitors and does desktop surfaces.
    /// (Wayland tells a client neither.)
    pub(crate) fn has_helper(self) -> bool {
        #[cfg(unix)]
        return self == Self::X11;
        #[cfg(windows)]
        return true;
    }
}

/// How often the Wayland flavor re-reads the monitor list (no hotplug events
/// in winit 0.30); piggybacks on wakeups that happen anyway.
const MONITOR_POLL: Duration = Duration::from_secs(2);

struct WSurf {
    // Field order: GL goes before the window it renders to.
    gl: Option<GlTarget>,
    window: Window,
    spec: SurfaceSpec,
    mode: Mode,
    /// The window as the helper knows it.
    handle: Option<NativeWindow>,
    /// Resolved X11 window type (desktop surfaces).
    x11_kind: Option<X11WindowType>,
    /// Monitor the desktop surface was placed on.
    monitor: Option<Monitor>,
    output_name: Option<String>,
    size: Size,
    scale: f64,
    idle: bool,
    force_draw: bool,
    redraw_requested: bool,
    timer: FrameTimer,
    occluded: bool,
    hints_reasserted: bool,
    /// Fallback re-application time of the empty input region (no watcher).
    reapply_input_at: Option<Instant>,
    cursor_pos: (f64, f64),
    clicks: DoubleClick,
}

struct App<E: Send + 'static, H: AppHandler<E>> {
    flavor: Flavor,
    handler: H,
    proxy: PlatformProxy<E>,
    opts: PlatformOptions,
    initial: Vec<SurfaceSpec>,
    started: bool,
    gl_display: Option<Display>,
    /// Keeps OpenGL loaded (Windows).
    #[cfg(windows)]
    gl_window: Option<crate::native::HiddenWindow>,
    transparent_config: Option<Config>,
    opaque_config: Option<Config>,
    surfaces: BTreeMap<SurfaceId, WSurf>,
    by_window: HashMap<WindowId, SurfaceId>,
    helper: Option<Helper>,
    watcher: Option<Watcher>,
    monitors: Vec<Monitor>,
    wm_name: Option<String>,
    active_fullscreen: Option<Rect>,
    next_idle_tick: Option<Instant>,
    cursor: CursorAutoHide,
    cursor_focus: Option<SurfaceId>,
    last_outputs: Vec<OutputInfo>,
    next_monitor_poll: Option<Instant>,
    quit: bool,
    error: Option<PlatformError>,
}

impl<E: Send + 'static, H: AppHandler<E>> ApplicationHandler<Command<E>> for App<E, H> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.started {
            return;
        }
        self.started = true;
        if let Err(e) = self.init(el) {
            tracing::error!("platform initialisation failed: {e}");
            self.error = Some(e);
            el.exit();
            return;
        }
        self.handler.started(&self.proxy);
        for spec in std::mem::take(&mut self.initial) {
            self.create(el, SurfaceId::next(), spec);
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, cmd: Command<E>) {
        self.command(el, cmd);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        if let Some(&id) = self.by_window.get(&window_id) {
            self.window_event_for(el, id, event);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.started && self.error.is_none() {
            self.schedule(el);
        }
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.shutdown();
    }
}

/// Run the winit backend until quit.
pub(crate) fn run<E, H>(
    initial: Vec<SurfaceSpec>,
    opts: PlatformOptions,
    handler: H,
    flavor: Flavor,
    helper: Option<Helper>,
) -> Result<(), PlatformError>
where
    E: Send + 'static,
    H: AppHandler<E>,
{
    #[cfg_attr(windows, allow(unused_mut))]
    let mut builder = EventLoop::<Command<E>>::with_user_event();
    #[cfg(unix)]
    match flavor {
        Flavor::X11 => builder.with_x11(),
        Flavor::Wayland => builder.with_wayland(),
    };
    let event_loop = builder.build().map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    let proxy = PlatformProxy::winit(event_loop.create_proxy());
    let mut app = App {
        flavor,
        handler,
        proxy,
        cursor: CursorAutoHide::new(opts.cursor_hide_delay),
        opts,
        initial,
        started: false,
        gl_display: None,
        #[cfg(windows)]
        gl_window: None,
        transparent_config: None,
        opaque_config: None,
        surfaces: BTreeMap::new(),
        by_window: HashMap::new(),
        // The probe connection from backend selection, reused by `init`.
        helper,
        watcher: None,
        monitors: Vec::new(),
        wm_name: None,
        active_fullscreen: None,
        next_idle_tick: None,
        cursor_focus: None,
        last_outputs: Vec::new(),
        next_monitor_poll: None,
        quit: false,
        error: None,
    };
    event_loop.run_app(&mut app).map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    match app.error.take() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
