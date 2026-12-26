//! Showing see-through frames.
//!
//! The quick way is the usual one: draw with an alpha channel, swap, and let
//! the desktop compositor (DWM) blend the window. Whether that works is up to
//! the graphics driver: some hand their frames over in a way that has no
//! transparency, and the layer would be a black box. So [`works`] tries it
//! once with two tiny windows and looks at the result on the screen.
//!
//! Where it does not work, [`FrameCopy`] reads each frame back and gives it to
//! Windows as a picture with transparency (`UpdateLayeredWindow`). That works
//! with every driver and costs a little processor time per frame.

use glow::HasContext;
use glutin::config::Config;
use glutin::display::Display;
use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmFlush, DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, FillRect,
    GetDC, GetPixel, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ShowWindow, UpdateLayeredWindow, SW_SHOWNOACTIVATE, ULW_ALPHA, WS_EX_TOPMOST, WS_POPUP,
};

use super::outputs::query_monitors;
use super::{HiddenWindow, DESKTOP_STYLES};
use crate::gl::GlTarget;
use crate::types::Size;

/// Side of the windows that [`works`] shows for a moment, in pixels.
const PROBE_SIZE: i32 = 8;
/// A colour that no blending accident gives (0x00BBGGRR).
const MAGENTA: u32 = 0x00FF_00FF;

/// Does the driver's own way of showing frames keep their transparency?
/// `false` also when that cannot be seen (a locked screen, say): copying
/// always works.
pub(crate) fn works(display: &Display, config: &Config) -> bool {
    let answer = probe(display, config);
    tracing::debug!("transparent frames straight from the driver: {answer:?}");
    answer.unwrap_or(false)
}

fn probe(display: &Display, config: &Config) -> Option<bool> {
    let monitor = query_monitors().into_iter().find(|m| m.info.primary)?;
    let (x, y) = (monitor.work.x, monitor.work.y);
    let below = HiddenWindow::popup(WS_POPUP, WS_EX_TOPMOST | DESKTOP_STYLES, x, y, PROBE_SIZE).ok()?;
    show(&below);
    fill(&below, MAGENTA);
    settle();
    if !is_magenta(x, y) {
        return None; // Something covers it, or there is no screen to look at.
    }
    let window = HiddenWindow::popup(WS_POPUP, WS_EX_TOPMOST | DESKTOP_STYLES, x, y, PROBE_SIZE).ok()?;
    blur_behind(&window);
    let side = PROBE_SIZE as u32;
    // SAFETY: `window` is declared before `target` and so outlives it.
    let target = unsafe { GlTarget::new(display, config, window.raw().ok()?, Size::new(side, side)) }.ok()?;
    show(&window);
    super::accept_alpha(window.0);
    for _ in 0..2 {
        // SAFETY: plain calls on the context that is current.
        unsafe {
            target.gl().clear_color(0.0, 0.0, 0.0, 0.0);
            target.gl().clear(glow::COLOR_BUFFER_BIT);
        }
        target.swap().ok()?;
        settle();
    }
    Some(is_magenta(x, y))
}

fn show(window: &HiddenWindow) {
    // SAFETY: a live window of this thread.
    unsafe { ShowWindow(window.0 as HWND, SW_SHOWNOACTIVATE) };
}

/// Wait until what was drawn is on the screen.
fn settle() {
    for _ in 0..3 {
        // SAFETY: no preconditions; returns after the next composition.
        unsafe { DwmFlush() };
    }
}

fn fill(window: &HiddenWindow, colour: u32) {
    let all = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: PROBE_SIZE, bottom: PROBE_SIZE };
    // SAFETY: draws into a live window of this thread; the brush and the
    // device context are given back.
    unsafe {
        let dc = GetDC(window.0 as HWND);
        let brush = CreateSolidBrush(colour);
        FillRect(dc, &all, brush);
        DeleteObject(brush);
        ReleaseDC(window.0 as HWND, dc);
    }
}

fn is_magenta(x: i32, y: i32) -> bool {
    // SAFETY: reads one pixel of the screen; the device context is given back.
    let colour = unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let colour = GetPixel(screen, x + PROBE_SIZE / 2, y + PROBE_SIZE / 2);
        ReleaseDC(std::ptr::null_mut(), screen);
        colour
    };
    let [r, g, b, invalid] = colour.to_le_bytes();
    invalid == 0 && r > 180 && g < 80 && b > 180
}

