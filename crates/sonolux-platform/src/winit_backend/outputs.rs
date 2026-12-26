//! Monitors: the output list, picking a monitor for a surface, RandR
//! hotplug, and occlusion by full-screen applications.

use sonolux_core::output::OutputInfo;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;

use super::create::desktop_px_rect;
use super::App;
use crate::handler::AppHandler;
use crate::native::outputs::{short_name, Monitor};
use crate::spec::{Rect, SurfaceSpec};

impl<E: Send + 'static, H: AppHandler<E>> App<E, H> {
    /// Current outputs: from the helper, or winit's monitors on Wayland.
    pub(super) fn outputs(&self, el: &ActiveEventLoop) -> Vec<OutputInfo> {
        if self.flavor.has_helper() {
            return self.monitors.iter().map(|m| m.info.clone()).collect();
        }
        let primary = el.primary_monitor();
        el.available_monitors()
            .enumerate()
            .map(|(n, m)| {
                let pos = m.position();
                let size = m.size();
                let scale = m.scale_factor();
                OutputInfo {
                    name: m.name().unwrap_or_else(|| format!("monitor-{n}")),
                    description: String::new(),
                    x: (f64::from(pos.x) / scale).round() as i32,
                    y: (f64::from(pos.y) / scale).round() as i32,
                    width: size.width,
                    height: size.height,
                    scale,
                    refresh_mhz: m.refresh_rate_millihertz().unwrap_or(0),
                    primary: primary.as_ref().map_or(n == 0, |p| *p == m),
                }
            })
            .collect()
    }

    pub(super) fn find_monitor_handle(el: &ActiveEventLoop, name: Option<&str>) -> Option<MonitorHandle> {
        let name = name?;
        el.available_monitors().find(|m| m.name().is_some_and(|n| short_name(&n).eq_ignore_ascii_case(name)))
    }

    /// The monitor for a desktop spec: by name, then by position (names
    /// differ between Wayland and XWayland on some compositors), then primary.
    pub(super) fn pick_monitor(&self, spec: &SurfaceSpec) -> Option<Monitor> {
        let by_name = spec
            .output
            .as_deref()
            .and_then(|n| self.monitors.iter().find(|m| m.info.name.eq_ignore_ascii_case(n)));
        let by_pos = || {
            let want = spec.output_info.as_ref()?;
            self.monitors.iter().find(|m| (m.info.x, m.info.y) == (want.x, want.y))
        };
        let primary = || self.monitors.iter().find(|m| m.info.primary).or_else(|| self.monitors.first());
        if spec.output.is_some() {
            by_name.or_else(by_pos).cloned()
        } else {
            primary().cloned()
        }
    }

    /// A desktop surface is occluded when the active full-screen window's
    /// centre lies on its monitor.
    pub(super) fn update_occlusion(&mut self, rect: Option<Rect>) {
        let mut changed = Vec::new();
        for (id, s) in &mut self.surfaces {
            let Some(m) = &s.monitor else { continue };
            let occluded = rect.is_some_and(|r| {
                let (cx, cy) = r.center();
                m.px.contains(cx, cy)
            });
            if occluded != s.occluded {
                s.occluded = occluded;
                s.force_draw = true;
                s.idle = false;
                changed.push((*id, occluded));
            }
        }
        for (id, occluded) in changed {
            tracing::debug!("{id}: occluded = {occluded}");
            self.handler.occlusion_changed(id, occluded);
        }
    }

    pub(super) fn outputs_changed(&mut self, el: &ActiveEventLoop, monitors: Vec<Monitor>) {
        self.monitors = monitors;
        let mut gone = Vec::new();
        for (id, s) in &mut self.surfaces {
            let Some(old) = &s.monitor else { continue };
            match self.monitors.iter().find(|m| m.info.name == old.info.name) {
                None => gone.push(*id),
                Some(new) if new != old => {
                    let r =
                        desktop_px_rect(&s.spec, new, self.helper.as_ref().and_then(|h| h.work_area(new)));
                    tracing::info!("{id}: monitor {} changed, moving to {r:?}", new.info.name);
                    // The window was created non-resizable (min = max size
                    // hints), so update the hints or the WM keeps the old size.
                    let size = PhysicalSize::new(r.width, r.height);
                    s.window.set_min_inner_size(Some(size));
                    s.window.set_max_inner_size(Some(size));
                    let _ = s.window.request_inner_size(size);
                    s.window.set_outer_position(PhysicalPosition::new(r.x, r.y));
                    s.monitor = Some(new.clone());
                }
                Some(_) => {}
            }
        }
        for id in gone {
            tracing::info!("{id}: monitor removed, closing");
            self.destroy(id);
        }
        self.publish_outputs(el);
    }

    pub(super) fn publish_outputs(&mut self, el: &ActiveEventLoop) {
        let outputs = self.outputs(el);
        if outputs != self.last_outputs {
            self.last_outputs = outputs;
            self.handler.outputs_changed(&self.last_outputs, &self.proxy);
        }
    }
}
