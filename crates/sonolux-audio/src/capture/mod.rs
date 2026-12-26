//! Live audio capture: a backend thread feeding a lock-free ring buffer.
//!
//! [`Capture::start`] spawns one thread that runs the selected backend. The
//! backend converts whatever it receives to interleaved stereo `f32` and
//! pushes it into a single-producer/single-consumer ring buffer ([`rtrb`]);
//! the main thread moves it into an [`Analyzer`] with [`Capture::drain_into`].
//! Backends block on reads (or sleep until the next chunk is due), never
//! spin, and reconnect with exponential backoff when the server goes away.
//! Dropping a [`Capture`] stops the thread.

#[cfg(unix)]
mod fifo;
#[cfg(feature = "file")]
mod file;
#[cfg(all(unix, feature = "pipewire"))]
pub(crate) mod pipewire;
#[cfg(all(unix, feature = "pulse"))]
pub(crate) mod pulse;
mod synthetic;
#[cfg(windows)]
pub(crate) mod wasapi;

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sonolux_core::config::{AudioBackendKind, AudioConfig};
use sonolux_core::ipc::AudioState;

use crate::analyzer::Analyzer;
use crate::AudioError;

/// Ring buffer size in samples (stereo interleaved): ~1.4 s at 48 kHz, enough
/// for the app to poll at a few Hz while idle without losing audio.
const RING_SAMPLES: usize = 1 << 17;
/// Peak level (linear) above which a block counts as "sound" for
/// [`AudioState::Playing`] (about -62 dBFS, the analyzer's noise gate).
const SOUND_THRESHOLD: f32 = 0.000_8;
/// Seconds without sound before the state turns to [`AudioState::Silent`].
const SILENT_AFTER_SECS: u64 = 1;
/// How long `Drop` waits for the capture thread before detaching it.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Largest channel count a backend may deliver; extra channels are ignored.
const MAX_SOURCE_CHANNELS: usize = 64;

/// What a capture is doing, for status displays and `sonolux doctor`.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureStatus {
    /// Backend in use: `pipewire`, `pulse`, `wasapi`, `fifo`, `file` or `synthetic`.
    pub backend: String,
    /// Human-readable source (device, monitor, FIFO path or file).
    pub device: String,
    /// Connection / signal state.
    pub state: AudioState,
    /// Sample rate of the captured stream (0 until known).
    pub sample_rate: u32,
    /// Channels delivered by the source before the stereo downmix (0 until known).
    pub channels: u16,
    /// Samples dropped because the consumer did not keep up (since start).
    pub dropped_samples: u64,
}

/// Backend-reported connection state.
#[derive(Debug, Clone, PartialEq)]
enum LinkState {
    Connecting,
    Running,
    Error(String),
}

#[derive(Debug)]
struct StatusInner {
    state: LinkState,
    device: String,
    channels: u16,
}

/// State shared between the capture thread and its owner.
pub(crate) struct Shared {
    stop: Mutex<bool>,
    stop_cv: Condvar,
    status: Mutex<StatusInner>,
    rate: AtomicU32,
    /// Milliseconds since `start` at which sound was last seen.
    last_sound_ms: AtomicU64,
    dropped: AtomicU64,
    start: Instant,
    #[cfg(all(unix, feature = "pipewire"))]
    pw_waker: Mutex<Option<::pipewire::channel::Sender<()>>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").field("rate", &self.rate).finish_non_exhaustive()
    }
}

