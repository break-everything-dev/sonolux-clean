//! An OpenGL context without a window through EGL (no window system needed).
//!
//! Display selection, in order: Mesa's surfaceless platform, the EGL device
//! platform (first device), then the default display. The context is
//! OpenGL 3.3 core; it is made current without a surface when
//! `EGL_KHR_surfaceless_context` is available, otherwise with a tiny pbuffer.

use std::ffi::c_void;

use khronos_egl as egl;

use crate::RenderError;

type Egl = egl::DynamicInstance<egl::EGL1_5>;

const PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
const PLATFORM_DEVICE_EXT: egl::Enum = 0x313F;

#[derive(Debug, Clone, Copy)]
enum Platform {
    Surfaceless,
    Device,
    Default,
}

/// The context and what it was made from.
pub(crate) struct HeadlessContext {
    egl: Egl,
    display: egl::Display,
    context: egl::Context,
    surface: Option<egl::Surface>,
    description: String,
}

impl HeadlessContext {
    pub(crate) fn new() -> Result<Self, RenderError> {
        // SAFETY: loads the system libEGL; its symbols are only used through
        // the typed wrapper.
        let egl = unsafe { Egl::load_required() }
            .map_err(|e| RenderError::Context(format!("cannot load libEGL.so.1: {e}")))?;
        let mut errors = Vec::new();
        for platform in [Platform::Surfaceless, Platform::Device, Platform::Default] {
            match Self::open(&egl, platform) {
                Ok((display, context, surface, description)) => {
                    return Ok(Self { egl, display, context, surface, description });
                }
                Err(e) => errors.push(format!("{platform:?}: {e}")),
            }
        }
        Err(RenderError::Context(format!("no usable EGL display ({})", errors.join("; "))))
    }

    fn open(
        egl: &Egl,
        platform: Platform,
    ) -> Result<(egl::Display, egl::Context, Option<egl::Surface>, String), String> {
        let client_ext = egl.query_string(None, egl::EXTENSIONS).map(|s| s.to_string_lossy().into_owned());
        let has_client = |name: &str| client_ext.as_deref().is_ok_and(|s| s.split(' ').any(|e| e == name));
        let display = match platform {
            Platform::Surfaceless => {
                if !has_client("EGL_MESA_platform_surfaceless") {
                    return Err("EGL_MESA_platform_surfaceless not supported".into());
                }
                // SAFETY: the surfaceless platform takes no native display.
                unsafe {
                    egl.get_platform_display(
                        PLATFORM_SURFACELESS_MESA,
                        egl::DEFAULT_DISPLAY,
                        &[egl::ATTRIB_NONE],
                    )
                }
                .map_err(|e| e.to_string())?
            }
            Platform::Device => {
                if !has_client("EGL_EXT_platform_device") {
                    return Err("EGL_EXT_platform_device not supported".into());
                }
                let device = first_device(egl)?;
                // SAFETY: `device` is an EGLDeviceEXT returned by eglQueryDevicesEXT.
                unsafe { egl.get_platform_display(PLATFORM_DEVICE_EXT, device, &[egl::ATTRIB_NONE]) }
                    .map_err(|e| e.to_string())?
            }
            Platform::Default => {
                // SAFETY: EGL_DEFAULT_DISPLAY is always a valid argument.
                unsafe { egl.get_display(egl::DEFAULT_DISPLAY) }.ok_or("no default display")?
            }
        };
        egl.initialize(display).map_err(|e| format!("eglInitialize: {e}"))?;
        egl.bind_api(egl::OPENGL_API).map_err(|e| format!("eglBindAPI(OpenGL): {e}"))?;
        let config_attribs = [
            egl::SURFACE_TYPE,
            egl::PBUFFER_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            8,
            egl::NONE,
        ];
        let config = egl
            .choose_first_config(display, &config_attribs)
            .map_err(|e| format!("eglChooseConfig: {e}"))?
            .ok_or("no OpenGL-capable EGL config")?;
        let context_attribs = [
            egl::CONTEXT_MAJOR_VERSION,
            3,
            egl::CONTEXT_MINOR_VERSION,
            3,
            egl::CONTEXT_OPENGL_PROFILE_MASK,
            egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
            egl::NONE,
        ];
        let context = egl
            .create_context(display, config, None, &context_attribs)
            .map_err(|e| format!("eglCreateContext(3.3 core): {e}"))?;
        let display_ext =
            egl.query_string(Some(display), egl::EXTENSIONS).map(|s| s.to_string_lossy().into_owned());
        let surfaceless = display_ext.is_ok_and(|s| s.split(' ').any(|e| e == "EGL_KHR_surfaceless_context"));
        let surface = if surfaceless && egl.make_current(display, None, None, Some(context)).is_ok() {
            None
        } else {
            let attribs = [egl::WIDTH, 16, egl::HEIGHT, 16, egl::NONE];
            let surface = egl.create_pbuffer_surface(display, config, &attribs).map_err(|e| {
                let _ = egl.destroy_context(display, context);
                format!("eglCreatePbufferSurface: {e}")
            })?;
            egl.make_current(display, Some(surface), Some(surface), Some(context)).map_err(|e| {
                let _ = egl.destroy_surface(display, surface);
                let _ = egl.destroy_context(display, context);
                format!("eglMakeCurrent: {e}")
            })?;
            Some(surface)
        };
        let description = format!("{platform:?}{}", if surface.is_some() { " (pbuffer)" } else { "" });
        Ok((display, context, surface, description))
    }

    /// How the context was opened, for logs.
    pub(crate) fn description(&self) -> &str {
        &self.description
    }

    pub(crate) fn make_current(&self) -> Result<(), RenderError> {
        if self.egl.get_current_context() == Some(self.context) {
            return Ok(());
        }
        self.egl
            .make_current(self.display, self.surface, self.surface, Some(self.context))
            .map_err(|e| RenderError::Context(format!("eglMakeCurrent: {e}")))
    }

    pub(crate) fn proc_address(&self, name: &str) -> *const c_void {
        self.egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const c_void)
    }
}

impl Drop for HeadlessContext {
    fn drop(&mut self) {
        // The display is shared process-wide (other renderers may use it), so
        // it is deliberately not terminated.
        let _ = self.egl.make_current(self.display, None, None, None);
        if let Some(s) = self.surface {
            let _ = self.egl.destroy_surface(self.display, s);
        }
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}

fn first_device(egl: &Egl) -> Result<*mut c_void, String> {
    type QueryDevices = unsafe extern "system" fn(i32, *mut *mut c_void, *mut i32) -> u32;
    let f = egl.get_proc_address("eglQueryDevicesEXT").ok_or("eglQueryDevicesEXT missing")?;
    // SAFETY: eglQueryDevicesEXT has exactly this signature (EGL_EXT_device_enumeration).
    let query: QueryDevices = unsafe { std::mem::transmute::<extern "system" fn(), QueryDevices>(f) };
    let mut devices = [std::ptr::null_mut::<c_void>(); 8];
    let mut count = 0;
    // SAFETY: the array holds `devices.len()` entries and `count` is a valid out pointer.
    let ok = unsafe { query(devices.len() as i32, devices.as_mut_ptr(), &mut count) };
    if ok == 0 || count <= 0 {
        return Err("no EGL devices".into());
    }
    Ok(devices[0])
}
