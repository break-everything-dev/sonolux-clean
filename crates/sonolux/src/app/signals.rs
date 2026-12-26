//! SIGINT/SIGTERM shut down gracefully, SIGHUP reloads the config. On Windows
//! (`windows/signals.rs`) Ctrl+C and signing out do the former.

use std::sync::{Arc, Mutex};

#[cfg(unix)]
use anyhow::{Context, Result};
#[cfg(unix)]
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
#[cfg(unix)]
use signal_hook::iterator::{Handle, Signals};

use super::{AppEvent, EventSink};

#[cfg(windows)]
#[path = "../windows/signals.rs"]
mod console;
#[cfg(windows)]
pub use console::install;

/// Forwards events to the main loop once it exists. Signal handlers and the
/// IPC server start before the event loop (so an early SIGTERM is never fatal
/// and a second daemon fails fast); events that arrive before
/// [`Relay::connect`] are queued and delivered then.
#[derive(Default)]
pub struct Relay {
    inner: Mutex<RelayState>,
}

#[derive(Default)]
struct RelayState {
    sink: Option<EventSink>,
    queued: Vec<AppEvent>,
}

impl std::fmt::Debug for Relay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Relay").finish_non_exhaustive()
    }
}

impl Relay {
    /// A relay with no main loop yet.
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Deliver `event` now, or queue it until the main loop connects.
    pub fn send(&self, event: AppEvent) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match inner.sink.clone() {
            Some(sink) => {
                drop(inner);
                sink(event)
            }
            None => {
                inner.queued.push(event);
                true
            }
        }
    }

    /// Attach the main loop and deliver everything queued so far.
    pub fn connect(&self, sink: EventSink) {
        let queued = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.sink = Some(sink.clone());
            std::mem::take(&mut inner.queued)
        };
        for event in queued {
            sink(event);
        }
    }

    /// An [`EventSink`] that goes through this relay.
    pub fn sink(self: &Arc<Self>) -> EventSink {
        let relay = Arc::clone(self);
        Arc::new(move |event| relay.send(event))
    }
}

/// Stops the signal thread when dropped.
#[derive(Debug)]
pub struct SignalGuard {
    #[cfg(unix)]
    handle: Handle,
    #[cfg(unix)]
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl Drop for SignalGuard {
    fn drop(&mut self) {
        self.handle.close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Route signals to the main loop through `relay`. A second SIGINT/SIGTERM
/// while shutting down exits immediately, in case something hangs.
#[cfg(unix)]
pub fn install(relay: &Arc<Relay>) -> Result<SignalGuard> {
    let sink = relay.sink();
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP]).context("cannot install signal handlers")?;
    let handle = signals.handle();
    let thread = std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            let mut stopping = false;
            for sig in signals.forever() {
                match sig {
                    SIGHUP => {
                        sink(AppEvent::ReloadConfig);
                    }
                    // The conventional status for "killed by signal N" is 128 + N
                    // (130 for SIGINT, 143 for SIGTERM).
                    _ if stopping => {
                        tracing::warn!("second termination signal: exiting immediately");
                        std::process::exit(128 + sig);
                    }
                    _ => {
                        stopping = true;
                        if !sink(AppEvent::Shutdown) {
                            std::process::exit(128 + sig);
                        }
                    }
                }
            }
        })
        .context("cannot start signal thread")?;
    Ok(SignalGuard { handle, thread: Some(thread) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn relay_queues_until_connected() {
        let relay = Relay::new();
        assert!(relay.send(AppEvent::Shutdown));
        assert!(relay.send(AppEvent::PresetsChanged));
        let (tx, rx) = mpsc::channel();
        relay.connect(Arc::new(move |ev| tx.send(ev).is_ok()));
        assert!(matches!(rx.try_recv(), Ok(AppEvent::Shutdown)));
        assert!(matches!(rx.try_recv(), Ok(AppEvent::PresetsChanged)));
        assert!(relay.send(AppEvent::ReloadConfig));
        assert!(matches!(rx.try_recv(), Ok(AppEvent::ReloadConfig)));
    }
}
