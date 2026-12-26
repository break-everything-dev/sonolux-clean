//! Drawing, frame scheduling, idling and shutdown.

use std::time::Instant;

use sonolux_core::config::{Mode, X11WindowType};
use winit::event_loop::{ActiveEventLoop, ControlFlow};

use super::{App, MONITOR_POLL};
use crate::handler::{AppHandler, SurfaceContext};
use crate::pacing::earliest;
use crate::types::{DrawResult, SurfaceId};

impl<E: Send + 'static, H: AppHandler<E>> App<E, H> {
    pub(super) fn draw(&mut self, id: SurfaceId) {
        let now = Instant::now();
        let App { surfaces, handler, helper, next_idle_tick, opts, .. } = self;
        let Some(s) = surfaces.get_mut(&id) else { return };
        s.redraw_requested = false;
        let Some(gl) = s.gl.as_ref() else { return };
        let current = gl.make_current();
        if let Err(e) = &current {
            tracing::warn!("{id}: make_current failed: {e}");
            if let Some(reason) = gl.loss(&current, false) {
                handler.graphics_lost(id, &reason);
            }
            return;
        }
        let mut ctx = SurfaceContext {
            id,
            gl: gl.gl(),
            gl_api: gl.api(),
            size: s.size,
            scale: s.scale,
            mode: s.mode,
            transparent: s.spec.transparent(),
            output: s.output_name.as_deref(),
            instance: &s.spec.instance,
        };
        let result = handler.draw(&mut ctx, now);
        s.window.pre_present_notify();
        let swapped = gl.swap();
        if let Err(e) = &swapped {
            tracing::warn!("{id}: swap failed: {e}");
        }
        if let Some(reason) = gl.loss(&swapped, true) {
            tracing::error!("{id}: {reason}");
            handler.graphics_lost(id, &reason);
        }
        s.force_draw = false;
        s.timer.drawn(now);
        if result == DrawResult::Idle {
            s.idle = true;
            next_idle_tick.get_or_insert(now + opts.idle_interval());
        }
        if s.reapply_input_at.is_some_and(|t| now >= t) {
            s.reapply_input_at = None;
            if let (Some(handle), Some(helper)) = (s.handle, helper.as_ref()) {
                let _ = helper.set_click_through(handle);
            }
        }
        // Some WMs ignore _NET_WM_STATE set before mapping: ask again once.
        // Unmanaged windows: make sure winit's map-and-raise did not win.
        if !s.hints_reasserted {
            s.hints_reasserted = true;
            if let (Some(kind), Some(handle), Some(helper)) = (s.x11_kind, s.handle, helper.as_ref()) {
                let _ = if kind == X11WindowType::OverrideRedirect {
                    helper.restack(handle, s.spec.layer)
                } else {
                    helper.reassert_desktop_state(handle, s.spec.layer)
                };
            }
        }
    }

    /// Request redraws that are due and pick the next wake-up.
    pub(super) fn schedule(&mut self, el: &ActiveEventLoop) {
        let now = Instant::now();
        if self.surfaces.values().any(|s| s.idle) {
            let due = *self.next_idle_tick.get_or_insert(now + self.opts.idle_interval());
            if now >= due {
                self.next_idle_tick = Some(now + self.opts.idle_interval());
                if self.handler.idle_tick(now) == DrawResult::Continue {
                    self.resume_all();
                }
            }
        } else {
            self.next_idle_tick = None;
        }
        let mut next_frame: Option<Instant> = None;
        for s in self.surfaces.values_mut() {
            if s.redraw_requested || (s.idle && !s.force_draw) {
                continue;
            }
            if s.force_draw || s.timer.is_due(now) {
                s.window.request_redraw();
                s.redraw_requested = true;
            } else {
                next_frame = earliest([next_frame, s.timer.next_due()]);
            }
        }
        if self.cursor.poll(now) {
            if let Some(s) = self.cursor_focus.and_then(|id| self.surfaces.get(&id)) {
                if s.mode == Mode::Fullscreen {
                    s.window.set_cursor_visible(false);
                }
            }
        }
        if !self.flavor.has_helper() {
            let due = *self.next_monitor_poll.get_or_insert(now + MONITOR_POLL);
            if now >= due {
                self.next_monitor_poll = Some(now + MONITOR_POLL);
                self.publish_outputs(el);
            }
        }
        if self.opts.exit_when_no_surfaces && self.surfaces.is_empty() {
            self.quit = true;
        }
        if self.quit {
            el.exit();
            return;
        }
        // The monitor poll only rides along with wakeups that happen anyway.
        match earliest([next_frame, self.next_idle_tick, self.cursor.deadline()]) {
            Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }

    pub(super) fn resume_all(&mut self) {
        for s in self.surfaces.values_mut() {
            if s.idle {
                s.idle = false;
                s.timer.reset();
            }
        }
    }

    pub(super) fn shutdown(&mut self) {
        let ids: Vec<SurfaceId> = self.surfaces.keys().copied().collect();
        for id in ids {
            self.destroy(id);
        }
        if let (Some(w), Some(helper)) = (self.watcher.take(), &self.helper) {
            helper.stop_watcher(w.ctl);
            w.join();
        }
    }
}
