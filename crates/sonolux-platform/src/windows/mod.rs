//! What the winit backend needs from Windows beyond winit: the monitors with
//! their work areas, window styles for desktop surfaces, and a watcher for
//! full-screen applications and monitor changes.
//!
//! It mirrors `x11` (the same names and roles), so the winit backend is one
//! piece of code for both systems.

pub(crate) mod blend;
pub(crate) mod env;
pub(crate) mod outputs;
pub(crate) mod watcher;

use std::cell::Cell;

use glutin::config::Config;
use glutin::display::Display;
use sonolux_core::config::{Layer, X11WindowType};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Dwm::DwmIsCompositionEnabled;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetWindowLongPtrW, PostMessageW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, CW_USEDEFAULT, GWL_EXSTYLE, HWND_BOTTOM, HWND_TOPMOST, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, WM_CLOSE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_OVERLAPPED,
};

use self::outputs::Monitor;
use crate::error::PlatformError;
use crate::spec::Rect;

/// A window handle as a plain number, as `raw-window-handle` gives it.
pub(crate) type NativeWindow = isize;

/// Whether a layer stacks above normal windows.
pub(crate) fn above(layer: Layer) -> bool {
    matches!(layer, Layer::Top | Layer::Overlay)
}

/// X11 window types mean nothing here; a desktop surface is one kind of window.
pub fn resolve_x11_window_type(_: X11WindowType, _wm: Option<&str>, _: Layer) -> X11WindowType {
    X11WindowType::NormalBelow
}

/// Never focused, not in the taskbar or Alt+Tab, clicks fall through.
const DESKTOP_STYLES: u32 = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;

/// The system calls of the winit backend.
#[derive(Debug, Default)]
pub(crate) struct Helper {
    /// Whether frames must be copied to be see-through (`blend.rs`); unknown
    /// until the first desktop surface.
    copies: Cell<Option<bool>>,
}

/// A layered window shows nothing until this is called. No flags: the
/// picture's own transparency counts.
fn accept_alpha(window: NativeWindow) {
    // SAFETY: only changes how the window is composited.
    unsafe { SetLayeredWindowAttributes(window as HWND, 0, 0, 0) };
}

impl Helper {
    pub(crate) fn connect(_display: Option<&str>) -> Result<Self, PlatformError> {
        Ok(Self::default())
    }

    /// Whether the frames of desktop surfaces must be copied. Finds out the
    /// first time; `SONOLUX_WINDOWS_LAYER` (`direct` or `copy`) decides
    /// instead if set.
    pub(crate) fn copies_frames(&self, display: &Display, config: &Config) -> bool {
        if let Some(known) = self.copies.get() {
            return known;
        }
        let copies = match std::env::var("SONOLUX_WINDOWS_LAYER").as_deref() {
            Ok("direct") => false,
            Ok("copy") => true,
            _ => !blend::works(display, config),
        };
        if copies {
            tracing::info!("the desktop layer is shown by copying its frames (the driver cannot blend them)");
        }
        self.copies.set(Some(copies));
        copies
    }

    /// Windows 10 and later always have these.
    pub(crate) fn has_input_shape(&self) -> bool {
        true
    }

    pub(crate) fn wm_name(&self) -> Option<String> {
        Some("Windows".into())
    }

    /// Whether the desktop is composited (needed for transparency; always so
    /// since Windows 8, except in some remote sessions).
    pub(crate) fn compositing(&self) -> bool {
        let mut on = 0;
        // SAFETY: writes one BOOL into a live local.
        unsafe { DwmIsCompositionEnabled(&mut on) == 0 && on != 0 }
    }

    pub(crate) fn monitors(&self) -> Vec<Monitor> {
        outputs::query_monitors()
    }

    /// The part of `monitor` that the taskbar leaves free.
    pub(crate) fn work_area(&self, monitor: &Monitor) -> Option<Rect> {
        Some(monitor.work)
    }

