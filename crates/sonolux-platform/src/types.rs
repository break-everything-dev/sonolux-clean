//! Small value types shared by every backend.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Identifies one surface (window, full-screen window or desktop layer) for
/// the lifetime of the process. Ids are never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceId(u64);

impl SurfaceId {
    /// Allocate a fresh, process-unique id.
    pub(crate) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// The numeric value (stable for the lifetime of the process).
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SurfaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "surface#{}", self.0)
    }
}

/// A size in **physical** pixels (what the GL framebuffer has).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Size {
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
}

impl Size {
    /// Construct a size.
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// What the application wants after drawing a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawResult {
    /// Keep drawing frames at the configured rate.
    Continue,
    /// Stop scheduling frames for this surface; the platform calls
    /// [`crate::AppHandler::idle_tick`] at the idle poll rate until it returns
    /// `Continue` (or the proxy is woken).
    Idle,
}

/// Which OpenGL flavour a surface's context provides.
///
/// Surfaces always get desktop OpenGL 3.3 core (or a newer, compatible
/// version): the renderer's GLSL 3.30 shaders need it, so the platform does
/// not create OpenGL ES contexts at all and a surface fails to open with a
/// clear error on GLES-only drivers. The enum stays open for a future GLES
/// path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GlApi {
    /// Desktop OpenGL, 3.3 core profile or newer.
    Gl,
}

/// A key press delivered to window and full-screen surfaces.
///
/// Letters are reported by their *meaning* in the active keyboard layout
/// (keysym), not by physical position, so `F` is the key labelled F on AZERTY
/// and Dvorak too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Space bar.
    Space,
    /// Enter / Return (main or keypad).
    Enter,
    /// Escape.
    Escape,
    /// The letter F.
    F,
    /// Function key F11.
    F11,
    /// The letter H.
    H,
    /// The letter K.
    K,
    /// The letter N.
    N,
    /// The letter P.
    P,
    /// The letter R.
    R,
    /// The letter Q.
    Q,
    /// A digit 0..=9 (main row or keypad).
    Digit(u8),
    /// Any other key.
    Other,
}

impl Key {
    /// Map an X11/xkb keysym (as used by both X11 and Wayland keymaps).
    pub fn from_keysym(sym: u32) -> Self {
        match sym {
            0xff51 => Self::Left,           // XK_Left
            0xff52 => Self::Up,             // XK_Up
            0xff53 => Self::Right,          // XK_Right
            0xff54 => Self::Down,           // XK_Down
            0xff96 => Self::Left,           // XK_KP_Left
            0xff97 => Self::Up,             // XK_KP_Up
            0xff98 => Self::Right,          // XK_KP_Right
            0xff99 => Self::Down,           // XK_KP_Down
            0x0020 | 0xff80 => Self::Space, // XK_space, XK_KP_Space
            0xff0d | 0xff8d => Self::Enter, // XK_Return, XK_KP_Enter
            0xff1b => Self::Escape,         // XK_Escape
            0xffc8 => Self::F11,            // XK_F11
            0x0066 | 0x0046 => Self::F,     // f F
            0x0068 | 0x0048 => Self::H,     // h H
            0x006b | 0x004b => Self::K,     // k K
            0x006e | 0x004e => Self::N,     // n N
            0x0070 | 0x0050 => Self::P,     // p P
            0x0072 | 0x0052 => Self::R,     // r R
            0x0071 | 0x0051 => Self::Q,     // q Q
            0x0030..=0x0039 => Self::Digit((sym - 0x0030) as u8),
            0xffb0..=0xffb9 => Self::Digit((sym - 0xffb0) as u8), // XK_KP_0..9
            _ => Self::Other,
        }
    }

    /// Fallback when no keymap is available: map a Linux evdev key code
    /// (US layout positions).
    #[cfg(any(unix, test))]
    pub(crate) fn from_evdev(code: u32) -> Self {
        match code {
            105 => Self::Left,
            106 => Self::Right,
            103 => Self::Up,
            108 => Self::Down,
            57 => Self::Space,
            28 | 96 => Self::Enter,
            1 => Self::Escape,
            33 => Self::F,
            87 => Self::F11,
            35 => Self::H,
            37 => Self::K,
            49 => Self::N,
            25 => Self::P,
            19 => Self::R,
            16 => Self::Q,
            2..=10 => Self::Digit((code - 1) as u8),
            11 => Self::Digit(0),
            _ => Self::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_ids_are_unique() {
        let a = SurfaceId::next();
        let b = SurfaceId::next();
        assert_ne!(a, b);
        assert!(b.get() > a.get());
    }

    #[test]
    fn keysyms_map() {
        assert_eq!(Key::from_keysym(0xff51), Key::Left);
        assert_eq!(Key::from_keysym(u32::from(b'f')), Key::F);
        assert_eq!(Key::from_keysym(u32::from(b'F')), Key::F);
        assert_eq!(Key::from_keysym(u32::from(b'7')), Key::Digit(7));
        assert_eq!(Key::from_keysym(0xffb3), Key::Digit(3));
        assert_eq!(Key::from_keysym(0xffc8), Key::F11);
        assert_eq!(Key::from_keysym(u32::from(b'z')), Key::Other);
        assert_eq!(Key::from_keysym(u32::from(b'k')), Key::K);
        assert_eq!(Key::from_keysym(u32::from(b'K')), Key::K);
        assert_eq!(Key::from_keysym(u32::from(b'n')), Key::N);
        assert_eq!(Key::from_keysym(u32::from(b'N')), Key::N);
    }

    #[test]
    fn evdev_fallback_maps() {
        assert_eq!(Key::from_evdev(1), Key::Escape);
        assert_eq!(Key::from_evdev(2), Key::Digit(1));
        assert_eq!(Key::from_evdev(49), Key::N);
        assert_eq!(Key::from_evdev(11), Key::Digit(0));
        assert_eq!(Key::from_evdev(87), Key::F11);
        assert_eq!(Key::from_evdev(37), Key::K);
    }
}