/// What winit does for its transparent windows.
fn blur_behind(window: &HiddenWindow) {
    // SAFETY: the region lives until it is deleted after the call.
    unsafe {
        let nothing = CreateRectRgn(0, 0, -1, -1);
        let blur = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            fEnable: 1,
            hRgnBlur: nothing,
            fTransitionOnMaximized: 0,
        };
        DwmEnableBlurBehindWindow(window.0 as HWND, &blur);
        DeleteObject(nothing);
    }
}

/// Shows the frames of one window as pictures with transparency.
#[derive(Debug)]
pub(crate) struct FrameCopy {
    window: HWND,
    dc: HDC,
    /// What `dc` had before our bitmap.
    old: HGDIOBJ,
    picture: Option<Picture>,
}

#[derive(Debug)]
struct Picture {
    bitmap: HBITMAP,
    /// `size.width * size.height` pixels of 4 bytes, the bottom row first,
    /// as OpenGL has them. Belongs to `bitmap`.
    pixels: *mut u8,
    size: Size,
}

impl FrameCopy {
    /// `window` must have the style `WS_EX_LAYERED`.
    pub(crate) fn new(window: super::NativeWindow) -> Self {
        // SAFETY: no preconditions; a null result makes the later calls fail.
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        Self { window: window as HWND, dc, old: std::ptr::null_mut(), picture: None }
    }

    /// Show the frame that was just drawn. Its context must be current.
    pub(crate) fn show(&mut self, gl: &glow::Context, size: Size) -> std::io::Result<()> {
        if self.picture.as_ref().is_none_or(|p| p.size != size) {
            self.drop_picture();
            self.picture = Some(self.new_picture(size)?);
        }
        let Some(picture) = &self.picture else { return Ok(()) };
        let bytes = size.width as usize * size.height as usize * 4;
        // SAFETY: `pixels` has room for exactly `bytes` bytes and nobody else
        // uses them during the call; the GL calls read the window's own
        // picture into it, without padding.
        unsafe {
            let pixels = std::slice::from_raw_parts_mut(picture.pixels, bytes);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            gl.read_buffer(glow::BACK);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            gl.read_pixels(
                0,
                0,
                size.width as i32,
                size.height as i32,
                glow::BGRA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(pixels)),
            );
        }
        let area = SIZE { cx: size.width as i32, cy: size.height as i32 };
        let origin = POINT { x: 0, y: 0 };
        // The renderer's colours are premultiplied, as this wants them.
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: all pointers are to live locals; `dc` holds the picture.
        let shown = unsafe {
            UpdateLayeredWindow(
                self.window,
                std::ptr::null_mut(),
                std::ptr::null(),
                &area,
                self.dc,
                &origin,
                0,
                &blend,
                ULW_ALPHA,
            )
        };
        if shown == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn new_picture(&mut self, size: Size) -> std::io::Result<Picture> {
        // SAFETY: plain data that may be all zeros.
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = size.width as i32;
        info.bmiHeader.biHeight = size.height as i32;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut pixels = std::ptr::null_mut();
        // SAFETY: `info` describes a plain 32-bit picture; Windows writes the
        // address of its pixels. `SelectObject` keeps it in `dc` until
        // `drop_picture` takes it out again.
        unsafe {
            let bitmap =
                CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut pixels, std::ptr::null_mut(), 0);
            if bitmap.is_null() || pixels.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            self.old = SelectObject(self.dc, bitmap);
            Ok(Picture { bitmap, pixels: pixels.cast(), size })
        }
    }

    fn drop_picture(&mut self) {
        if let Some(picture) = self.picture.take() {
            // SAFETY: we made it, and it leaves `dc` first.
            unsafe {
                SelectObject(self.dc, self.old);
                DeleteObject(picture.bitmap);
            }
        }
    }
}

impl Drop for FrameCopy {
    fn drop(&mut self) {
        self.drop_picture();
        // SAFETY: we made it.
        unsafe { DeleteDC(self.dc) };
    }
}
