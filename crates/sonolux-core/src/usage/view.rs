//! Usage grouped into local hours and days, for `sonolux usage` and the
//! control panel's Usage page.
//!
//! Time-zone offsets come from a function, so tests can use fixed zones; the
//! programs pass [`local_offset`] (the C library's `localtime_r`, which
//! follows the system's time zone and its daylight saving rules).

use super::{PresetUse, UsageSlot, OTHERS};

/// Which period to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Span {
    /// The last 24 hours, one bucket per local hour.
    #[default]
    Day,
    /// The last 7 days, one bucket per local day.
    Week,
}

impl Span {
    /// Buckets in the span.
    pub fn buckets(self) -> usize {
        match self {
            Self::Day => 24,
            Self::Week => 7,
        }
    }

    /// Length of one bucket, seconds (a local day can be an hour shorter or
    /// longer around a daylight saving change).
    pub fn bucket_secs(self) -> i64 {
        match self {
            Self::Day => 3600,
            Self::Week => 86_400,
        }
    }
}

/// Sums over some slots.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Totals {
    /// CPU time, seconds.
    pub cpu_secs: f64,
    /// Seconds a visualizer was running.
    pub running_secs: f64,
    /// Seconds it was drawing.
    pub drawing_secs: f64,
    /// Seconds drawn with software rendering.
    pub software_secs: f64,
    /// Frames drawn.
    pub frames: u64,
    /// CPU time by visualization, largest first.
    pub presets: Vec<PresetUse>,
}

impl Totals {
    fn add(&mut self, slot: &UsageSlot) {
        self.cpu_secs += slot.cpu_secs;
        self.running_secs += slot.running_secs;
        self.drawing_secs += slot.drawing_secs;
        self.software_secs += slot.software_secs;
        self.frames = self.frames.saturating_add(slot.frames);
        for p in &slot.presets {
            match self.presets.iter_mut().find(|q| q.preset == p.preset) {
                Some(q) => {
                    q.cpu_secs += p.cpu_secs;
                    q.frames = q.frames.saturating_add(p.frames);
                }
                None => self.presets.push(p.clone()),
            }
        }
    }

    fn add_totals(&mut self, other: &Totals) {
        let as_slot = UsageSlot {
            cpu_secs: other.cpu_secs,
            running_secs: other.running_secs,
            drawing_secs: other.drawing_secs,
            software_secs: other.software_secs,
            frames: other.frames,
            presets: other.presets.clone(),
            start: 0,
        };
        self.add(&as_slot);
    }

    fn sort(&mut self) {
        self.presets.sort_by(|a, b| {
            // "Others" last, then by CPU time.
            (a.preset == OTHERS)
                .cmp(&(b.preset == OTHERS))
                .then(b.cpu_secs.total_cmp(&a.cpu_secs))
                .then_with(|| a.preset.cmp(&b.preset))
        });
    }

    /// CPU time spent drawing nothing (waiting for sound, paused): the part
    /// no visualization accounts for.
    pub fn idle_cpu_secs(&self) -> f64 {
        let drawn: f64 = self.presets.iter().map(|p| p.cpu_secs).sum();
        (self.cpu_secs - drawn).max(0.0)
    }

    /// Average CPU use over `secs` of wall time as a share of `cpus` cores,
    /// 0..=1.
    pub fn share_of(&self, secs: f64, cpus: u32) -> f64 {
        if secs <= 0.0 || cpus == 0 {
            return 0.0;
        }
        (self.cpu_secs / secs / f64::from(cpus)).clamp(0.0, 1.0)
    }
}

/// One local hour or day.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bucket {
    /// Start in local time: seconds since 1970-01-01 00:00 local.
    pub local_start: i64,
    /// Wall-clock seconds of the bucket that have passed (less than a full
    /// bucket for the current one).
    pub elapsed_secs: f64,
    /// What was used in it.
    pub totals: Totals,
}