/// Lock a mutex, recovering from poisoning (a panicking backend must not
/// take the app down with it).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn new() -> Self {
        Self {
            stop: Mutex::new(false),
            stop_cv: Condvar::new(),
            status: Mutex::new(StatusInner {
                state: LinkState::Connecting,
                device: String::new(),
                channels: 0,
            }),
            rate: AtomicU32::new(0),
            last_sound_ms: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            start: Instant::now(),
            #[cfg(all(unix, feature = "pipewire"))]
            pw_waker: Mutex::new(None),
        }
    }

    fn request_stop(&self) {
        *lock(&self.stop) = true;
        self.stop_cv.notify_all();
        #[cfg(all(unix, feature = "pipewire"))]
        if let Some(waker) = lock(&self.pw_waker).take() {
            // The loop may already be gone; nothing else to do then.
            let _ = waker.send(());
        }
    }

    fn stopped(&self) -> bool {
        *lock(&self.stop)
    }

    /// Sleep until `deadline` or until stopped; true when stopped.
    fn wait_until(&self, deadline: Instant) -> bool {
        let mut stopped = lock(&self.stop);
        loop {
            if *stopped {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            stopped = match self.stop_cv.wait_timeout(stopped, deadline - now) {
                Ok((guard, _)) => guard,
                Err(e) => e.into_inner().0,
            };
        }
    }
}

/// The producer side handed to a backend thread.
pub(crate) struct Sink {
    producer: rtrb::Producer<f32>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Sink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sink").finish_non_exhaustive()
    }
}

impl Sink {
    /// True once the owner asked the thread to stop.
    pub fn stopped(&self) -> bool {
        self.shared.stopped()
    }

    /// Sleep until `deadline` (or stop); true when stopped.
    pub fn wait_until(&self, deadline: Instant) -> bool {
        self.shared.wait_until(deadline)
    }

    /// Shared state (for backend-specific wake-up hooks).
    #[cfg_attr(not(all(unix, feature = "pipewire")), allow(dead_code))]
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    pub fn set_connecting(&self) {
        lock(&self.shared.status).state = LinkState::Connecting;
    }

    pub fn set_running(&self) {
        lock(&self.shared.status).state = LinkState::Running;
    }

    pub fn set_error(&self, message: impl Into<String>) {
        let message = message.into();
        tracing::warn!("audio capture: {message}");
        lock(&self.shared.status).state = LinkState::Error(message);
    }

    pub fn set_device(&self, device: impl Into<String>) {
        lock(&self.shared.status).device = device.into();
    }

    /// Announce the stream format (sample rate, source channels).
    pub fn set_format(&self, rate: u32, channels: u16) {
        self.shared.rate.store(rate, Ordering::Relaxed);
        lock(&self.shared.status).channels = channels;
    }

    /// Push `frames` frames; `sample(frame, channel)` reads one input sample.
    /// Downmixes to stereo, tracks loudness, drops what does not fit.
    #[inline]
    fn push_with(&mut self, frames: usize, channels: usize, sample: impl Fn(usize, usize) -> f32) {
        if channels == 0 || frames == 0 {
            return;
        }
        let ch = channels.min(MAX_SOURCE_CHANNELS);
        let room = self.producer.slots() / 2;
        let n = frames.min(room);
        if n < frames {
            self.shared.dropped.fetch_add(((frames - n) * 2) as u64, Ordering::Relaxed);
        }
        let mut peak = 0.0f32;
        if n > 0 {
            if let Ok(mut chunk) = self.producer.write_chunk(n * 2) {
                let mut tmp = [0.0f32; MAX_SOURCE_CHANNELS];
                let (a, b) = chunk.as_mut_slices();
                let frames_a = a.as_chunks_mut::<2>().0.iter_mut();
                let frames_b = b.as_chunks_mut::<2>().0.iter_mut();
                for (i, out) in frames_a.chain(frames_b).enumerate() {
                    for (c, t) in tmp.iter_mut().enumerate().take(ch) {
                        *t = sample(i, c);
                    }
                    let (l, r) = crate::analyzer::downmix_frame(&tmp[..ch]);
                    out[0] = l;
                    out[1] = r;
                    peak = peak.max(l.abs()).max(r.abs());
                }
                chunk.commit_all();
            }
        }
        if peak > SOUND_THRESHOLD && peak.is_finite() {
            let ms = self.shared.start.elapsed().as_millis() as u64;
            self.shared.last_sound_ms.store(ms.max(1), Ordering::Relaxed);
        }
    }

