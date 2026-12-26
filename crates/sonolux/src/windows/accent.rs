//! The accent colour of Windows, for `palette = "accent"` (the same
//! interface as `accent.rs`, which asks the Linux desktops).

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use sonolux_core::palette::Rgb;

/// How often to look: reading it is one registry value.
const CHECK_EVERY: Duration = Duration::from_secs(30);

/// Where the accent colour came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Settings > Personalisation > Colours.
    Windows,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Windows settings")
    }
}

/// The accent colour now.
pub fn read_with_timeout() -> Option<(Rgb, Source)> {
    sonolux_core::windows::accent_color().map(|rgb| (rgb, Source::Windows))
}

/// Keeps the app's accent colour current.
#[derive(Debug)]
pub struct Watcher {
    refresh: Sender<()>,
}

impl Watcher {
    /// Start watching; `deliver` receives every new colour.
    pub fn spawn(deliver: impl Fn(Rgb) -> bool + Send + Sync + 'static) -> std::io::Result<Self> {
        let (refresh, requests) = mpsc::channel::<()>();
        std::thread::Builder::new().name("accent".into()).spawn(move || {
            let mut last = None;
            loop {
                if let Some((rgb, _)) = read_with_timeout().filter(|(rgb, _)| last != Some(*rgb)) {
                    tracing::info!("accent colour {}", rgb.to_hex());
                    last = Some(rgb);
                    if !deliver(rgb) {
                        return;
                    }
                }
                if requests.recv_timeout(CHECK_EVERY) == Err(RecvTimeoutError::Disconnected) {
                    return;
                }
            }
        })?;
        Ok(Self { refresh })
    }

    /// Read the colour again (e.g. after `sonolux reload`).
    pub fn refresh(&self) {
        let _ = self.refresh.send(());
    }
}
