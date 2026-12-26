//! Ctrl+C, closing the console and signing out end the visualizer in an
//! orderly way (what SIGINT and SIGTERM do on Linux).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use windows_sys::core::BOOL;
use windows_sys::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT};

use super::{Relay, SignalGuard};
use crate::app::{AppEvent, EventSink};

static SINK: OnceLock<EventSink> = OnceLock::new();
static STOPPING: AtomicBool = AtomicBool::new(false);

/// Runs on a thread that Windows starts for it.
unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
    let Some(sink) = SINK.get() else { return 0 };
    if STOPPING.swap(true, Ordering::SeqCst) || !sink(AppEvent::Shutdown) {
        // Again: something hangs. The status of a program ended by Ctrl+C.
        std::process::exit(130);
    }
    if !matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        // The console closes or the user signs out: Windows ends the process
        // when this returns, so give it time to finish.
        std::thread::sleep(Duration::from_secs(4));
    }
    1
}

/// Route console events to the main loop through `relay`.
pub fn install(relay: &Arc<Relay>) -> Result<SignalGuard> {
    let _ = SINK.set(relay.sink());
    // SAFETY: the handler has the signature Windows expects and lives forever.
    if unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) } == 0 {
        return Err(std::io::Error::last_os_error()).context("cannot handle Ctrl+C");
    }
    Ok(SignalGuard {})
}
