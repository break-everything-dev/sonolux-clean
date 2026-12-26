//! `wasapi` backend: what Windows is playing, through its own loopback
//! capture of an output device.
//!
//! The thread sleeps until Windows signals new sound. Nothing is signalled
//! while no program plays anything, so the backend fills those gaps with
//! silence: the visuals fall instead of freezing. Every few seconds it
//! checks whether the default output changed and, if so, follows it.

use std::time::{Duration, Instant};

use sonolux_core::config::AudioConfig;
use wasapi::{
    initialize_mta, Device, DeviceEnumerator, Direction, SampleType, StreamMode, WasapiError, WaveFormat,
};

use super::{Backoff, Sink};
use crate::SourceInfo;

/// How often to check whether the default output changed.
const DEFAULT_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// Without sound for this long, wait longer between looks.
const QUIET_AFTER: Duration = Duration::from_secs(1);
/// Longest wait for sound just after some was heard, and when it is quiet.
const WAIT_PLAYING: Duration = Duration::from_millis(50);
const WAIT_QUIET: Duration = Duration::from_millis(500);
/// Sound Windows keeps for us, in its 100 ns units: room for a late wake-up.
const BUFFER_HNS: i64 = 2_000_000;
const CHANNELS: usize = 2;
const FRAME_BYTES: usize = CHANNELS * 4;

fn enumerator() -> Result<DeviceEnumerator, String> {
    // Fails harmlessly when this thread already uses COM in another mode.
    let _ = initialize_mta();
    DeviceEnumerator::new().map_err(|e| e.to_string())
}

/// The outputs (heard through loopback) or the inputs, with their names.
fn devices(all: &DeviceEnumerator, direction: Direction) -> Vec<(Device, String)> {
    let Ok(collection) = all.get_device_collection(direction) else { return Vec::new() };
    collection
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|d| d.get_friendlyname().ok().map(|name| (d, name)))
        .collect()
}

/// The device called `wanted`, or the default output.
fn find(all: &DeviceEnumerator, wanted: Option<&str>) -> Result<Device, String> {
    let Some(wanted) = wanted else {
        return all
            .get_default_device(Direction::Render)
            .map_err(|e| format!("Windows has no sound output to listen to: {e}"));
    };
    [Direction::Render, Direction::Capture]
        .into_iter()
        .flat_map(|direction| devices(all, direction))
        .find(|(_, name)| name.eq_ignore_ascii_case(wanted))
        .map(|(device, _)| device)
        .ok_or_else(|| format!("no sound device is called {wanted:?} (see `sonolux list sources`)"))
}

/// Check that there is an output to listen to; returns its name.
pub(crate) fn probe() -> Result<String, String> {
    let device = find(&enumerator()?, None)?;
    device.get_friendlyname().map_err(|e| e.to_string())
}

/// Outputs and inputs, for device pickers.
pub(crate) fn list_sources() -> Result<Vec<SourceInfo>, String> {
    let all = enumerator()?;
    let default = find(&all, None).and_then(|d| d.get_id().map_err(|e| e.to_string())).ok();
    let mut out = Vec::new();
    for (direction, is_monitor) in [(Direction::Render, true), (Direction::Capture, false)] {
        for (device, name) in devices(&all, direction) {
            let is_default = is_monitor && default.is_some() && device.get_id().ok() == default;
            out.push(SourceInfo { description: name.clone(), name, is_monitor, is_default });
        }
    }
    Ok(out)
}

/// Record until stopped, reconnecting with backoff.
pub(crate) fn run(cfg: &AudioConfig, mut sink: Sink) {
    let mut backoff = Backoff::new();
    while !sink.stopped() {
        sink.set_connecting();
        match record(cfg, &mut sink, &mut backoff) {
            Ok(End::Stopped) => return,
            Ok(End::DefaultChanged) => {}
            Err(e) => {
                sink.set_error(e);
                if backoff.wait(&sink) {
                    return;
                }
            }
        }
    }
}

enum End {
    Stopped,
    DefaultChanged,
}

/// One connection: record until something changes.
fn record(cfg: &AudioConfig, sink: &mut Sink, backoff: &mut Backoff) -> Result<End, String> {
    let rate = cfg.sample_rate.clamp(8_000, 192_000);
    let latency = Duration::from_millis(u64::from(cfg.latency_ms.clamp(2, 500)));
    let all = enumerator()?;
    let device = find(&all, cfg.device.as_deref())?;
    let name = device.get_friendlyname().unwrap_or_else(|_| "sound output".into());
    let id = device.get_id().map_err(|e| e.to_string())?;
    let failed = |e: WasapiError| format!("cannot listen to {name}: {e}");

    let mut client = device.get_iaudioclient().map_err(failed)?;
    // Windows converts whatever the device uses to this.
    let format = WaveFormat::new(32, 32, SampleType::Float, rate as usize, CHANNELS, None);
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: BUFFER_HNS };
    // Capturing from an output device means loopback.
    client.initialize_client(&format, Direction::Capture, mode, None).map_err(failed)?;
    let signal = client.set_get_eventhandle().map_err(failed)?;
    let capture = client.get_audiocaptureclient().map_err(failed)?;
    client.start_stream().map_err(failed)?;

    backoff.reset();
    sink.set_device(name.clone());
    sink.set_format(rate, CHANNELS as u16);
    sink.set_running();
    tracing::info!(device = %name, rate, latency_ms = cfg.latency_ms, "Windows sound capture connected");

    let mut bytes: Vec<u8> = Vec::new();
    let mut last_sound = Instant::now();
    // Up to here, sound or silence was handed on.
    let mut heard_until = Instant::now();
    let mut next_check = Instant::now() + DEFAULT_CHECK_INTERVAL;
    loop {
        if sink.stopped() {
            let _ = client.stop_stream();
            return Ok(End::Stopped);
        }
        let quiet = last_sound.elapsed() > QUIET_AFTER;
        let wait = if quiet { WAIT_QUIET } else { WAIT_PLAYING };
        let mut frames = 0;
        if signal.wait_for_event(wait.as_millis() as u32).is_ok() {
            // Windows signals every 10 ms; gather up to the latency asked
            // for, to wake up less often.
            let more = latency.saturating_sub(Duration::from_millis(10));
            if !more.is_zero() && sink.wait_until(Instant::now() + more) {
                return Ok(End::Stopped);
            }
            while let Some(n) = capture.get_next_packet_size().map_err(failed)?.filter(|n| *n > 0) {
                bytes.resize((n as usize * FRAME_BYTES).max(bytes.len()), 0);
                let (read, _) = capture.read_from_device(&mut bytes).map_err(failed)?;
                sink.push_f32le(&bytes[..read as usize * FRAME_BYTES], CHANNELS);
                frames += read;
            }
        }
        let now = Instant::now();
        if frames > 0 {
            last_sound = now;
            heard_until = now;
        } else if now - heard_until >= WAIT_PLAYING {
            let silent = (rate as f32 * (now - heard_until).as_secs_f32()) as usize;
            bytes.clear();
            bytes.resize(silent * FRAME_BYTES, 0);
            sink.push_f32le(&bytes, CHANNELS);
            heard_until = now;
        }
        if cfg.device.is_none() && Instant::now() >= next_check {
            next_check = Instant::now() + DEFAULT_CHECK_INTERVAL;
            match find(&all, None).and_then(|d| d.get_id().map_err(|e| e.to_string())) {
                Ok(now) if now != id => {
                    tracing::info!("the default output changed; following it");
                    return Ok(End::DefaultChanged);
                }
                _ => {}
            }
        }
    }
}
