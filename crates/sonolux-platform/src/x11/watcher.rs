//! Background thread with its own X connection, watching:
//!
//! * `_NET_ACTIVE_WINDOW` and that window's `_NET_WM_STATE`/geometry, to
//!   report when a full-screen application is active (occlusion), and
//! * RandR screen/output changes (hotplug), and
//! * our click-through windows, re-applying their empty input region after
//!   every ReparentNotify/MapNotify (a WM managing or re-managing them), and
//! * our "keep on top" windows (override-redirect windows on an above
//!   layer, which no window manager stacks), raising them again whenever
//!   another top-level window is mapped or restacked.
//!
//! It blocks in `wait_for_event` (no polling, no CPU while nothing happens)
//! and is stopped by a client message to its control window.

use std::collections::HashSet;
use std::thread::JoinHandle;

use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ConfigureWindowAux, ConnectionExt as _,
    CreateWindowAux, EventMask, StackMode, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::outputs::{query_monitors, X11Monitor};
use super::Atoms;
use crate::error::PlatformError;
use crate::proxy::Internal;
use crate::spec::Rect;

/// Handle to the watcher thread.
#[derive(Debug)]
pub(crate) struct Watcher {
    /// Control window; a `_SONOLUX_WATCHER_STOP` client message to it ends the thread.
    pub(crate) ctl: Window,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Wait for the thread after [`super::X11Helper::stop_watcher`].
    pub(crate) fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Start the watcher. `send` forwards events to the event loop and returns
/// `false` once the loop is gone (the thread then exits).
pub(crate) fn spawn(
    display: Option<String>,
    watch_fullscreen: bool,
    send: impl Fn(Internal) -> bool + Send + 'static,
) -> Result<Watcher, PlatformError> {
    let (conn, screen) = super::connect_display(display.as_deref()).map_err(PlatformError::x11)?;
    let root =
        conn.setup().roots.get(screen).map(|s| s.root).ok_or_else(|| PlatformError::x11("no screen"))?;
    let atoms = Atoms::new(&conn).map_err(PlatformError::x11)?.reply().map_err(PlatformError::x11)?;
    let ctl = conn.generate_id().map_err(PlatformError::x11)?;
    conn.create_window(0, ctl, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new())
        .map_err(PlatformError::x11)?;
    if watch_fullscreen {
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(PlatformError::x11)?;
    }
    let randr = conn.extension_information(randr::X11_EXTENSION_NAME).ok().flatten().is_some();
    if randr {
        let mask = randr::NotifyMask::SCREEN_CHANGE
            | randr::NotifyMask::OUTPUT_CHANGE
            | randr::NotifyMask::CRTC_CHANGE;
        conn.randr_select_input(root, mask).map_err(PlatformError::x11)?;
    }
    conn.flush().map_err(PlatformError::x11)?;
    let thread = std::thread::Builder::new()
        .name("sonolux-x11-watch".into())
        .spawn(move || {
            let mut w = WatchState {
                conn,
                root,
                atoms,
                ctl,
                active: None,
                last: None,
                monitors: None,
                click_through: HashSet::new(),
                keep_on_top: HashSet::new(),
                watch_fullscreen,
            };
            if let Err(err) = w.run(watch_fullscreen, &send) {
                tracing::warn!("X11 watcher stopped: {err}");
            }
        })
        .map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    Ok(Watcher { ctl, thread: Some(thread) })
}

struct WatchState {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    ctl: Window,
    /// Active client window being tracked.
    active: Option<Window>,
    /// Last reported full-screen rectangle (to send changes only).
    last: Option<Option<Rect>>,
    monitors: Option<Vec<X11Monitor>>,
    /// Our windows whose input region must stay empty.
    click_through: HashSet<Window>,
    /// Our override-redirect windows that must stay above other windows.
    keep_on_top: HashSet<Window>,
    /// The root's PROPERTY_CHANGE selection is in use (full-screen watch).
    watch_fullscreen: bool,
}

impl WatchState {
    fn run(&mut self, watch_fullscreen: bool, send: &impl Fn(Internal) -> bool) -> Result<(), PlatformError> {
        self.monitors = query_monitors(&self.conn, self.root).ok();
        if watch_fullscreen {
            self.track_active()?;
            if !self.report(send) {
                return Ok(());
            }
        }
        loop {
            let event = self.conn.wait_for_event().map_err(PlatformError::x11)?;
            let mut outputs_dirty = false;
            let mut fullscreen_dirty = false;
            let mut restack = false;
            // Handle this event and everything already queued in one batch.
            let mut next = Some(event);
            while let Some(ev) = next {
                // Another top-level window appeared or moved in the stack:
                // our keep-on-top windows go back above it.
                if !self.keep_on_top.is_empty() {
                    match &ev {
                        Event::MapNotify(m)
                            if m.event == self.root && !self.keep_on_top.contains(&m.window) =>
                        {
                            restack = true
                        }
                        Event::ConfigureNotify(c)
                            if c.event == self.root && !self.keep_on_top.contains(&c.window) =>
                        {
                            restack = true
                        }
                        Event::DestroyNotify(d) => {
                            self.keep_on_top.remove(&d.window);
                        }
                        _ => {}
                    }
                }
                match ev {
                    Event::ClientMessage(m)
                        if m.window == self.ctl && m.type_ == self.atoms._SONOLUX_WATCH_WINDOW =>
                    {
                        let [win, flags, ..] = m.data.as_data32();
                        let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
                        if self.conn.change_window_attributes(win, &mask).is_ok() {
                            if flags & 1 != 0 {
                                self.click_through.insert(win);
                                self.empty_input(win);
                            }
                            if flags & 2 != 0 {
                                self.keep_on_top(win)?;
                                restack = true;
                            }
                        }
                    }
                    Event::ClientMessage(m) if m.window == self.ctl => return Ok(()),
                    Event::ReparentNotify(r) if self.click_through.contains(&r.window) => {
                        self.empty_input(r.window)
                    }
                    Event::MapNotify(m) if self.click_through.contains(&m.window) => {
                        self.empty_input(m.window)
                    }
                    Event::DestroyNotify(d) if self.click_through.contains(&d.window) => {
                        self.click_through.remove(&d.window);
                    }
                    Event::PropertyNotify(p)
                        if p.window == self.root && p.atom == self.atoms._NET_ACTIVE_WINDOW =>
                    {
                        self.track_active()?;
                        fullscreen_dirty = true;
                    }
                    Event::PropertyNotify(p)
                        if Some(p.window) == self.active && p.atom == self.atoms._NET_WM_STATE =>
                    {
                        fullscreen_dirty = true;
                    }
                    Event::ConfigureNotify(c) if Some(c.window) == self.active => fullscreen_dirty = true,
                    Event::DestroyNotify(d) if Some(d.window) == self.active => {
                        self.active = None;
                        fullscreen_dirty = true;
                    }
                    Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => outputs_dirty = true,
                    _ => {}
                }
                next = self.conn.poll_for_event().map_err(PlatformError::x11)?;
            }
            if outputs_dirty {
                if let Ok(m) = query_monitors(&self.conn, self.root) {
                    if self.monitors.as_ref() != Some(&m) {
                        self.monitors = Some(m.clone());
                        if !send(Internal::Outputs(m)) {
                            return Ok(());
                        }
                    }
                }
                // A mode change may resize a full-screen window too.
                fullscreen_dirty |= watch_fullscreen;
            }
            if fullscreen_dirty && !self.report(send) {
                return Ok(());
            }
            if restack {
                self.raise_kept_windows();
            }
        }
    }

