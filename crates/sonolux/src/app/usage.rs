//! The visualizer's own usage history (see [`sonolux_core::usage`]).
//!
//! [`UsageMeter`] rides on wake-ups the visualizer already has: the frame
//! loop calls [`UsageMeter::frame`] for each frame drawn and
//! [`UsageMeter::tick`] on each frame and idle tick. It never wakes the
//! process itself. At most every [`SAMPLE_EVERY`] it reads the process's CPU
//! clock (all threads, Mesa's rendering threads included) and records a
//! sample in memory.
//!
//! When a sample starts a new 15-minute slot, and when the meter is dropped
//! (quit, restart in place), it merges what it recorded into the history
//! file. The merge holds an exclusive lock on a separate lock file and
//! replaces the file atomically, so two visualizer processes add up rather
//! than overwrite each other. If another process holds the lock, the write
//! waits for the next slot: the visualizer never blocks on it.

use std::fs::{self, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sonolux_core::usage::{slot_start, PresetShare, Sample, UsageHistory, UsageReport, OTHERS};

/// How often to read the CPU clock while the visualizer is awake.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(10);
/// Shortest sample that updates the "now" figure.
const NOW_MIN_SECS: f64 = 1.0;
/// Visualizations tracked per sample; more are counted as one.
const MAX_SHARES: usize = 16;
/// Largest report sent over IPC (the protocol's limit is 1 MiB).
const REPORT_BUDGET: usize = 900 << 10;

/// CPU time of this process, all threads, seconds.
#[cfg(windows)]
pub use sonolux_core::windows::process_cpu_secs;

/// CPU time of this process, all threads, seconds.
#[cfg(unix)]
pub fn process_cpu_secs() -> Option<f64> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime only writes the timespec we pass, which is valid
    // for the call.
    let r = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    (r == 0).then_some(ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9)
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Where the last sample ended.
#[derive(Debug, Clone, Copy)]
struct Mark {
    at: Instant,
    cpu: f64,
}

/// What was drawn since the last sample.
#[derive(Debug, Default)]
struct Interval {
    frames: u64,
    software: bool,
    shares: Vec<PresetShare>,
}

/// Records CPU time and frames, and keeps the history file up to date.
#[derive(Debug)]
pub struct UsageMeter {
    /// The history file; `None` keeps the history in memory only.
    file: Option<PathBuf>,
    /// The config file switched the history off.
    switched_off: bool,
    /// The file as last read or written.
    saved: UsageHistory,
    saved_mtime: Option<SystemTime>,
    /// Recorded by this process and not yet in the file.
    pending: UsageHistory,
    last: Option<Mark>,
    interval: Interval,
    now_cores: Option<f64>,
    drawing: bool,
    /// Slot of the last sample: a new one triggers a write.
    slot: Option<i64>,
    /// The last write failed (logged once until one succeeds).
    write_failed: bool,
}

impl UsageMeter {
    /// A meter saving to `file` (read now), or keeping its history in memory.
    pub fn new(file: Option<PathBuf>) -> Self {
        let mut meter = Self {
            file,
            switched_off: false,
            saved: UsageHistory::default(),
            saved_mtime: None,
            pending: UsageHistory::default(),
            last: None,
            interval: Interval::default(),
            now_cores: None,
            drawing: false,
            slot: None,
            write_failed: false,
        };
        meter.reload_if_changed();
        meter.last = process_cpu_secs().map(|cpu| Mark { at: Instant::now(), cpu });
        meter
    }

    /// Save to `file` from now on, or (with `None`) nowhere; `switched_off`
    /// says that the config file asked for that. What was recorded while
    /// nothing was saved never reaches a file.
    pub fn set_file(&mut self, file: Option<PathBuf>, switched_off: bool) {
        self.switched_off = switched_off;
        if file == self.file {
            return;
        }
        self.file = file;
        self.saved = UsageHistory::default();
        self.saved_mtime = None;
        self.pending = UsageHistory::default();
        self.reload_if_changed();
    }

    /// One frame of `preset` was drawn on a `width` x `height` surface.
    /// Allocation-free once the preset has been seen in this sample.
    pub fn frame(&mut self, preset: &str, width: u32, height: u32, software: bool) {
        let i = &mut self.interval;
        i.frames += 1;
        i.software |= software;
        // Software rendering costs per pixel; on the GPU the CPU's part is
        // mostly per frame.
        let weight = if software { f64::from(width) * f64::from(height) } else { 1.0 };
        let preset = if i.shares.len() >= MAX_SHARES && !i.shares.iter().any(|s| s.preset == preset) {
            OTHERS
        } else {
            preset
        };
        match i.shares.iter_mut().find(|s| s.preset == preset) {
            Some(s) => {
                s.weight += weight;
                s.frames += 1;
            }
            None => i.shares.push(PresetShare { preset: preset.to_owned(), weight, frames: 1 }),
        }
    }

    /// Called on every wake-up the visualizer has anyway: samples when
    /// [`SAMPLE_EVERY`] has passed.
    pub fn tick(&mut self, now: Instant) {
        match self.last {
            Some(last) if now.saturating_duration_since(last.at) < SAMPLE_EVERY => {}
            _ => self.sample(now),
        }
    }

    /// Record what happened since the last sample.
    fn sample(&mut self, now: Instant) {
        let Some(cpu) = process_cpu_secs() else { return };
        let Some(last) = self.last.replace(Mark { at: now, cpu }) else { return };
        let secs = now.saturating_duration_since(last.at).as_secs_f64();
        let used = (cpu - last.cpu).max(0.0);
        let end = unix_now();
        let interval = std::mem::take(&mut self.interval);
        self.pending.record(&Sample {
            end,
            secs,
            cpu_secs: used,
            frames: interval.frames,
            software: interval.software,
            presets: &interval.shares,
        });
        // Shorter samples (a report right after another) are too noisy.
        if secs >= NOW_MIN_SECS || self.now_cores.is_none() && secs > 0.0 {
            self.now_cores = Some(used / secs);
        }
        self.drawing = interval.frames > 0;
        let slot = slot_start(end);
        if self.slot.is_some_and(|s| s != slot) {
            self.write();
        }
        self.slot = Some(slot);
    }

    /// The history so far (the file's and this process's), for
    /// [`sonolux_core::ipc::Request::Usage`]. `software`: the visualizer
    /// draws on the CPU.
    pub fn report(&mut self, software: bool) -> UsageReport {
        self.sample(Instant::now());
        self.reload_if_changed();
        let mut history = self.saved.clone();
        history.merge(&self.pending);
        let at = unix_now() as i64;
        history.prune(at);
        history.sort_presets();
        let report = UsageReport {
            slots: history.slots,
            now_cores: self.now_cores,
            cpus: std::thread::available_parallelism()
                .map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX)),
            software,
            drawing: self.drawing,
            saved: self.file.is_some(),
            switched_off: self.switched_off,
            at,
        };
        fit_report(report, REPORT_BUDGET)
    }

    /// Merge what this process recorded into the file.
    pub fn flush(&mut self) {
        // Count up to this moment.
        self.sample(Instant::now());
        self.write();
    }

    fn write(&mut self) {
        let Some(path) = self.file.clone() else { return };
        if self.pending.is_empty() {
            return;
        }
        match merge_into(&path, &self.pending) {
            Ok(Some(history)) => {
                self.saved = history;
                self.saved_mtime = mtime(&path);
                self.pending = UsageHistory::default();
                if std::mem::take(&mut self.write_failed) {
                    tracing::info!("usage history saved again to {}", path.display());
                }
            }
            // Another process is writing: try again with the next slot.
            Ok(None) => {}
            Err(e) => {
                if !std::mem::replace(&mut self.write_failed, true) {
                    tracing::warn!("cannot save the usage history to {}: {e}", path.display());
                }
            }
        }
    }

    /// Re-read the file if another process changed it.
    fn reload_if_changed(&mut self) {
        let Some(path) = &self.file else { return };
        let now = mtime(path);
        if now == self.saved_mtime {
            return;
        }
        if now.is_none() {
            // Deleted: start afresh.
            self.saved = UsageHistory::default();
            self.saved_mtime = None;
            return;
        }
        match UsageHistory::load(path) {
            Ok((history, dropped)) => {
                if dropped > 0 {
                    tracing::warn!("usage history {}: ignored {dropped} damaged entries", path.display());
                }
                self.saved = history;
                self.saved_mtime = now;
            }
            Err(e) => {
                tracing::warn!("{e}");
                // Not again until it changes.
                self.saved_mtime = now;
            }
        }
    }
}

