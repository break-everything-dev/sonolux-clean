//! A thread that notices when a full-screen application takes over a monitor
//! and when monitors change. It sleeps in Windows' message queue; nothing is
//! polled.
//!
//! Windows reports which window comes to the front, and, for the program that
//! window belongs to, when a window of it moves or changes size.

use std::cell::RefCell;
use std::sync::mpsc;
use std::thread::JoinHandle;

use sonolux_core::windows::{from_wide, wide};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, PostQuitMessage,
    RegisterClassW, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, GWL_STYLE, MSG, OBJID_WINDOW,
    WINEVENT_OUTOFCONTEXT, WM_CLOSE, WM_DISPLAYCHANGE, WM_SETTINGCHANGE, WNDCLASSW, WS_CAPTION,
};

use super::outputs::{query_monitors, rect, Monitor};
use super::{HiddenWindow, NativeWindow};
use crate::error::PlatformError;
use crate::proxy::Internal;
use crate::spec::Rect;

const CLASS: &str = "SonoluxWatcher";

/// The running thread.
#[derive(Debug)]
pub(crate) struct Watcher {
    /// Its window: takes `WM_CLOSE` to end.
    pub(crate) ctl: NativeWindow,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    pub(crate) fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the callbacks need; they get no pointer of ours, but they run on the
/// watcher's own thread.
struct State {
    send: Box<dyn Fn(Internal) -> bool>,
    watch_fullscreen: bool,
    monitors: Vec<Monitor>,
    /// The last report, so that each change is sent once.
    last: Option<Option<Rect>>,
    /// Movement of the windows of the front program.
    moves: HWINEVENTHOOK,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with_borrow_mut(|s| {
        if let Some(s) = s.as_mut() {
            f(s);
        }
    });
}

/// Start the watcher. `send` returns `false` once nobody listens.
pub(crate) fn spawn(
    _display: Option<String>,
    watch_fullscreen: bool,
    send: impl Fn(Internal) -> bool + Send + 'static,
) -> Result<Watcher, PlatformError> {
    let (ready, started) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("sonolux-watch".into())
        .spawn(move || run(watch_fullscreen, Box::new(send), &ready))
        .map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    let ctl = started.recv().map_err(|_| PlatformError::EventLoop("the watcher did not start".into()))??;
    Ok(Watcher { ctl, thread: Some(thread) })
}

fn run(
    watch_fullscreen: bool,
    send: Box<dyn Fn(Internal) -> bool>,
    ready: &mpsc::Sender<Result<NativeWindow, PlatformError>>,
) {
    let class = wide(CLASS);
    // SAFETY: plain data; every pointer in it outlives the call.
    unsafe {
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(window_proc);
        wc.hInstance = GetModuleHandleW(std::ptr::null());
        wc.lpszClassName = class.as_ptr();
        // Fails when an earlier watcher registered it: just as good.
        RegisterClassW(&wc);
    }
    // An ordinary window, only never shown: message-only windows do not hear
    // about monitor changes.
    let window = match HiddenWindow::new(CLASS) {
        Ok(w) => w,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let state =
        State { send, watch_fullscreen, monitors: query_monitors(), last: None, moves: std::ptr::null_mut() };
    STATE.set(Some(state));
    let _ = ready.send(Ok(window.0));
    let front = if watch_fullscreen {
        // SAFETY: the callback matches the type; out-of-context hooks run on
        // this thread, from its message loop.
        unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                std::ptr::null_mut(),
                Some(event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        }
    } else {
        std::ptr::null_mut()
    };
    with_state(State::front_changed);
    // SAFETY: the usual message loop with a live message structure.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
        if !front.is_null() {
            UnhookWinEvent(front);
        }
    }
    with_state(State::stop_following);
    STATE.set(None);
}

impl State {
    fn stop_following(&mut self) {
        if !self.moves.is_null() {
            // SAFETY: a hook this thread set and has not removed yet.
            unsafe { UnhookWinEvent(self.moves) };
            self.moves = std::ptr::null_mut();
        }
    }

    /// Another window came to the front: follow that one's size.
    fn front_changed(&mut self) {
        if !self.watch_fullscreen {
            return;
        }
        self.stop_following();
        // SAFETY: these take any window handle, also a stale one.
        unsafe {
            let front = GetForegroundWindow();
            let mut process = 0;
            let thread = GetWindowThreadProcessId(front, &mut process);
            if thread != 0 {
                self.moves = SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    std::ptr::null_mut(),
                    Some(event_proc),
                    process,
                    thread,
                    WINEVENT_OUTOFCONTEXT,
                );
            }
        }
        self.report();
    }

    fn report(&mut self) {
        let now = active_fullscreen();
        if self.last != Some(now) {
            self.last = Some(now);
            (self.send)(Internal::ActiveFullscreen(now));
        }
    }

    fn monitors_changed(&mut self) {
        let now = query_monitors();
        if now != self.monitors {
            self.monitors = now.clone();
            (self.send)(Internal::Outputs(now));
        }
    }
}

/// The rectangle of the front window if it fills its monitor.
fn active_fullscreen() -> Option<Rect> {
    // SAFETY: these take any window handle, also a stale one, and write into
    // live locals of the sizes given.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        let mut class = [0u16; 64];
        let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        // The desktop itself fills every monitor.
        if ["Progman", "WorkerW"].iter().any(|c| from_wide(&class[..len]).as_os_str() == *c) {
            return None;
        }
        // Maximised is not full screen, even with a taskbar that hides itself.
        let caption = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION;
        if IsZoomed(hwnd) != 0 && caption {
            return None;
        }
        let mut window = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if GetWindowRect(hwnd, &mut window) == 0 || GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        let m = info.rcMonitor;
        let fills = window.left <= m.left
            && window.top <= m.top
            && window.right >= m.right
            && window.bottom >= m.bottom;
        fills.then(|| rect(m))
    }
}

unsafe extern "system" fn event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        with_state(State::front_changed);
    // SAFETY: no preconditions.
    } else if object == OBJID_WINDOW && hwnd == unsafe { GetForegroundWindow() } {
        with_state(State::report);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // SAFETY: ends this thread's own message loop.
        WM_CLOSE => unsafe { PostQuitMessage(0) },
        // The second also comes when the taskbar moves (and for much else;
        // only a real difference is reported).
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => with_state(State::monitors_changed),
        // SAFETY: forwards exactly what Windows passed.
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
    0
}