    /// Start keeping `win` on top: watch every top-level window's mapping
    /// and stacking (SubstructureNotify on the root, which any client may
    /// select, unlike the window manager's redirect).
    fn keep_on_top(&mut self, win: Window) -> Result<(), PlatformError> {
        if self.keep_on_top.is_empty() {
            let mut mask = EventMask::SUBSTRUCTURE_NOTIFY;
            if self.watch_fullscreen {
                mask |= EventMask::PROPERTY_CHANGE;
            }
            self.conn
                .change_window_attributes(self.root, &ChangeWindowAttributesAux::new().event_mask(mask))
                .map_err(PlatformError::x11)?;
        }
        self.keep_on_top.insert(win);
        Ok(())
    }

    /// Raise our keep-on-top windows. Their own ConfigureNotify is ignored,
    /// so this cannot loop.
    fn raise_kept_windows(&self) {
        let raise = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        for &win in &self.keep_on_top {
            let _ = self.conn.configure_window(win, &raise);
        }
        let _ = self.conn.flush();
    }

    /// Re-apply an empty input region. The resulting ShapeNotify is what
    /// makes frame-copying WMs (Openbox) update their frame's input shape.
    fn empty_input(&self, win: Window) {
        let r = self.conn.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            win,
            0,
            0,
            &[],
        );
        if r.is_ok() {
            let _ = self.conn.flush();
            tracing::debug!("input region of {win:#x} re-applied");
        }
    }

    /// Follow `_NET_ACTIVE_WINDOW`, selecting property/structure events on it.
    fn track_active(&mut self) -> Result<(), PlatformError> {
        let new = self
            .conn
            .get_property(false, self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW, 0, 1)
            .map_err(PlatformError::x11)?
            .reply()
            .ok()
            .and_then(|r| r.value32().and_then(|mut v| v.next()))
            .filter(|&w| w != x11rb::NONE);
        if new == self.active {
            return Ok(());
        }
        if let Some(old) = self.active {
            // Only our own selection on that window changes. Errors mean it is gone.
            let _ = self.conn.change_window_attributes(
                old,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            );
        }
        if let Some(w) = new {
            let mask = EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY;
            let _ = self.conn.change_window_attributes(w, &ChangeWindowAttributesAux::new().event_mask(mask));
        }
        self.active = new;
        let _ = self.conn.flush();
        Ok(())
    }

    /// The active window's rectangle (root pixels) if it is full-screen.
    fn active_fullscreen(&self) -> Option<Rect> {
        let w = self.active?;
        let state = self
            .conn
            .get_property(false, w, self.atoms._NET_WM_STATE, AtomEnum::ATOM, 0, 64)
            .ok()?
            .reply()
            .ok()?;
        if !state.value32()?.any(|a| a == self.atoms._NET_WM_STATE_FULLSCREEN) {
            return None;
        }
        let geo = self.conn.get_geometry(w).ok()?.reply().ok()?;
        let pos = self.conn.translate_coordinates(w, self.root, 0, 0).ok()?.reply().ok()?;
        Some(Rect::new(
            i32::from(pos.dst_x),
            i32::from(pos.dst_y),
            u32::from(geo.width),
            u32::from(geo.height),
        ))
    }

    fn report(&mut self, send: &impl Fn(Internal) -> bool) -> bool {
        let now = self.active_fullscreen();
        if self.last == Some(now) {
            return true;
        }
        self.last = Some(now);
        send(Internal::ActiveFullscreen(now))
    }
}
