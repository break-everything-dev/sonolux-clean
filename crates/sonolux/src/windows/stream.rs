//! Picture streams go through PipeWire to the KDE Plasma wallpaper; neither
//! exists on Windows. This stands in for `stream.rs`: a stream never opens.

use std::convert::Infallible;
use std::time::Duration;

/// What the hub tells the visualizer (the same as on Linux).
#[derive(Debug)]
#[allow(dead_code)] // Nobody sends them here.
pub enum HubEvent {
    /// The stream `key` can be connected to.
    Ready {
        /// Stream key (the instance name).
        key: String,
        /// Node id.
        node: u32,
        /// Serial number of the node.
        serial: Option<u64>,
    },
    /// Somebody started (`true`) or stopped watching stream `key`.
    Streaming {
        /// Stream key.
        key: String,
        /// Frames are wanted.
        on: bool,
    },
    /// Stream `key` is gone.
    Gone {
        /// Stream key.
        key: String,
        /// Why.
        error: String,
    },
    /// Time to render the next frame.
    Tick,
    /// The connection is gone, and every stream with it.
    Lost(String),
}

/// Where frames go: (stream key, RGBA bytes).
pub type FrameSink = Box<dyn Fn(&str, Vec<u8>) + Send>;

/// The streams. There can be none, so there is no value of this type.
#[derive(Debug)]
pub struct Hub(Infallible);

impl Hub {
    /// Always fails.
    pub fn spawn(
        _interval: Duration,
        _report: impl Fn(HubEvent) -> bool + Send + 'static,
    ) -> Result<Self, String> {
        Err("picture streams need PipeWire, which is on Linux only".into())
    }

    pub fn open(&self, _key: &str, _size: (u32, u32), _description: &str) {
        match self.0 {}
    }

    pub fn close(&self, _key: &str) {
        match self.0 {}
    }

    pub fn resize(&self, _key: &str, _size: (u32, u32)) {
        match self.0 {}
    }

    pub fn frame_sink(&self) -> FrameSink {
        match self.0 {}
    }

    pub fn set_divider(&self, _n: u32) {
        match self.0 {}
    }

    pub fn buffer(&self, _len: usize) -> Vec<u8> {
        match self.0 {}
    }

    pub fn tick_done(&self) {
        match self.0 {}
    }
}
