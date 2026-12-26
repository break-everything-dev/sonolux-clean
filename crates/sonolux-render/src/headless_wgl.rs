//! An OpenGL context without a visible window on Windows.
//!
//! Windows ties every context to a window, so this one gets a hidden window
//! of its own. An OpenGL 3.3 core context can only be asked for through a
//! function that an older kind of context provides: that one comes first and
//! is thrown away.

use std::ffi::{c_void, CString};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{GetDC, ReleaseDC, HDC};
use windows_sys::Win32::Graphics::OpenGL::{
    wglCreateContext, wglDeleteContext, wglGetCurrentContext, wglGetProcAddress, wglMakeCurrent,
    ChoosePixelFormat, SetPixelFormat, HGLRC, PFD_DOUBLEBUFFER, PFD_DRAW_TO_WINDOW, PFD_MAIN_PLANE,
    PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA, PIXELFORMATDESCRIPTOR,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_OVERLAPPED};

use crate::RenderError;

/// `wglCreateContextAttribsARB`.
type CreateContextAttribs = unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC;

/// Name-value pairs for an OpenGL 3.3 core context, from `WGL_ARB_create_context`
/// and `WGL_ARB_create_context_profile`.
const CORE_3_3: [i32; 7] = [0x2091, 3, 0x2092, 3, 0x9126, 1, 0];

/// The context and the hidden window it belongs to.
pub(crate) struct HeadlessContext {
    window: HWND,
    dc: HDC,
    context: HGLRC,
    opengl32: *mut c_void,
}

fn last_error(what: &str) -> RenderError {
    RenderError::Context(format!("{what}: {}", std::io::Error::last_os_error()))
}

impl HeadlessContext {
    pub(crate) fn new() -> Result<Self, RenderError> {
        let class = sonolux_core::windows::wide("STATIC");
        let library = sonolux_core::windows::wide("opengl32.dll");
        // SAFETY: the names are zero-terminated; "STATIC" is a window class
        // every process has. What was made so far is freed by `Drop`.
        let mut this = unsafe {
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                16,
                16,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if window.is_null() {
                return Err(last_error("cannot create a hidden window"));
            }
            Self {
                window,
                dc: GetDC(window),
                context: std::ptr::null_mut(),
                opengl32: LoadLibraryW(library.as_ptr()),
            }
        };
        this.context = this.open()?;
        this.make_current()?;
        Ok(this)
    }

    fn open(&self) -> Result<HGLRC, RenderError> {
        // SAFETY: plain data that may be all zeros.
        let mut wanted: PIXELFORMATDESCRIPTOR = unsafe { std::mem::zeroed() };
        wanted.nSize = size_of::<PIXELFORMATDESCRIPTOR>() as u16;
        wanted.nVersion = 1;
        wanted.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER;
        wanted.iPixelType = PFD_TYPE_RGBA;
        wanted.cColorBits = 24;
        wanted.cAlphaBits = 8;
        wanted.iLayerType = PFD_MAIN_PLANE as u8;
        // SAFETY: `dc` is the hidden window's, alive as long as `self`; the
        // function pointer is called with the signature its extension defines.
        unsafe {
            let format = ChoosePixelFormat(self.dc, &wanted);
            if format == 0 || SetPixelFormat(self.dc, format, &wanted) == 0 {
                return Err(last_error("no OpenGL pixel format"));
            }
            let old = wglCreateContext(self.dc);
            if old.is_null() || wglMakeCurrent(self.dc, old) == 0 {
                return Err(last_error("cannot create an OpenGL context"));
            }
            let context = match wglGetProcAddress(c"wglCreateContextAttribsARB".as_ptr().cast()) {
                Some(create) => {
                    let create: CreateContextAttribs = std::mem::transmute(create);
                    create(self.dc, std::ptr::null_mut(), CORE_3_3.as_ptr())
                }
                None => std::ptr::null_mut(),
            };
            wglMakeCurrent(std::ptr::null_mut(), std::ptr::null_mut());
            wglDeleteContext(old);
            if context.is_null() {
                return Err(RenderError::Context(
                    "the graphics driver has no OpenGL 3.3 (install the driver of your graphics card)".into(),
                ));
            }
            Ok(context)
        }
    }

    /// How the context was opened, for logs.
    pub(crate) fn description(&self) -> &str {
        "WGL"
    }

    pub(crate) fn make_current(&self) -> Result<(), RenderError> {
        // SAFETY: the window and the context live as long as `self`.
        unsafe {
            if wglGetCurrentContext() == self.context || wglMakeCurrent(self.dc, self.context) != 0 {
                return Ok(());
            }
        }
        Err(last_error("cannot use the OpenGL context"))
    }

    pub(crate) fn proc_address(&self, name: &str) -> *const c_void {
        let Ok(name) = CString::new(name) else { return std::ptr::null() };
        // SAFETY: the name is zero-terminated and the context is current.
        let found = unsafe { wglGetProcAddress(name.as_ptr().cast()) }.map_or(0, |f| f as usize);
        // Failure is null or, with some drivers, a small number. The oldest
        // functions are in the library itself.
        if !matches!(found, 0..=3 | usize::MAX) {
            return found as *const c_void;
        }
        // SAFETY: as above; the library stays loaded.
        unsafe { GetProcAddress(self.opengl32, name.as_ptr().cast()) }
            .map_or(std::ptr::null(), |f| f as *const c_void)
    }
}

impl Drop for HeadlessContext {
    fn drop(&mut self) {
        // SAFETY: all of these belong to `self` and are not used again.
        unsafe {
            if !self.context.is_null() {
                if wglGetCurrentContext() == self.context {
                    wglMakeCurrent(std::ptr::null_mut(), std::ptr::null_mut());
                }
                wglDeleteContext(self.context);
            }
            ReleaseDC(self.window, self.dc);
            DestroyWindow(self.window);
        }
    }
}