    /// Push interleaved `f32` samples.
    pub fn push_f32(&mut self, samples: &[f32], channels: usize) {
        if channels == 0 {
            return;
        }
        self.push_with(samples.len() / channels, channels, |f, c| samples[f * channels + c]);
    }

    /// Push interleaved little-endian `f32` bytes.
    #[cfg_attr(not(any(windows, feature = "pipewire", feature = "pulse")), allow(dead_code))]
    pub fn push_f32le(&mut self, bytes: &[u8], channels: usize) {
        if channels == 0 {
            return;
        }
        let frames = bytes.len() / 4 / channels;
        self.push_with(frames, channels, |f, c| {
            let i = (f * channels + c) * 4;
            f32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]])
        });
    }

    /// Push interleaved little-endian signed 16-bit bytes.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn push_s16le(&mut self, bytes: &[u8], channels: usize) {
        if channels == 0 {
            return;
        }
        let frames = bytes.len() / 2 / channels;
        self.push_with(frames, channels, |f, c| {
            let i = (f * channels + c) * 2;
            f32::from(i16::from_le_bytes([bytes[i], bytes[i + 1]])) / 32_768.0
        });
    }
}

/// Exponential backoff between reconnection attempts (0.5 s doubling to 10 s).
#[derive(Debug)]
pub(crate) struct Backoff {
    next: Duration,
}

impl Backoff {
    const FIRST: Duration = Duration::from_millis(500);
    const MAX: Duration = Duration::from_secs(10);

    pub fn new() -> Self {
        Self { next: Self::FIRST }
    }

    /// A connection worked: start again from the shortest delay.
    pub fn reset(&mut self) {
        self.next = Self::FIRST;
    }

    /// Sleep for the current delay (interrupted by stop); true when stopped.
    pub fn wait(&mut self, sink: &Sink) -> bool {
        let stopped = sink.wait_until(Instant::now() + self.next);
        self.next = (self.next * 2).min(Self::MAX);
        stopped
    }
}

/// Live audio capture on a background thread.
pub struct Capture {
    consumer: rtrb::Consumer<f32>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    done: mpsc::Receiver<()>,
    backend: AudioBackendKind,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture").field("backend", &self.backend).field("status", &self.status()).finish()
    }
}

/// Short name of a backend kind, as shown in status output.
pub fn backend_name(kind: AudioBackendKind) -> &'static str {
    match kind {
        AudioBackendKind::Auto => "auto",
        AudioBackendKind::Pulse => "pulse",
        AudioBackendKind::Pipewire => "pipewire",
        AudioBackendKind::Wasapi => "wasapi",
        AudioBackendKind::Fifo => "fifo",
        AudioBackendKind::File => "file",
        AudioBackendKind::Synthetic => "synthetic",
    }
}

/// Resolve `auto`: Windows has one way to hear what is playing.
#[cfg(windows)]
fn resolve_auto() -> Result<AudioBackendKind, AudioError> {
    Ok(AudioBackendKind::Wasapi)
}

/// Resolve `auto` to a concrete backend: native PipeWire if a PipeWire
/// server answers, else PulseAudio (also works through pipewire-pulse).
#[cfg(not(windows))]
#[allow(clippy::vec_init_then_push)] // pushes are feature-dependent
fn resolve_auto() -> Result<AudioBackendKind, AudioError> {
    let mut reasons = Vec::new();
    #[cfg(all(unix, feature = "pipewire"))]
    match pipewire::probe() {
        Ok(_) => return Ok(AudioBackendKind::Pipewire),
        Err(e) => reasons.push(format!("pipewire: {e}")),
    }
    #[cfg(not(all(unix, feature = "pipewire")))]
    reasons.push("pipewire: not compiled in".to_owned());
    #[cfg(all(unix, feature = "pulse"))]
    match pulse::probe() {
        Ok(_) => return Ok(AudioBackendKind::Pulse),
        Err(e) => reasons.push(format!("pulse: {e}")),
    }
    #[cfg(not(all(unix, feature = "pulse")))]
    reasons.push("pulse: not compiled in".to_owned());
    Err(AudioError::NoBackend(reasons.join("; ")))
}

