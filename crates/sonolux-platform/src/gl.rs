//! glutin helpers shared by the backends: config choice, one context per
//! surface, swap control, and noticing a lost context (GPU reset).

use std::cell::Cell;
use std::ffi::{c_void, CStr};
use std::num::NonZeroU32;
use std::sync::Arc;

use glutin::config::{Api as ConfigApi, Config, ConfigTemplateBuilder, GlConfig};
use glutin::context::{
    ContextApi, ContextAttributesBuilder, GlProfile, NotCurrentContext, NotCurrentGlContext,
    PossiblyCurrentContext, PossiblyCurrentGlContext, Robustness, Version,
};
use glutin::display::{Display, GlDisplay};
use glutin::error::ErrorKind as GlutinErrorKind;
use glutin::surface::{GlSurface, Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use raw_window_handle::RawWindowHandle;

use crate::error::PlatformError;
use crate::types::{GlApi, Size};

/// Configs usable for a surface: transparent ones need an alpha channel that
/// the window system composites (32-bit ARGB visual on X11).
pub(crate) fn find_config(display: &Display, transparent: bool) -> Option<Config> {
    // Windows composites every window that has an alpha channel (and asks for
    // it); its "transparency" attribute is about something else.
    let by_alpha = cfg!(windows);
    let template = ConfigTemplateBuilder::new()
        .with_alpha_size(if transparent { 8 } else { 0 })
        .with_transparency(transparent && !by_alpha)
        .build();
    // SAFETY: `find_configs` is unsafe only because the display must be valid,
    // which the caller guarantees by owning it.
    let configs = unsafe { display.find_configs(template) }.ok()?;
    configs
        .filter(|c| !transparent || by_alpha || c.supports_transparency().unwrap_or(false))
        // The renderer needs desktop OpenGL 3.3 core (see `create_context`).
        .filter(|c| c.api().contains(ConfigApi::OPENGL))
        .min_by_key(|c| config_rank(c, transparent))
}

/// Lower is better: 8-bit colour, the alpha we asked for, no
/// depth/stencil/multisampling (the renderer uses its own FBOs).
fn config_rank(c: &Config, transparent: bool) -> (bool, bool, u8, u8, u8, bool) {
    let alpha_ok = if transparent { c.alpha_size() == 8 } else { c.alpha_size() == 0 };
    (
        !alpha_ok,
        c.color_buffer_type().is_none(),
        c.depth_size(),
        c.stencil_size(),
        c.num_samples(),
        !c.hardware_accelerated(),
    )
}

/// `glGetGraphicsResetStatus`: `GL_NO_ERROR` (0) until the GPU was reset.
type ResetStatusFn = unsafe extern "system" fn() -> u32;

const GUILTY_CONTEXT_RESET: u32 = 0x8253;
const INNOCENT_CONTEXT_RESET: u32 = 0x8254;

/// One surface's GL state: its own context, window surface and function table.
pub(crate) struct GlTarget {
    // Field order is drop order: the surface goes before its context.
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    gl: Arc<glow::Context>,
    api: GlApi,
    /// Present for robust contexts (reset notification).
    reset_status: Option<ResetStatusFn>,
    /// The loss was reported already (once per context).
    lost: Cell<bool>,
    /// Shows the frames where a swap would lose their transparency.
    #[cfg(windows)]
    copy: std::cell::RefCell<Option<(crate::native::blend::FrameCopy, Size)>>,
}

impl std::fmt::Debug for GlTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlTarget").field("api", &self.api).finish_non_exhaustive()
    }
}