/// The last [`Span::buckets`] local hours or days up to `now` (Unix seconds),
/// oldest first; the last one is the current, partial one. `offset` gives
/// the local time zone's offset from UTC, seconds, at a Unix time.
pub fn buckets(slots: &[UsageSlot], now: i64, span: Span, offset: &dyn Fn(i64) -> i64) -> Vec<Bucket> {
    let size = span.bucket_secs();
    let local_now = now.saturating_add(offset(now));
    let current = local_now.div_euclid(size);
    let n = span.buckets() as i64;
    let first = current - (n - 1);
    let mut out: Vec<Bucket> = (first..=current)
        .map(|k| Bucket {
            local_start: k.saturating_mul(size),
            elapsed_secs: if k == current { (local_now - k * size) as f64 } else { size as f64 },
            totals: Totals::default(),
        })
        .collect();
    for slot in slots {
        let local = slot.start.saturating_add(offset(slot.start));
        let k = local.div_euclid(size);
        if (first..=current).contains(&k) {
            if let Ok(i) = usize::try_from(k - first) {
                out[i].totals.add(slot);
            }
        }
    }
    for b in &mut out {
        b.totals.sort();
    }
    out
}

/// Sums over `buckets`.
pub fn totals(buckets: &[Bucket]) -> Totals {
    let mut sum = Totals::default();
    for b in buckets {
        sum.add_totals(&b.totals);
    }
    sum.sort();
    sum
}

/// Wall-clock seconds `buckets` cover.
pub fn elapsed(buckets: &[Bucket]) -> f64 {
    buckets.iter().map(|b| b.elapsed_secs).sum()
}

/// The local time zone's offset from UTC at Unix time `unix`, seconds
/// (positive east of Greenwich). 0 if Windows cannot tell.
#[cfg(windows)]
pub fn local_offset(unix: i64) -> i64 {
    crate::windows::local_offset(unix).unwrap_or(0)
}

/// The local time zone's offset from UTC at Unix time `unix`, seconds
/// (positive east of Greenwich). 0 if the C library cannot tell.
#[cfg(unix)]
pub fn local_offset(unix: i64) -> i64 {
    // time_t is 64 bits on every platform Sonolux builds for.
    let t = unix as libc::time_t;
    // SAFETY: localtime_r only writes the `tm` we pass; both pointers are
    // valid for the call.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        // `c_long`: the same as i64 on 64-bit targets, not on all.
        #[allow(clippy::useless_conversion)]
        i64::from(tm.tm_gmtoff)
    }
}

/// A local date and time, from seconds since 1970-01-01 00:00 local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    /// Year.
    pub year: i64,
    /// Month, 1..=12.
    pub month: u32,
    /// Day of the month, 1..=31.
    pub day: u32,
    /// Day of the week, 0 = Monday.
    pub weekday: u32,
    /// Hour, 0..=23.
    pub hour: u32,
    /// Minute, 0..=59.
    pub minute: u32,
}

impl Civil {
    /// Split `local` seconds (Howard Hinnant's civil-from-days algorithm).
    pub fn from_local(local: i64) -> Self {
        let days = local.div_euclid(86_400);
        let secs = local.rem_euclid(86_400);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        // 1970-01-01 was a Thursday (3 when Monday is 0).
        let weekday = (days + 3).rem_euclid(7) as u32;
        Self { year, month, day, weekday, hour: (secs / 3600) as u32, minute: (secs % 3600 / 60) as u32 }
    }

    /// Short English name of the weekday ("Mon").
    pub fn weekday_name(&self) -> &'static str {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][self.weekday as usize % 7]
    }

    /// Short English name of the month ("Jan").
    pub fn month_name(&self) -> &'static str {
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
            [(self.month as usize + 11) % 12]
    }
}

/// A duration for people: "2 h 05 min", "12 min", "40 s".
pub fn duration(secs: f64) -> String {
    let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
    let total = secs.round() as u64;
    let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min")
    } else {
        format!("{s} s")
    }
}

/// A share 0..=1 as a percentage for people: "7%", "0.4%", "<0.1%", "0%".
pub fn percent(share: f64) -> String {
    let p = if share.is_finite() { share.max(0.0) * 100.0 } else { 0.0 };
    if p == 0.0 {
        "0%".into()
    } else if p < 0.1 {
        "<0.1%".into()
    } else if p < 10.0 {
        format!("{p:.1}%")
    } else {
        format!("{p:.0}%")
    }
}