impl Capture {
    /// Start capturing as configured.
    ///
    /// `auto` picks native PipeWire, else PulseAudio, else fails with
    /// [`AudioError::NoBackend`]. Explicit network backends never fail here:
    /// if the server is not reachable yet the thread keeps retrying and
    /// [`Capture::status`] reports [`AudioState::Connecting`] / [`AudioState::Error`].
    pub fn start(cfg: &AudioConfig) -> Result<Self, AudioError> {
        let backend = match cfg.backend {
            AudioBackendKind::Auto => resolve_auto()?,
            other => other,
        };
        type Runner = Box<dyn FnOnce(Sink) + Send>;
        let cfg = cfg.clone();
        let runner: Runner = match backend {
            AudioBackendKind::Auto => return Err(AudioError::NoBackend("auto did not resolve".into())),
            AudioBackendKind::Synthetic => Box::new(move |sink| synthetic::run(&cfg, sink)),
            #[cfg(unix)]
            AudioBackendKind::Fifo => Box::new(move |sink| fifo::run(&cfg, sink)),
            #[cfg(not(unix))]
            AudioBackendKind::Fifo => return Err(AudioError::NotCompiled("fifo")),
            #[cfg(windows)]
            AudioBackendKind::Wasapi => Box::new(move |sink| wasapi::run(&cfg, sink)),
            #[cfg(not(windows))]
            AudioBackendKind::Wasapi => return Err(AudioError::NotCompiled("wasapi")),
            #[cfg(feature = "file")]
            AudioBackendKind::File => {
                let path = cfg.file.clone().ok_or_else(|| {
                    AudioError::Config("the file backend needs `audio.file` (or --audio-file)".into())
                })?;
                // Fail early on unreadable files rather than in the thread.
                crate::FileDecoder::open(&path)?;
                Box::new(move |sink| file::run(&path, sink))
            }
            #[cfg(not(feature = "file"))]
            AudioBackendKind::File => return Err(AudioError::NotCompiled("file")),
            #[cfg(all(unix, feature = "pulse"))]
            AudioBackendKind::Pulse => Box::new(move |sink| pulse::run(&cfg, sink)),
            #[cfg(not(all(unix, feature = "pulse")))]
            AudioBackendKind::Pulse => return Err(AudioError::NotCompiled("pulse")),
            #[cfg(all(unix, feature = "pipewire"))]
            AudioBackendKind::Pipewire => Box::new(move |sink| pipewire::run(&cfg, sink)),
            #[cfg(not(all(unix, feature = "pipewire")))]
            AudioBackendKind::Pipewire => return Err(AudioError::NotCompiled("pipewire")),
        };

        let (producer, consumer) = rtrb::RingBuffer::new(RING_SAMPLES);
        let shared = Arc::new(Shared::new());
        let sink = Sink { producer, shared: Arc::clone(&shared) };
        let (done_tx, done) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name(format!("sonolux-audio-{}", backend_name(backend)))
            .spawn(move || {
                runner(sink);
                // The receiver may be gone if the owner gave up waiting.
                let _ = done_tx.send(());
            })
            .map_err(AudioError::Thread)?;
        tracing::info!(backend = backend_name(backend), "audio capture started");
        Ok(Self { consumer, shared, thread: Some(thread), done, backend })
    }

    /// The concrete backend in use (never `auto`).
    pub fn backend(&self) -> AudioBackendKind {
        self.backend
    }

