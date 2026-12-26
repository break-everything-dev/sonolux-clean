//! Platform commands and winit window events.

use std::time::Instant;

use sonolux_core::config::Mode;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key as WKey, NamedKey};
use winit::window::Fullscreen;

use super::App;
use crate::handler::AppHandler;
use crate::proxy::{Command, Internal};
use crate::types::{Key, Size, SurfaceId};

impl<E: Send + 'static, H: AppHandler<E>> App<E, H> {
    pub(super) fn command(&mut self, el: &ActiveEventLoop, cmd: Command<E>) {
        match cmd {
            Command::User(e) => self.handler.user_event(e, &self.proxy),
            Command::Create(id, spec) => self.create(el, id, *spec),
            Command::Destroy(id) => self.destroy(id),
            Command::SetFullscreen(id, on) => self.set_fullscreen(id, on),
            Command::Wake => self.resume_all(),
            Command::Quit => self.quit = true,
            Command::Internal(Internal::ActiveFullscreen(rect)) => {
                self.active_fullscreen = rect;
                self.update_occlusion(rect);
            }
            Command::Internal(Internal::Outputs(monitors)) => self.outputs_changed(el, monitors),
        }
    }

    pub(super) fn set_fullscreen(&mut self, id: SurfaceId, on: bool) {
        let Some(s) = self.surfaces.get_mut(&id) else { return };
        if s.mode == Mode::Desktop {
            tracing::debug!("{id}: desktop surfaces cannot go full-screen");
            return;
        }
        let target = if on { Some(Fullscreen::Borderless(s.window.current_monitor())) } else { None };
        s.window.set_fullscreen(target);
        self.fullscreen_state_changed(id, on);
    }

    pub(super) fn fullscreen_state_changed(&mut self, id: SurfaceId, on: bool) {
        let Some(s) = self.surfaces.get_mut(&id) else { return };
        let mode = if on { Mode::Fullscreen } else { Mode::Window };
        if s.mode == mode {
            return;
        }
        s.mode = mode;
        s.force_draw = true;
        if let (Some(handle), Some(helper)) = (s.handle, &self.helper) {
            let _ = helper.set_bypass_compositor(handle, u32::from(on));
        }
        if !on && self.cursor.disarm() {
            s.window.set_cursor_visible(true);
        } else if on && self.cursor_focus == Some(id) {
            self.cursor.moved(Instant::now());
        }
        self.handler.fullscreen_changed(id, on);
    }

    pub(super) fn window_event_for(&mut self, el: &ActiveEventLoop, id: SurfaceId, event: WindowEvent) {
        let now = Instant::now();
        match event {
            WindowEvent::CloseRequested => self.destroy(id),
            WindowEvent::RedrawRequested => self.draw(id),
            WindowEvent::Resized(new) => {
                let Some(s) = self.surfaces.get_mut(&id) else { return };
                let size = Size::new(new.width.max(1), new.height.max(1));
                let fs = s.window.fullscreen().is_some();
                if s.mode != Mode::Desktop && (s.mode == Mode::Fullscreen) != fs {
                    self.fullscreen_state_changed(id, fs);
                }
                let Some(s) = self.surfaces.get_mut(&id) else { return };
                if size != s.size {
                    s.size = size;
                    if let Some(gl) = &s.gl {
                        let _ = gl.make_current();
                        gl.resize(size);
                    }
                    s.force_draw = true;
                    self.handler.surface_resized(id, size);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, mut inner_size_writer } => {
                if let Some(s) = self.surfaces.get_mut(&id) {
                    s.scale = scale_factor;
                    // Windows also sends this when a window opens on a
                    // monitor with another scale, and would resize it: a
                    // desktop surface has the size its monitor gives it.
                    if cfg!(windows) && s.mode == Mode::Desktop {
                        let _ = inner_size_writer.request_inner_size(s.window.inner_size());
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                let key = map_key(&event.logical_key);
                self.handler.key(id, key, &self.proxy);
            }
            WindowEvent::CursorEntered { .. } => {
                self.cursor_focus = Some(id);
                if self.surfaces.get(&id).is_some_and(|s| s.mode == Mode::Fullscreen) {
                    self.cursor.moved(now);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.cursor_focus == Some(id) {
                    self.cursor_focus = None;
                }
                if self.cursor.disarm() {
                    if let Some(s) = self.surfaces.get(&id) {
                        s.window.set_cursor_visible(true);
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let Some(s) = self.surfaces.get_mut(&id) else { return };
                s.cursor_pos = (position.x, position.y);
                self.cursor_focus = Some(id);
                if s.mode == Mode::Fullscreen && self.cursor.moved(now) {
                    s.window.set_cursor_visible(true);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let Some(s) = self.surfaces.get_mut(&id) else { return };
                if s.mode == Mode::Desktop {
                    return;
                }
                let (x, y) = s.cursor_pos;
                if s.clicks.press(now, x, y) {
                    let fs = s.mode == Mode::Fullscreen;
                    tracing::debug!("{id}: double-click, full-screen -> {}", !fs);
                    self.set_fullscreen(id, !fs);
                }
            }
            _ => {}
        }
        let _ = el;
    }
}

fn map_key(key: &WKey) -> Key {
    match key {
        WKey::Named(NamedKey::ArrowLeft) => Key::Left,
        WKey::Named(NamedKey::ArrowRight) => Key::Right,
        WKey::Named(NamedKey::ArrowUp) => Key::Up,
        WKey::Named(NamedKey::ArrowDown) => Key::Down,
        WKey::Named(NamedKey::Space) => Key::Space,
        WKey::Named(NamedKey::Enter) => Key::Enter,
        WKey::Named(NamedKey::Escape) => Key::Escape,
        WKey::Named(NamedKey::F11) => Key::F11,
        WKey::Character(s) => match s.chars().next().map(|c| c.to_ascii_lowercase()) {
            Some(' ') => Key::Space,
            Some('f') => Key::F,
            Some('h') => Key::H,
            Some('k') => Key::K,
            Some('n') => Key::N,
            Some('p') => Key::P,
            Some('r') => Key::R,
            Some('q') => Key::Q,
            Some(c @ '0'..='9') => Key::Digit(c as u8 - b'0'),
            _ => Key::Other,
        },
        _ => Key::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map() {
        assert_eq!(map_key(&WKey::Named(NamedKey::F11)), Key::F11);
        assert_eq!(map_key(&WKey::Character("F".into())), Key::F);
        assert_eq!(map_key(&WKey::Character("5".into())), Key::Digit(5));
        assert_eq!(map_key(&WKey::Character("x".into())), Key::Other);
        assert_eq!(map_key(&WKey::Character("K".into())), Key::K);
    }
}