impl GlTarget {
    /// Create a context and window surface for `window` and make it current.
    ///
    /// # Safety
    /// `window` must be a valid native window of `display`'s platform that
    /// outlives the returned value.
    pub(crate) unsafe fn new(
        display: &Display,
        config: &Config,
        window: RawWindowHandle,
        size: Size,
    ) -> Result<Self, PlatformError> {
        let (not_current, api, robust) = create_context(display, config, Some(window))?;
        let attrs =
            SurfaceAttributesBuilder::<WindowSurface>::new().build(window, nz(size.width), nz(size.height));
        // SAFETY: forwarded from this function's contract.
        let surface = unsafe { display.create_window_surface(config, &attrs) }.map_err(PlatformError::gl)?;
        let context = not_current.make_current(&surface).map_err(PlatformError::gl)?;
        // SAFETY: the context is current and `get_proc_address` returns
        // pointers valid for it (and every context of this display).
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name: &CStr| display.get_proc_address(name).cast())
        };
        let reset_status = if robust { reset_status_fn(display) } else { None };
        tracing::debug!("GL context: robust {robust}, reset notification {}", reset_status.is_some());
        Ok(Self {
            surface,
            context,
            gl: Arc::new(gl),
            api,
            reset_status,
            lost: Cell::new(false),
            #[cfg(windows)]
            copy: std::cell::RefCell::default(),
        })
    }

    pub(crate) fn gl(&self) -> &Arc<glow::Context> {
        &self.gl
    }

    pub(crate) fn api(&self) -> GlApi {
        self.api
    }

    pub(crate) fn make_current(&self) -> Result<(), glutin::error::Error> {
        self.context.make_current(&self.surface)
    }

    pub(crate) fn resize(&self, size: Size) {
        self.surface.resize(&self.context, nz(size.width), nz(size.height));
        #[cfg(windows)]
        if let Some((_, now)) = &mut *self.copy.borrow_mut() {
            *now = size;
        }
    }

    /// Show frames through `copy` from now on, instead of swapping.
    #[cfg(windows)]
    pub(crate) fn show_through(&self, copy: crate::native::blend::FrameCopy, size: Size) {
        *self.copy.borrow_mut() = Some((copy, size));
    }

    pub(crate) fn swap(&self) -> Result<(), glutin::error::Error> {
        #[cfg(windows)]
        if let Some((copy, size)) = &mut *self.copy.borrow_mut() {
            if let Err(e) = copy.show(&self.gl, *size) {
                tracing::warn!("cannot show a frame: {e}");
            }
            return Ok(());
        }
        self.surface.swap_buffers(&self.context)
    }

    /// Has the context been lost? `result` is that of the last swap (the
    /// context is still current: `current`) or of a failed `make_current`
    /// (it is not). `EGL_CONTEXT_LOST` counts everywhere; robust contexts
    /// are also asked whether the GPU was reset, when current. Each loss is
    /// reported once; ordinary swap errors (a surface that is going away)
    /// are not losses.
    pub(crate) fn loss(&self, result: &Result<(), glutin::error::Error>, current: bool) -> Option<String> {
        if self.lost.get() {
            return None;
        }
        let reason = match result {
            Err(e) if e.error_kind() == GlutinErrorKind::ContextLost => {
                Some("the graphics context was lost (GPU reset or driver failure)".to_owned())
            }
            _ if !current => None,
            _ => self.reset_status.and_then(|f| {
                // SAFETY: the context is current (the caller just drew with
                // it) and the function takes no arguments.
                match unsafe { f() } {
                    0 => None,
                    GUILTY_CONTEXT_RESET => Some("the GPU was reset while Sonolux was drawing".to_owned()),
                    INNOCENT_CONTEXT_RESET => Some("the GPU was reset by another program".to_owned()),
                    _ => Some("the GPU was reset".to_owned()),
                }
            }),
        };
        if reason.is_some() {
            self.lost.set(true);
        }
        reason
    }

    /// `true`: block in swap until vblank; `false`: never block.
    pub(crate) fn set_vsync(&self, vsync: bool) {
        let interval = if vsync { SwapInterval::Wait(NonZeroU32::MIN) } else { SwapInterval::DontWait };
        if let Err(e) = self.surface.set_swap_interval(&self.context, interval) {
            tracing::debug!("cannot set swap interval: {e}");
        }
    }
}

fn nz(v: u32) -> NonZeroU32 {
    NonZeroU32::new(v).unwrap_or(NonZeroU32::MIN)
}

/// Message used whenever a usable OpenGL 3.3 core context cannot be had.
pub(crate) const GL_REQUIRED: &str = "OpenGL 3.3 core profile is required \
     (OpenGL ES-only drivers are not supported)";

/// Desktop OpenGL 3.3 core, the only API the renderer targets. There is
/// deliberately no OpenGL ES fallback: the renderer's GLSL 3.30 shaders do
/// not compile on GLES, so a GLES context would only produce a blank surface
/// with the real error buried in a log. Failing here closes the surface with
/// a clear message instead.
///
/// A robust context ("lose context on reset") is asked for first, so a GPU
/// reset is reported instead of leaving a frozen or garbled picture; drivers
/// without robustness get an ordinary context. Returns whether it is robust.
pub(crate) fn create_context(
    display: &Display,
    config: &Config,
    window: Option<RawWindowHandle>,
) -> Result<(NotCurrentContext, GlApi, bool), PlatformError> {
    let attrs = |robustness| {
        ContextAttributesBuilder::new()
            .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
            .with_profile(GlProfile::Core)
            .with_robustness(robustness)
            .build(window)
    };
    // SAFETY: `config` belongs to `display`; the raw handle is only used
    // as a hint for context creation.
    if let Ok(ctx) = unsafe { display.create_context(config, &attrs(Robustness::RobustLoseContextOnReset)) } {
        return Ok((ctx, GlApi::Gl, true));
    }
    // SAFETY: as above.
    match unsafe { display.create_context(config, &attrs(Robustness::NotRobust)) } {
        Ok(ctx) => Ok((ctx, GlApi::Gl, false)),
        Err(e) => Err(PlatformError::Gl(format!("{GL_REQUIRED}: {e}"))),
    }
}

/// `glGetGraphicsResetStatus` (core in 4.5, or the ARB/KHR extension).
fn reset_status_fn(display: &Display) -> Option<ResetStatusFn> {
    [c"glGetGraphicsResetStatus", c"glGetGraphicsResetStatusARB", c"glGetGraphicsResetStatusKHR"]
        .into_iter()
        .map(|name| display.get_proc_address(name))
        .find(|p| !p.is_null())
        // SAFETY: a non-null pointer for this name is the GL entry point
        // with exactly this signature.
        .map(|p| unsafe { std::mem::transmute::<*const c_void, ResetStatusFn>(p) })
}