    /// Move all captured audio into `analyzer`, updating its sample rate if
    /// the stream's rate changed. Returns the number of frames moved.
    pub fn drain_into(&mut self, analyzer: &mut Analyzer) -> usize {
        let rate = self.shared.rate.load(Ordering::Relaxed);
        if rate != 0 && rate != analyzer.sample_rate() {
            tracing::debug!(rate, "capture sample rate changed");
            analyzer.set_sample_rate(rate);
        }
        let n = self.consumer.slots() & !1;
        if n == 0 {
            return 0;
        }
        if let Ok(chunk) = self.consumer.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            analyzer.push_interleaved(a, 2);
            analyzer.push_interleaved(b, 2);
            chunk.commit_all();
        }
        n / 2
    }

    /// Current backend, device, state and format.
    pub fn status(&self) -> CaptureStatus {
        let inner = lock(&self.shared.status);
        let state = match &inner.state {
            LinkState::Connecting => AudioState::Connecting,
            LinkState::Error(e) => AudioState::Error(e.clone()),
            LinkState::Running => {
                let last = self.shared.last_sound_ms.load(Ordering::Relaxed);
                let now = self.shared.start.elapsed().as_millis() as u64;
                if last > 0 && now.saturating_sub(last) <= SILENT_AFTER_SECS * 1000 {
                    AudioState::Playing
                } else {
                    AudioState::Silent
                }
            }
        };
        CaptureStatus {
            backend: backend_name(self.backend).to_owned(),
            device: inner.device.clone(),
            state,
            sample_rate: self.shared.rate.load(Ordering::Relaxed),
            channels: inner.channels,
            dropped_samples: self.shared.dropped.load(Ordering::Relaxed),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shared.request_stop();
        match self.done.recv_timeout(STOP_TIMEOUT) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(t) = self.thread.take() {
                    let _ = t.join();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // A read is stuck inside the sound server library; let the
                // thread finish on its own rather than hang the app.
                tracing::warn!("audio capture thread did not stop in time; detaching it");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonolux_core::config::AnalysisConfig;

    fn synthetic() -> AudioConfig {
        AudioConfig { backend: AudioBackendKind::Synthetic, ..AudioConfig::default() }
    }

    #[test]
    fn synthetic_capture_delivers_real_time_audio() {
        let mut cap = Capture::start(&synthetic()).unwrap();
        let mut analyzer = Analyzer::new(&AnalysisConfig::default(), 44_100);
        std::thread::sleep(Duration::from_millis(500));
        let frames = cap.drain_into(&mut analyzer);
        let st = cap.status();
        assert_eq!(analyzer.sample_rate(), 48_000);
        // ~0.5 s of audio, paced in real time (allow scheduling slack).
        assert!((15_000..=40_000).contains(&frames), "{frames} frames");
        assert_eq!(st.backend, "synthetic");
        assert_eq!(st.state, AudioState::Playing);
        assert_eq!((st.sample_rate, st.channels), (48_000, 2));
    }

    #[test]
    fn drop_stops_the_thread_promptly() {
        let cap = Capture::start(&synthetic()).unwrap();
        let t = Instant::now();
        drop(cap);
        assert!(t.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn file_backend_requires_a_path() {
        let cfg = AudioConfig { backend: AudioBackendKind::File, file: None, ..AudioConfig::default() };
        assert!(Capture::start(&cfg).is_err());
    }

    #[test]
    fn sink_downmixes_and_counts_drops() {
        let (producer, mut consumer) = rtrb::RingBuffer::new(8);
        let mut sink = Sink { producer, shared: Arc::new(Shared::new()) };
        sink.push_f32(&[0.5, 0.5, 0.5, 0.5, 0.5, 0.5], 6);
        sink.push_s16le(&[0x00, 0x40, 0x00, 0xC0], 2);
        assert_eq!(consumer.slots(), 4);
        let v: Vec<f32> = (0..4).map(|_| consumer.pop().unwrap()).collect();
        assert_eq!(v, vec![0.5, 0.5, 0.5, -0.5]);
        sink.push_f32(&[0.1; 20], 2);
        assert_eq!(consumer.slots(), 8);
        assert_eq!(sink.shared.dropped.load(Ordering::Relaxed), 12);
    }
}
