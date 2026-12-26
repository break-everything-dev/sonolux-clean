//! One-time setup: the system's helper and watcher, and the GL
//! display and configs.

use glutin::display::{Display, DisplayApiPreference, GlDisplay};
use raw_window_handle::HasDisplayHandle;
use sonolux_core::config::Mode;
use winit::event_loop::ActiveEventLoop;
#[cfg(unix)]
use winit::platform::x11::register_xlib_error_hook;

use super::App;
#[cfg(unix)]
use super::Flavor;
use crate::error::PlatformError;
use crate::gl::{find_config, GL_REQUIRED};
use crate::handler::AppHandler;
use crate::native::watcher;
use crate::native::Helper;
#[cfg(unix)]
use crate::options::X11GlApi;
use crate::proxy::Command;

impl<E: Send + 'static, H: AppHandler<E>> App<E, H> {
    /// One-time setup once winit has a display connection.
    pub(super) fn init(&mut self, el: &ActiveEventLoop) -> Result<(), PlatformError> {
        if self.flavor.has_helper() {
            let helper = match self.helper.take() {
                Some(probe) => probe,
                None => Helper::connect(None)?,
            };
            self.wm_name = helper.wm_name();
            self.monitors = helper.monitors();
            let compositing = helper.compositing();
            tracing::info!(
                wm = self.wm_name.as_deref().unwrap_or("none"),
                compositing,
                input_shape = helper.has_input_shape(),
                "window system"
            );
            if !compositing && self.initial.iter().any(|s| s.mode == Mode::Desktop) {
                tracing::warn!("no compositing manager: desktop surfaces will not be transparent");
            }
            let proxy = self.proxy.clone();
            match watcher::spawn(None, self.opts.watch_fullscreen_apps, move |ev| {
                proxy.send(Command::Internal(ev)).is_ok()
            }) {
                Ok(w) => self.watcher = Some(w),
                Err(e) => tracing::warn!("window watcher unavailable (no occlusion/hotplug events): {e}"),
            }
            self.helper = Some(helper);
        }
        self.init_gl(el)?;
        self.last_outputs = self.outputs(el);
        Ok(())
    }

    fn init_gl(&mut self, el: &ActiveEventLoop) -> Result<(), PlatformError> {
        let raw = el.display_handle().map_err(PlatformError::gl)?.as_raw();
        #[cfg(windows)]
        let (display, transparent) = {
            // Windows tells what OpenGL can do only through some window.
            let window = crate::native::HiddenWindow::new("STATIC")?;
            // SAFETY: the window lives as long as the display (`gl_window`).
            let display = unsafe { Display::new(raw, DisplayApiPreference::Wgl(Some(window.raw()?))) }
                .map_err(PlatformError::gl)?;
            self.gl_window = Some(window);
            let transparent = find_config(&display, true);
            (display, transparent)
        };
        #[cfg(unix)]
        let (display, transparent) = self.x11_or_wayland_display(raw)?;
        if transparent.is_none() {
            tracing::warn!("no GL config with an alpha channel: desktop surfaces cannot be transparent");
        }
        self.opaque_config = find_config(&display, false).or_else(|| transparent.clone());
        if self.opaque_config.is_none() {
            tracing::error!("no usable GL config: {GL_REQUIRED}");
        }
        self.transparent_config = transparent;
        let version = display.version_string();
        tracing::info!("GL platform: {version}");
        self.gl_display = Some(display);
        Ok(())
    }

    /// EGL, or GLX where that is the better or only choice on X11, and a
    /// config for transparent surfaces if there is one.
    #[cfg(unix)]
    fn x11_or_wayland_display(
        &self,
        raw: raw_window_handle::RawDisplayHandle,
    ) -> Result<(Display, Option<glutin::config::Config>), PlatformError> {
        let glx = || DisplayApiPreference::Glx(Box::new(register_xlib_error_hook));
        let first = match (self.flavor, self.opts.x11_gl) {
            (Flavor::X11, X11GlApi::Glx) => glx(),
            _ => DisplayApiPreference::Egl,
        };
        // SAFETY: the display handle comes from the running event loop, which
        // outlives `App` (and so the GL display).
        let mut display = unsafe { Display::new(raw, first) };
        if display.is_err() && self.flavor == Flavor::X11 && self.opts.x11_gl == X11GlApi::Auto {
            // SAFETY: as above.
            display = unsafe { Display::new(raw, glx()) };
        }
        let mut display = display.map_err(PlatformError::gl)?;
        let mut transparent = find_config(&display, true);
        // Mesa's EGL/X11 may not expose 32-bit ARGB visuals; GLX does.
        if transparent.is_none() && self.flavor == Flavor::X11 && self.opts.x11_gl == X11GlApi::Auto {
            // SAFETY: as above.
            if let Ok(glx_display) = unsafe { Display::new(raw, glx()) } {
                if let Some(cfg) = find_config(&glx_display, true) {
                    tracing::info!("EGL has no ARGB visual; using GLX for transparency");
                    display = glx_display;
                    transparent = Some(cfg);
                }
            }
        }
        Ok((display, transparent))
    }
}
