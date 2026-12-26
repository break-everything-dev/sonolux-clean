//! Creating and destroying surfaces: the winit window (with the desktop
//! hints of the system), its GL surface, and the hand-off to
//! the application.

use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sonolux_core::config::{Mode, X11WindowType};
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
#[cfg(windows)]
use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
#[cfg(unix)]
use winit::platform::x11::{WindowAttributesExtX11, WindowType};
use winit::window::{Fullscreen, Window, WindowAttributes};

#[cfg(unix)]
use super::Flavor;
use super::{App, WSurf};
use crate::error::PlatformError;
use crate::gl::{GlTarget, GL_REQUIRED};
use crate::handler::{AppHandler, SurfaceContext};
use crate::native::outputs::{short_name, Monitor};
use crate::native::resolve_x11_window_type;
use crate::pacing::{DoubleClick, FrameTimer};
use crate::spec::{desktop_rect, Rect, SurfaceSpec};
use crate::types::{Size, SurfaceId};

impl<E: Send + 'static, H: AppHandler<E>> App<E, H> {
    pub(super) fn create(&mut self, el: &ActiveEventLoop, id: SurfaceId, spec: SurfaceSpec) {
        let label = format!(
            "{} ({:?} on {})",
            spec.instance,
            spec.mode,
            spec.output.as_deref().unwrap_or("any output")
        );
        match self.try_create(el, id, spec) {
            Ok(()) => tracing::debug!("{id}: created {label}"),
            Err(e) => {
                tracing::error!("cannot create surface {label}: {e}");
                if let PlatformError::Gl(error) = &e {
                    self.handler.surface_failed(id, error);
                }
                self.handler.surface_closed(id);
            }
        }
    }

    /// Create the window, its GL surface and the `WSurf`, then hand it to
    /// the application. Steps: window attributes per mode, the window with
    /// X11 desktop hints set before mapping, GL, `surface_ready`, mapping.
    fn try_create(
        &mut self,
        el: &ActiveEventLoop,
        id: SurfaceId,
        spec: SurfaceSpec,
    ) -> Result<(), PlatformError> {
        let display = self.gl_display.as_ref().ok_or_else(|| PlatformError::Gl("not initialised".into()))?;
        let config = if spec.transparent() { &self.transparent_config } else { &self.opaque_config };
        let config = config
            .clone()
            .or_else(|| self.opaque_config.clone())
            .ok_or_else(|| PlatformError::Gl(format!("no usable GL config: {GL_REQUIRED}")))?;
        let base = Window::default_attributes().with_title(spec.title.clone());
        let (attrs, desktop) = match spec.mode {
            Mode::Desktop => {
                let (attrs, kind, monitor) = self.desktop_attributes(base, id, &spec)?;
                (attrs, Some((kind, monitor)))
            }
            Mode::Window => (self.window_attributes(base, &spec), None),
            Mode::Fullscreen => (self.fullscreen_attributes(el, base, &spec), None),
            Mode::Stream => {
                return Err(PlatformError::Unsupported("stream instances have no surface".into()));
            }
        };
        let window = glutin_winit::finalize_window(el, attrs, &config).map_err(PlatformError::window)?;
        let raw = window.window_handle().map_err(PlatformError::gl)?.as_raw();
        let handle = match raw {
            #[cfg(unix)]
            RawWindowHandle::Xlib(h) => Some(h.window as u32),
            #[cfg(unix)]
            RawWindowHandle::Xcb(h) => Some(h.window.get()),
            #[cfg(windows)]
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        };
        // (On Windows after mapping: see `map_desktop`.)
        let first = desktop.as_ref().filter(|_| cfg!(unix));
        if let (Some((kind, _)), Some(handle), Some(helper)) = (first, handle, &self.helper) {
            if let Err(e) = helper.prepare_desktop(handle, *kind, spec.layer, spec.click_through) {
                tracing::warn!("{id}: desktop hints incomplete: {e}");
            }
        }

        let inner = window.inner_size();
        let size = Size::new(inner.width.max(1), inner.height.max(1));
        // SAFETY: `raw` is the live window, stored next to the GlTarget in the
        // same `WSurf` and dropped after it.
        let gl = unsafe { GlTarget::new(display, &config, raw, size) }?;
        // vsync only for the first window/full-screen surface: several
        // blocking swaps per tick would divide the frame rate.
        let vsync = self.opts.vsync
            && spec.mode != Mode::Desktop
            && !self.surfaces.values().any(|s| s.mode != Mode::Desktop);
        gl.set_vsync(vsync);
        if let (Some(handle), Some(helper), Mode::Fullscreen) = (handle, &self.helper, spec.mode) {
            let _ = helper.set_bypass_compositor(handle, 1);
        }

        let (x11_kind, monitor) = desktop.unzip();
        let output_name = monitor
            .as_ref()
            .map(|m| m.info.name.clone())
            .or_else(|| self.monitor_name(&window))
            .or_else(|| spec.output.clone());
        let surf = WSurf {
            gl: Some(gl),
            scale: window.scale_factor(),
            window,
            mode: spec.mode,
            handle,
            x11_kind,
            monitor,
            output_name,
            size,
            idle: false,
            force_draw: true,
            redraw_requested: false,
            timer: FrameTimer::new(self.opts.frame_interval_for(spec.mode)),
            occluded: false,
            hints_reasserted: false,
            reapply_input_at: None,
            cursor_pos: (0.0, 0.0),
            clicks: DoubleClick::new(self.opts.double_click_time),
            spec,
        };
        self.by_window.insert(surf.window.id(), id);
        let s = self.surfaces.entry(id).or_insert(surf);
        if let Some(gl) = &s.gl {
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
            self.handler.surface_ready(&mut ctx);
        }
        self.map_desktop(id)?;
        if let Some(rect) = self.active_fullscreen {
            self.update_occlusion(Some(rect));
        }
        Ok(())
    }

    /// Attributes of a desktop window: unmapped (hints first), ARGB,
    /// undecorated, placed on its monitor, typed for the window manager.
    fn desktop_attributes(
        &self,
        attrs: WindowAttributes,
        id: SurfaceId,
        spec: &SurfaceSpec,
    ) -> Result<(WindowAttributes, X11WindowType, Monitor), PlatformError> {
        if !self.flavor.has_helper() {
            return Err(PlatformError::Unsupported(
                "desktop mode needs layer-shell or X11/XWayland (backend \"x11\")".into(),
            ));
        }
        let monitor = self
            .pick_monitor(spec)
            .ok_or_else(|| PlatformError::Unsupported(format!("output {:?} not found", spec.output)))?;
        let kind = resolve_x11_window_type(spec.x11_window_type, self.wm_name.as_deref(), spec.layer);
        let work_area = self.helper.as_ref().and_then(|h| h.work_area(&monitor));
        let rect = desktop_px_rect(spec, &monitor, work_area);
        let attrs = attrs
            .with_visible(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_position(PhysicalPosition::new(rect.x, rect.y))
            .with_inner_size(PhysicalSize::new(rect.width, rect.height));
        #[cfg(unix)]
        let attrs = {
            let wtype = match kind {
                X11WindowType::NormalBelow | X11WindowType::Auto => WindowType::Normal,
                X11WindowType::Dock => WindowType::Dock,
                X11WindowType::Desktop | X11WindowType::OverrideRedirect => WindowType::Desktop,
            };
            let app_id = &self.opts.app_id;
            attrs
                .with_name(app_id.clone(), format!("{app_id}-desktop"))
                .with_x11_window_type(vec![wtype])
                .with_override_redirect(kind == X11WindowType::OverrideRedirect)
        };
        #[cfg(windows)]
        let attrs = attrs
            .with_active(false)
            .with_skip_taskbar(true)
            .with_undecorated_shadow(false)
            .with_drag_and_drop(false);
        tracing::info!(
            "{id}: desktop window {}x{}+{}+{} on {} as {kind:?} (WM: {})",
            rect.width,
            rect.height,
            rect.x,
            rect.y,
            monitor.info.name,
            self.wm_name.as_deref().unwrap_or("none")
        );
        Ok((attrs, kind, monitor))
    }

    /// Attributes of a normal window, centred on its monitor where we know it.
    fn window_attributes(&self, attrs: WindowAttributes, spec: &SurfaceSpec) -> WindowAttributes {
        let (w, h) = spec.window_size;
        let mut attrs = attrs.with_inner_size(LogicalSize::new(w, h));
        attrs = self.named(attrs);
        if self.flavor.has_helper() {
            if let Some(m) = self.pick_monitor(spec) {
                let pw = (f64::from(w) * m.info.scale) as i32;
                let ph = (f64::from(h) * m.info.scale) as i32;
                attrs = attrs.with_position(PhysicalPosition::new(
                    m.px.x + (m.px.width as i32 - pw) / 2,
                    m.px.y + (m.px.height as i32 - ph) / 2,
                ));
            }
        }
        attrs
    }

    /// Attributes of a borderless full-screen window on the requested monitor.
    fn fullscreen_attributes(
        &self,
        el: &ActiveEventLoop,
        attrs: WindowAttributes,
        spec: &SurfaceSpec,
    ) -> WindowAttributes {
        let monitor = Self::find_monitor_handle(el, spec.output.as_deref())
            .or_else(|| el.primary_monitor())
            .or_else(|| el.available_monitors().next());
        self.named(attrs.with_fullscreen(Some(Fullscreen::Borderless(monitor))))
    }

    /// The X11 window class of windows and full-screen surfaces.
    fn named(&self, attrs: WindowAttributes) -> WindowAttributes {
        #[cfg(unix)]
        if self.flavor == Flavor::X11 {
            let app_id = &self.opts.app_id;
            return attrs.with_name(app_id.clone(), app_id.clone());
        }
        #[cfg(windows)]
        let attrs = attrs
            // The icon of the program (`crates/sonolux/build.rs`), if it has one.
            .with_window_icon(winit::window::Icon::from_resource(1, None).ok())
            .with_drag_and_drop(false);
        attrs
    }

    /// The name of the monitor `window` is on, as in the output list.
    fn monitor_name(&self, window: &Window) -> Option<String> {
        window.current_monitor()?.name().map(|name| short_name(&name).to_owned())
    }

    /// Map a new desktop window and finish its set-up (no-op for other
    /// surfaces).
    fn map_desktop(&mut self, id: SurfaceId) -> Result<(), PlatformError> {
        let Some(s) = self.surfaces.get_mut(&id) else { return Ok(()) };
        let Some(kind) = s.x11_kind else { return Ok(()) };
        // Map through winit: it unmaps windows it believes hidden when a
        // VisibilityNotify arrives. Its map also raises; the WM restacks
        // managed windows per _NET_WM_STATE, unmanaged ones we restack
        // here and again after the first frame (cross-connection order).
        s.window.set_visible(true);
        #[cfg(windows)]
        if let (Some(handle), Some(helper), Some(display), Some(config), Some(gl)) =
            (s.handle, &self.helper, &self.gl_display, &self.transparent_config, &s.gl)
        {
            if helper.copies_frames(display, config) {
                gl.show_through(crate::native::blend::FrameCopy::new(handle), s.size);
            }
            let _ = gl.make_current();
        }
        if let (Some(handle), Some(helper)) = (s.handle, &self.helper) {
            if cfg!(windows) {
                // winit sets all of a window's styles when it shows it, so
                // ours come last.
                helper.prepare_desktop(handle, kind, s.spec.layer, s.spec.click_through)?;
            }
            if kind == X11WindowType::OverrideRedirect {
                helper.restack(handle, s.spec.layer)?;
            }
            let keep_on_top = kind == X11WindowType::OverrideRedirect && crate::native::above(s.spec.layer);
            match (&self.watcher, s.spec.click_through) {
                (Some(w), click_through) if click_through || keep_on_top => {
                    helper.watch_window(w.ctl, handle, click_through, keep_on_top)
                }
                // Without the watcher, re-apply once after the WM had time to manage it.
                (None, true) => s.reapply_input_at = Some(Instant::now() + Duration::from_secs(1)),
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn destroy(&mut self, id: SurfaceId) {
        let Some(s) = self.surfaces.remove(&id) else { return };
        self.by_window.remove(&s.window.id());
        if let Some(gl) = &s.gl {
            let _ = gl.make_current();
        }
        self.handler.surface_closed(id);
        if self.cursor_focus == Some(id) {
            self.cursor_focus = None;
        }
        drop(s);
        tracing::debug!("{id}: destroyed");
    }
}

/// Pixel rectangle of a desktop surface on a monitor.
///
/// On top of windows it keeps clear of panels and docks (the EWMH
/// `work_area`, as layer-shell compositors do on Wayland), since window
/// managers stack "above" windows over panels too. Below windows the panels
/// cover it anyway, and `overlay` covers them on purpose
/// ([`crate::spec::covers_panels`]), so those use the whole monitor.
pub(super) fn desktop_px_rect(spec: &SurfaceSpec, monitor: &Monitor, work_area: Option<Rect>) -> Rect {
    let scale = if monitor.info.scale > 0.0 { monitor.info.scale } else { 1.0 };
    let area = match work_area {
        Some(wa) if crate::native::above(spec.layer) && !crate::spec::covers_panels(spec.layer) => {
            clip_to(monitor.px, wa)
        }
        _ => monitor.px,
    };
    let logical = Rect::new(
        0,
        0,
        (f64::from(area.width) / scale).round() as u32,
        (f64::from(area.height) / scale).round() as u32,
    );
    let r = desktop_rect(spec.anchor, spec.width, spec.height, spec.margin, logical).scaled(scale);
    Rect::new(area.x + r.x, area.y + r.y, r.width, r.height)
}

/// `monitor` minus what the work area excludes from it. EWMH has one work
/// area for all monitors, so only edges that fall inside this monitor
/// count, and a result smaller than half the monitor is ignored.
fn clip_to(monitor: Rect, wa: Rect) -> Rect {
    let (mx1, my1) = (monitor.x + monitor.width as i32, monitor.y + monitor.height as i32);
    let (wx1, wy1) = (wa.x + wa.width as i32, wa.y + wa.height as i32);
    let x0 = if wa.x > monitor.x && wa.x < mx1 { wa.x } else { monitor.x };
    let y0 = if wa.y > monitor.y && wa.y < my1 { wa.y } else { monitor.y };
    let x1 = if wx1 > x0 && wx1 < mx1 { wx1 } else { mx1 };
    let y1 = if wy1 > y0 && wy1 < my1 { wy1 } else { my1 };
    let clipped = Rect::new(x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32);
    if clipped.width * 2 < monitor.width || clipped.height * 2 < monitor.height {
        monitor
    } else {
        clipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn above_windows_keeps_clear_of_panels() {
        let m = Rect::new(0, 0, 1920, 1080);
        // A bottom panel and a left dock.
        assert_eq!(clip_to(m, Rect::new(0, 0, 1920, 1040)), Rect::new(0, 0, 1920, 1040));
        assert_eq!(clip_to(m, Rect::new(64, 0, 1856, 1080)), Rect::new(64, 0, 1856, 1080));
        // The work area spans two monitors: only edges inside this one count.
        assert_eq!(
            clip_to(Rect::new(1920, 0, 1920, 1080), Rect::new(0, 0, 3840, 1040)),
            Rect::new(1920, 0, 1920, 1040)
        );
        // Nonsense (a work area elsewhere, or tiny): the whole monitor.
        assert_eq!(clip_to(m, Rect::new(5000, 0, 100, 100)), m);
        assert_eq!(clip_to(m, Rect::new(0, 0, 300, 200)), m);
    }
    use sonolux_core::config::{Anchor, Dimension, InstanceConfig, Layer};
    use sonolux_core::output::OutputInfo;

    fn monitor(x: i32, scale: f64) -> Monitor {
        Monitor {
            info: OutputInfo {
                name: "DP-1".into(),
                description: String::new(),
                x,
                y: 0,
                width: 2560,
                height: 1440,
                scale,
                refresh_mhz: 0,
                primary: true,
            },
            px: Rect::new(x, 0, 2560, 1440),
            #[cfg(windows)]
            work: Rect::new(x, 0, 2560, 1440),
        }
    }

    #[test]
    fn desktop_rect_in_monitor_pixels() {
        let inst =
            InstanceConfig { anchor: Anchor::Bottom, height: Dimension::Px(100), ..Default::default() };
        let spec = SurfaceSpec::from_instance(&inst, None);
        assert_eq!(desktop_px_rect(&spec, &monitor(1920, 1.0), None), Rect::new(1920, 1340, 2560, 100));
        // 100 logical px at scale 2 = 200 physical.
        assert_eq!(desktop_px_rect(&spec, &monitor(0, 2.0), None), Rect::new(0, 1240, 2560, 200));
    }

    #[test]
    fn on_top_keeps_clear_of_panels_but_overlay_covers_them() {
        // A 48 px taskbar along the bottom.
        let work_area = Some(Rect::new(0, 0, 2560, 1392));
        let at = |layer| {
            let inst = InstanceConfig { anchor: Anchor::Fill, layer, ..Default::default() };
            desktop_px_rect(&SurfaceSpec::from_instance(&inst, None), &monitor(0, 1.0), work_area)
        };
        assert_eq!(at(Layer::Top), Rect::new(0, 0, 2560, 1392));
        assert_eq!(at(Layer::Overlay), Rect::new(0, 0, 2560, 1440));
        assert_eq!(at(Layer::Bottom), Rect::new(0, 0, 2560, 1440));
    }
}
