//! A one-off OpenGL context on the display server, without any window: could
//! the visualizer draw here right now, and on which renderer?
//!
//! Used by `sonolux doctor` and by the visualizer itself (in a child
//! process) to notice that a GPU which had failed works again. It connects
//! the way the visualizer would ([`BackendChoice`]), picks a config the same
//! way and creates the same OpenGL 3.3 core context, then makes it current
//! without a surface (`EGL_KHR_surfaceless_context` / GLX 1.4 with
//! `GLX_ARB_create_context`). Windows needs a window for that: a hidden one.

#[cfg(unix)]
use std::ffi::CStr;
#[cfg(unix)]
use std::ptr::NonNull;
use std::sync::Arc;

#[cfg(unix)]
use glutin::context::{NotCurrentContext, PossiblyCurrentContext};
#[cfg(unix)]
use glutin::display::GlDisplay;
use glutin::display::{Display, DisplayApiPreference};
#[cfg(unix)]
use raw_window_handle::HasDisplayHandle;
use raw_window_handle::RawDisplayHandle;
#[cfg(unix)]
use raw_window_handle::WaylandDisplayHandle;
#[cfg(unix)]
use wayland_client::Connection;

use crate::error::PlatformError;
#[cfg(unix)]
use crate::gl::create_context;
use crate::gl::{find_config, GL_REQUIRED};
use crate::options::BackendChoice;

/// Create a context on this session's display and call `f` with it current.
///
/// `backend` is the backend the visualizer would use (`X11` covers XWayland;
/// anything else connects to the Wayland compositor). `transparent` prefers
/// a config with alpha, as desktop surfaces need (falling back to an opaque
/// one, as the visualizer does).
pub fn with_probe_context<R>(
    backend: BackendChoice,
    transparent: bool,
    f: impl FnOnce(&Arc<glow::Context>) -> R,
) -> Result<R, PlatformError> {
    #[cfg(windows)]
    return match backend {
        BackendChoice::Auto | BackendChoice::Windows => probe_windows(transparent, f),
        other => Err(PlatformError::Unsupported(format!("the {other} backend needs Linux"))),
    };
    #[cfg(unix)]
    match backend {
        BackendChoice::X11 => probe_x11(transparent, f),
        _ => probe_wayland(transparent, f),
    }
}

#[cfg(windows)]
fn probe_windows<R>(transparent: bool, f: impl FnOnce(&Arc<glow::Context>) -> R) -> Result<R, PlatformError> {
    use crate::gl::GlTarget;
    use crate::types::Size;
    let window = crate::native::HiddenWindow::new("STATIC")?;
    let drawn = crate::native::HiddenWindow::new("STATIC")?;
    let raw = RawDisplayHandle::Windows(raw_window_handle::WindowsDisplayHandle::new());
    // SAFETY: both windows outlive everything made from them below.
    let display = unsafe { Display::new(raw, DisplayApiPreference::Wgl(Some(window.raw()?))) }
        .map_err(PlatformError::gl)?;
    let config = find_config(&display, transparent)
        .or_else(|| find_config(&display, false))
        .ok_or_else(|| PlatformError::Gl(format!("no usable GL config: {GL_REQUIRED}")))?;
    // SAFETY: as above. The context is current from here on.
    let target = unsafe { GlTarget::new(&display, &config, drawn.raw()?, Size::new(16, 16)) }?;
    let out = f(target.gl());
    drop(target);
    Ok(out)
}

#[cfg(unix)]
fn probe_wayland<R>(transparent: bool, f: impl FnOnce(&Arc<glow::Context>) -> R) -> Result<R, PlatformError> {
    let conn = Connection::connect_to_env().map_err(PlatformError::wayland)?;
    let ptr = NonNull::new(conn.backend().display_ptr().cast())
        .ok_or_else(|| PlatformError::Wayland("no wl_display pointer (system backend missing)".into()))?;
    let raw = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(ptr));
    // SAFETY: the wl_display belongs to `conn`, which outlives `display`
    // (both live until the end of this function, `display` dropped first).
    let display = unsafe { Display::new(raw, DisplayApiPreference::Egl) }.map_err(PlatformError::gl)?;
    let out = with_context(&display, transparent, f);
    drop(display);
    drop(conn);
    out
}

#[cfg(unix)]
fn probe_x11<R>(transparent: bool, f: impl FnOnce(&Arc<glow::Context>) -> R) -> Result<R, PlatformError> {
    use winit::platform::x11::{register_xlib_error_hook, EventLoopBuilderExtX11};
    let event_loop =
        winit::event_loop::EventLoop::builder().with_x11().build().map_err(PlatformError::x11)?;
    let owned = event_loop.owned_display_handle();
    let raw = owned.display_handle().map_err(PlatformError::gl)?.as_raw();
    // EGL first, then GLX when EGL is missing or has no ARGB config (Mesa's
    // EGL on X11 may lack one): the visualizer's own order.
    // SAFETY: the display connection belongs to `event_loop`, which outlives
    // every `Display` created here.
    let egl = unsafe { Display::new(raw, DisplayApiPreference::Egl) };
    let display = match egl {
        Ok(d) if !transparent || find_config(&d, true).is_some() => d,
        egl => {
            // SAFETY: as above.
            match unsafe { Display::new(raw, DisplayApiPreference::Glx(Box::new(register_xlib_error_hook))) }
            {
                Ok(glx) => glx,
                Err(e) => egl.map_err(|_| PlatformError::gl(e))?,
            }
        }
    };
    let out = with_context(&display, transparent, f);
    drop(display);
    drop(event_loop);
    out
}

#[cfg(unix)]
fn with_context<R>(
    display: &Display,
    transparent: bool,
    f: impl FnOnce(&Arc<glow::Context>) -> R,
) -> Result<R, PlatformError> {
    let config = find_config(display, transparent)
        .or_else(|| find_config(display, false))
        .ok_or_else(|| PlatformError::Gl(format!("no usable GL config: {GL_REQUIRED}")))?;
    let (context, _, _) = create_context(display, &config, None)?;
    let surfaceless =
        |e: glutin::error::Error| PlatformError::Gl(format!("cannot draw without a window: {e}"));
    let context: PossiblyCurrentContext = match context {
        NotCurrentContext::Egl(c) => {
            PossiblyCurrentContext::Egl(c.make_current_surfaceless().map_err(surfaceless)?)
        }
        NotCurrentContext::Glx(c) => {
            PossiblyCurrentContext::Glx(c.make_current_surfaceless().map_err(surfaceless)?)
        }
        #[allow(unreachable_patterns)]
        _ => return Err(PlatformError::Gl("unsupported GL platform".into())),
    };
    // SAFETY: the context is current; `get_proc_address` returns entry
    // points valid for it.
    let gl = Arc::new(unsafe {
        glow::Context::from_loader_function_cstr(|name: &CStr| display.get_proc_address(name).cast())
    });
    let out = f(&gl);
    drop(gl);
    drop(context);
    Ok(out)
}