impl Drop for UsageMeter {
    fn drop(&mut self) {
        self.flush();
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Add `pending` to the history file at `path` under an exclusive lock and
/// return the merged history; `Ok(None)` if another process holds the lock.
/// A file that cannot be read is kept as `usage.json.bad` and replaced.
fn merge_into(path: &Path, pending: &UsageHistory) -> std::io::Result<Option<UsageHistory>> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let lock_path = path.with_extension("lock");
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let mut history = match UsageHistory::load(path) {
        Ok((history, _)) => history,
        Err(e) => {
            let bad = path.with_extension("json.bad");
            tracing::warn!("{e}; starting a new usage history (the old file is kept as {})", bad.display());
            let _ = fs::rename(path, &bad);
            UsageHistory::default()
        }
    };
    history.merge(pending);
    history.prune(unix_now() as i64);
    history.sort_presets();
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = write_file(&tmp, history.to_json().as_bytes()).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    drop(lock);
    written.map(|()| Some(history))
}

/// No fsync: it can stall the frame loop for a while on a busy disk, and
/// losing the last minutes of usage after a crash is harmless.
fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::write(path, bytes)
}

/// Make `report` fit in `budget` bytes of JSON: first keep fewer
/// visualizations per slot, then drop the oldest slots.
fn fit_report(mut report: UsageReport, budget: usize) -> UsageReport {
    let size = |r: &UsageReport| serde_json::to_vec(r).map_or(usize::MAX, |v| v.len());
    for keep in [8, 3, 1] {
        if size(&report) <= budget {
            return report;
        }
        for slot in &mut report.slots {
            fold_presets(&mut slot.presets, keep);
        }
    }
    while size(&report) > budget && !report.slots.is_empty() {
        let n = report.slots.len().div_ceil(8);
        report.slots.drain(..n);
    }
    report
}

