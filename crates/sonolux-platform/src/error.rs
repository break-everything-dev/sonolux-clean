//! Error type of the platform layer.

/// Errors raised by the platform layer.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlatformError {
    /// Neither a Wayland nor an X11 display could be reached.
    #[cfg_attr(unix, error("no display server found (neither WAYLAND_DISPLAY nor DISPLAY is usable)"))]
    #[cfg_attr(windows, error("no screen: this session has no desktop"))]
    NoDisplay,
    /// A Wayland protocol or connection error.
    #[error("Wayland: {0}")]
    Wayland(String),
    /// An X11 protocol or connection error.
    #[error("X11: {0}")]
    X11(String),
    /// Creating or changing a window failed.
    #[error("window: {0}")]
    Window(String),
    /// Creating or using the OpenGL context failed.
    #[error("OpenGL: {0}")]
    Gl(String),
    /// The event loop could not be created or failed while running.
    #[error("event loop: {0}")]
    EventLoop(String),
    /// The requested backend or feature is not available in this session.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The platform event loop has already exited (sent through a stale proxy).
    #[error("the platform event loop has exited")]
    LoopClosed,
}

impl PlatformError {
    #[cfg(unix)]
    pub(crate) fn wayland(e: impl std::fmt::Display) -> Self {
        Self::Wayland(e.to_string())
    }

    #[cfg(unix)]
    pub(crate) fn x11(e: impl std::fmt::Display) -> Self {
        Self::X11(e.to_string())
    }

    pub(crate) fn window(e: impl std::fmt::Display) -> Self {
        // On X11 it is the X server that refuses windows.
        #[cfg(unix)]
        return Self::X11(e.to_string());
        #[cfg(windows)]
        return Self::Window(e.to_string());
    }

    pub(crate) fn gl(e: impl std::fmt::Display) -> Self {
        Self::Gl(e.to_string())
    }
}
