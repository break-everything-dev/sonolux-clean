//! [`PlatformProxy`]: a cloneable, thread-safe handle to the event loop.

use std::fmt;

#[cfg(unix)]
use smithay_client_toolkit::reexports::calloop::channel::Sender as CalloopSender;
use winit::event_loop::EventLoopProxy;

use crate::error::PlatformError;
use crate::native::outputs::Monitor;
use crate::spec::{Rect, SurfaceSpec};
use crate::types::SurfaceId;

/// Messages into the event loop.
#[derive(Debug)]
pub(crate) enum Command<E> {
    User(E),
    Create(SurfaceId, Box<SurfaceSpec>),
    Destroy(SurfaceId),
    SetFullscreen(SurfaceId, bool),
    Wake,
    Quit,
    Internal(Internal),
}

/// Events produced by helper threads of a backend.
#[derive(Debug)]
pub(crate) enum Internal {
    /// X11 and Windows: the active window is full-screen and covers this
    /// rectangle (pixels of the whole desktop), or `None`.
    ActiveFullscreen(Option<Rect>),
    /// X11 and Windows: monitors changed; the new list.
    Outputs(Vec<Monitor>),
}

enum Sink<E: Send + 'static> {
    #[cfg(unix)]
    Calloop(CalloopSender<Command<E>>),
    Winit(EventLoopProxy<Command<E>>),
}

/// A handle to the running event loop: `Clone + Send`, usable from any thread.
///
/// Requests are queued and handled on the event-loop thread in order.
pub struct PlatformProxy<E: Send + 'static> {
    sink: Sink<E>,
}

impl<E: Send + 'static> Clone for PlatformProxy<E> {
    fn clone(&self) -> Self {
        let sink = match &self.sink {
            #[cfg(unix)]
            Sink::Calloop(s) => Sink::Calloop(s.clone()),
            Sink::Winit(p) => Sink::Winit(p.clone()),
        };
        Self { sink }
    }
}

impl<E: Send + 'static> fmt::Debug for PlatformProxy<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.sink {
            #[cfg(unix)]
            Sink::Calloop(_) => "wayland",
            Sink::Winit(_) => "winit",
        };
        f.debug_struct("PlatformProxy").field("backend", &kind).finish()
    }
}

impl<E: Send + 'static> PlatformProxy<E> {
    #[cfg(unix)]
    pub(crate) fn calloop(sender: CalloopSender<Command<E>>) -> Self {
        Self { sink: Sink::Calloop(sender) }
    }

    pub(crate) fn winit(proxy: EventLoopProxy<Command<E>>) -> Self {
        Self { sink: Sink::Winit(proxy) }
    }

    pub(crate) fn send(&self, cmd: Command<E>) -> Result<(), PlatformError> {
        match &self.sink {
            #[cfg(unix)]
            Sink::Calloop(s) => s.send(cmd).map_err(|_| PlatformError::LoopClosed),
            Sink::Winit(p) => p.send_event(cmd).map_err(|_| PlatformError::LoopClosed),
        }
    }

    /// Deliver `event` to [`crate::AppHandler::user_event`] on the loop thread.
    pub fn send_event(&self, event: E) -> Result<(), PlatformError> {
        self.send(Command::User(event))
    }

    /// Create a surface. Returns its id immediately;
    /// [`crate::AppHandler::surface_ready`] follows once it is mapped, or
    /// [`crate::AppHandler::surface_closed`] if creation fails.
    pub fn create_surface(&self, spec: SurfaceSpec) -> Result<SurfaceId, PlatformError> {
        let id = SurfaceId::next();
        self.send(Command::Create(id, Box::new(spec)))?;
        Ok(id)
    }

    /// Close a surface ([`crate::AppHandler::surface_closed`] follows).
    pub fn destroy_surface(&self, id: SurfaceId) -> Result<(), PlatformError> {
        self.send(Command::Destroy(id))
    }

    /// Switch a window/full-screen surface between window and full-screen.
    /// Ignored for desktop surfaces.
    pub fn set_fullscreen(&self, id: SurfaceId, fullscreen: bool) -> Result<(), PlatformError> {
        self.send(Command::SetFullscreen(id, fullscreen))
    }

    /// Resume drawing every idle surface (e.g. sound came back).
    pub fn wake(&self) -> Result<(), PlatformError> {
        self.send(Command::Wake)
    }

    /// Close every surface and make [`crate::run`] return.
    pub fn quit(&self) -> Result<(), PlatformError> {
        self.send(Command::Quit)
    }
}