    /// Styles of a desktop surface: not in the taskbar or Alt+Tab, never
    /// focused, clicks fall through, and stacked for its layer.
    pub(crate) fn prepare_desktop(
        &self,
        window: NativeWindow,
        _kind: X11WindowType,
        layer: Layer,
        click_through: bool,
    ) -> Result<(), PlatformError> {
        let hwnd = window as HWND;
        let copies = self.copies.get() == Some(true);
        let mut style = DESKTOP_STYLES;
        if !click_through {
            style &= !WS_EX_TRANSPARENT;
            if !copies {
                style &= !WS_EX_LAYERED;
            }
        }
        // SAFETY: `window` is a live window of this thread; the calls only
        // change its styles and stacking.
        unsafe {
            let old = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, old | style as isize);
        }
        if click_through && !copies {
            accept_alpha(window);
        }
        self.restack(window, layer)
    }

    /// Nothing to undo: Windows keeps the styles.
    pub(crate) fn set_click_through(&self, _window: NativeWindow) -> Result<(), PlatformError> {
        Ok(())
    }

    /// Put a desktop surface where its layer belongs.
    pub(crate) fn restack(&self, window: NativeWindow, layer: Layer) -> Result<(), PlatformError> {
        let place = if above(layer) { HWND_TOPMOST } else { HWND_BOTTOM };
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        // SAFETY: as in `prepare_desktop`.
        if unsafe { SetWindowPos(window as HWND, place, 0, 0, 0, 0, flags) } == 0 {
            return Err(PlatformError::Window(std::io::Error::last_os_error().to_string()));
        }
        Ok(())
    }

    pub(crate) fn reassert_desktop_state(
        &self,
        window: NativeWindow,
        layer: Layer,
    ) -> Result<(), PlatformError> {
        self.restack(window, layer)
    }

    /// Windows decides by itself when a full-screen window skips composition.
    pub(crate) fn set_bypass_compositor(&self, _: NativeWindow, _: u32) -> Result<(), PlatformError> {
        Ok(())
    }

    pub(crate) fn watch_window(&self, _ctl: NativeWindow, _: NativeWindow, _click: bool, _top: bool) {}

    /// Ask the watcher thread to end.
    pub(crate) fn stop_watcher(&self, ctl: NativeWindow) {
        // SAFETY: posting to a window that is gone fails harmlessly.
        unsafe { PostMessageW(ctl as HWND, WM_CLOSE, 0, 0) };
    }
}

/// An invisible window of this thread: OpenGL on Windows needs some window
/// before it says what it can do, and the watcher needs one for messages.
#[derive(Debug)]
pub(crate) struct HiddenWindow(pub(crate) NativeWindow);

impl HiddenWindow {
    /// `class` must be a registered window class (or a system one).
    pub(crate) fn new(class: &str) -> Result<Self, PlatformError> {
        Self::create(class, WS_OVERLAPPED, 0, CW_USEDEFAULT, CW_USEDEFAULT, 16)
    }

    /// A square without a frame, not shown yet.
    pub(crate) fn popup(style: u32, ex_style: u32, x: i32, y: i32, side: i32) -> Result<Self, PlatformError> {
        Self::create("STATIC", style, ex_style, x, y, side)
    }

    fn create(
        class: &str,
        style: u32,
        ex_style: u32,
        x: i32,
        y: i32,
        side: i32,
    ) -> Result<Self, PlatformError> {
        let name = sonolux_core::windows::wide(class);
        // SAFETY: `name` is zero-terminated and outlives the call; no
        // parameter pointers are passed.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                name.as_ptr(),
                std::ptr::null(),
                style,
                x,
                y,
                side,
                side,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(PlatformError::Window(std::io::Error::last_os_error().to_string()));
        }
        Ok(Self(hwnd as NativeWindow))
    }

    pub(crate) fn raw(&self) -> Result<raw_window_handle::RawWindowHandle, PlatformError> {
        let hwnd = std::num::NonZeroIsize::new(self.0)
            .ok_or_else(|| PlatformError::Window("no window handle".into()))?;
        let mut handle = raw_window_handle::Win32WindowHandle::new(hwnd);
        // SAFETY: no name means this program itself.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        handle.hinstance = std::num::NonZeroIsize::new(module as isize);
        Ok(raw_window_handle::RawWindowHandle::Win32(handle))
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: we created it, on this thread.
        unsafe { DestroyWindow(self.0 as HWND) };
    }
}