/// Keep the `keep` largest (the list is sorted), summing the rest as others.
fn fold_presets(list: &mut Vec<sonolux_core::usage::PresetUse>, keep: usize) {
    if list.len() <= keep {
        return;
    }
    let rest: Vec<_> = list.drain(keep..).collect();
    let mut others = sonolux_core::usage::PresetUse { preset: OTHERS.to_owned(), ..Default::default() };
    for p in rest {
        others.cpu_secs += p.cpu_secs;
        others.frames = others.frames.saturating_add(p.frames);
    }
    match list.iter_mut().find(|p| p.preset == OTHERS) {
        Some(o) => {
            o.cpu_secs += others.cpu_secs;
            o.frames = o.frames.saturating_add(others.frames);
        }
        None => list.push(others),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonolux_core::usage::{UsageSlot, MAX_PRESET_ID, SLOT_SECS};
    use std::fs::File;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sonolux-usage-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("state").join("usage.json")
    }

    fn burn(ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        let mut x = 0u64;
        while Instant::now() < until {
            x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1));
        }
    }

    #[test]
    fn process_cpu_time_moves() {
        let a = process_cpu_secs().unwrap();
        burn(30);
        let b = process_cpu_secs().unwrap();
        assert!(b > a, "{a} -> {b}");
    }

    #[test]
    fn frames_are_weighted_by_pixels_in_software_and_by_frames_on_the_gpu() {
        let mut m = UsageMeter::new(None);
        m.frame("bars", 100, 10, true);
        m.frame("bars", 100, 10, true);
        m.frame("edge-glow", 200, 10, true);
        let shares = &m.interval.shares;
        assert_eq!((shares[0].weight, shares[0].frames), (2000.0, 2));
        assert_eq!((shares[1].weight, shares[1].frames), (2000.0, 1));
        assert!(m.interval.software);

        let mut m = UsageMeter::new(None);
        m.frame("bars", 3000, 2000, false);
        m.frame("wave", 10, 10, false);
        assert_eq!(m.interval.shares[0].weight, 1.0);
        assert_eq!(m.interval.shares[1].weight, 1.0);
        // Many presets in one sample: the rest count as one.
        for i in 0..40 {
            m.frame(&format!("p{i}"), 1, 1, false);
        }
        assert_eq!(m.interval.shares.len(), MAX_SHARES + 1);
        assert_eq!(m.interval.shares.last().unwrap().preset, OTHERS);
    }

    #[test]
    fn samples_record_cpu_and_reports_include_them() {
        let mut m = UsageMeter::new(None);
        let start = Instant::now();
        for _ in 0..5 {
            m.frame("bars", 64, 64, true);
        }
        burn(50);
        // Too soon: nothing recorded yet.
        m.tick(start);
        assert!(m.pending.is_empty());
        let report = m.report(true);
        assert!(!report.saved && report.software && report.drawing);
        assert!(report.cpus >= 1);
        let cpu: f64 = report.slots.iter().map(|s| s.cpu_secs).sum();
        assert!(cpu > 0.02, "{cpu}");
        let frames: u64 = report.slots.iter().map(|s| s.frames).sum();
        assert_eq!(frames, 5);
        assert_eq!(report.slots.last().unwrap().presets[0].preset, "bars");
        assert!(report.now_cores.is_some_and(|c| c > 0.0));
    }

    #[test]
    fn flush_merges_with_what_other_processes_saved() {
        let path = temp("merge");
        let mut other = UsageHistory::default();
        let now = unix_now();
        other.record(&Sample { end: now - 3600.0, secs: 60.0, cpu_secs: 7.0, ..Sample::default() });
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, other.to_json()).unwrap();

        let mut m = UsageMeter::new(Some(path.clone()));
        m.frame("bars", 8, 8, true);
        burn(20);
        m.flush();
        assert!(m.pending.is_empty());
        let (saved, _) = UsageHistory::load(&path).unwrap();
        let total: f64 = saved.slots.iter().map(|s| s.cpu_secs).sum();
        assert!(total > 7.0, "{total}");
        assert_eq!(saved.slots.iter().map(|s| s.frames).sum::<u64>(), 1);

        // A second process adds to it rather than replacing it.
        drop(m);
        let mut second = UsageMeter::new(Some(path.clone()));
        second.frame("wave", 8, 8, false);
        second.flush();
        let (again, _) = UsageHistory::load(&path).unwrap();
        assert_eq!(again.slots.iter().map(|s| s.frames).sum::<u64>(), 2);
        assert!(!path.with_extension(format!("json.{}.tmp", std::process::id())).exists());
        drop(second);
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn a_damaged_file_is_kept_aside_and_replaced() {
        let path = temp("damaged");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ not json").unwrap();
        let mut m = UsageMeter::new(Some(path.clone()));
        assert!(m.saved.is_empty());
        m.frame("bars", 8, 8, true);
        m.flush();
        assert!(path.with_extension("json.bad").exists());
        assert_eq!(UsageHistory::load(&path).unwrap().0.slots.iter().map(|s| s.frames).sum::<u64>(), 1);
        drop(m);
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn a_held_lock_postpones_the_write() {
        let path = temp("locked");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lock = File::create(path.with_extension("lock")).unwrap();
        lock.lock().unwrap();
        let mut m = UsageMeter::new(Some(path.clone()));
        m.frame("bars", 8, 8, true);
        m.flush();
        assert!(!m.pending.is_empty(), "kept for later");
        assert!(!path.exists());
        lock.unlock().unwrap();
        m.flush();
        assert!(m.pending.is_empty());
        assert!(path.exists());
        drop(m);
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn an_unwritable_place_is_reported_once_and_never_panics() {
        #[cfg(unix)]
        let path = PathBuf::from("/proc/sonolux-cannot-exist/usage.json");
        // No file can have a name like this.
        #[cfg(windows)]
        let path = PathBuf::from(r"C:\sonolux|cannot|exist\usage.json");
        let mut m = UsageMeter::new(Some(path));
        m.frame("bars", 8, 8, true);
        m.flush();
        m.flush();
        assert!(m.write_failed);
        assert!(!m.pending.is_empty());
    }

    #[test]
    fn reports_fit_the_ipc_limit() {
        let long = |i: usize| format!("{}{i}", "x".repeat(MAX_PRESET_ID - 4));
        let slots: Vec<UsageSlot> = (0..800)
            .map(|k| UsageSlot {
                start: k * SLOT_SECS,
                cpu_secs: 1.234_567_891_234,
                presets: (0..30)
                    .map(|i| sonolux_core::usage::PresetUse {
                        preset: long(i),
                        cpu_secs: 0.1 / (i as f64 + 1.0),
                        frames: 9,
                    })
                    .collect(),
                ..UsageSlot::default()
            })
            .collect();
        let report = fit_report(UsageReport { slots, ..UsageReport::default() }, REPORT_BUDGET);
        assert!(serde_json::to_vec(&report).unwrap().len() <= REPORT_BUDGET);
        assert_eq!(report.slots.last().unwrap().start, 799 * SLOT_SECS, "the newest are kept");
        let total: f64 = report.slots[0].presets.iter().map(|p| p.cpu_secs).sum();
        let want: f64 = (0..30).map(|i| 0.1 / (i as f64 + 1.0)).sum();
        assert!((total - want).abs() < 1e-9, "folding keeps the sum");
    }

    #[test]
    fn switched_off_writes_nothing_and_a_deleted_file_starts_afresh() {
        let path = temp("switch-off");
        let record = |m: &mut UsageMeter| {
            m.frame("bars", 100, 100, true);
            m.last = m.last.map(|l| Mark { at: l.at - Duration::from_secs(20), ..l });
            m.sample(Instant::now());
        };
        let mut m = UsageMeter::new(Some(path.clone()));
        record(&mut m);
        m.flush();
        assert!(path.exists());
        assert!(!m.report(true).slots.is_empty());

        // Deleting the file clears what a running visualizer reports.
        sonolux_core::usage::clear_history(&path).unwrap();
        assert!(m.report(true).slots.iter().all(|s| s.presets.is_empty()), "{:?}", m.report(true));

        // Off: this run is still shown, nothing is written, not even at the end.
        m.set_file(None, true);
        record(&mut m);
        let report = m.report(true);
        assert!(report.switched_off && !report.saved && !report.slots.is_empty());
        m.flush();
        assert!(!path.exists());
        // On again: what was recorded while it was off is not saved.
        m.set_file(Some(path.clone()), false);
        assert!(!m.report(true).switched_off);
        assert!(m.pending.slots.iter().all(|s| s.presets.is_empty()));
        m.set_file(None, true);
        drop(m);
        assert!(!path.exists());
    }
}
