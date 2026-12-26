//! Preset thumbnails: rendered images when available, generated art otherwise.
//!
//! `sonolux render --thumbnails` writes `<id>.jpg` files (user presets may
//! also ship `<id>.png`); the control panel
//! looks for them in the usual data directories. Presets without one get a
//! placeholder painted from the preset's own palette, in a motif that hints
//! at its family (bars for classic, plasma for retro, light blobs and a
//! ribbon for modern). Decoding and painting happen on a background thread.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use sonolux_core::ipc::{PaletteInfo, PresetInfo};
use sonolux_core::palette::Rgb;
use sonolux_core::paths;
use sonolux_core::preset::Category;

/// Placeholder size (16:9).
pub const PLACEHOLDER_SIZE: [usize; 2] = [320, 180];
/// Largest PNG side kept in memory; bigger files are downscaled.
const MAX_SIDE: u32 = 480;

/// Fallback colours when the palette is unknown (the aurora palette).
const FALLBACK_SWATCH: [&str; 6] = ["#020b1a", "#073b4c", "#00a896", "#5cffb0", "#c6ff9e", "#ff7ad9"];

struct Job {
    id: String,
    category: Category,
    swatch: Vec<[f32; 3]>,
}

struct Done {
    id: String,
    image: ColorImage,
    placeholder: bool,
}

/// Thumbnail textures by preset id.
pub struct Thumbnails {
    textures: HashMap<String, (TextureHandle, bool)>,
    pending: HashSet<String>,
    jobs: Option<Sender<Job>>,
    done: Receiver<Done>,
}

impl std::fmt::Debug for Thumbnails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbnails").field("loaded", &self.textures.len()).finish_non_exhaustive()
    }
}

impl Thumbnails {
    /// Start the loader thread.
    pub fn new(ctx: &egui::Context) -> Self {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (done_tx, done_rx) = mpsc::channel();
        let ctx = ctx.clone();
        let dirs = thumbnail_dirs();
        let spawned = std::thread::Builder::new().name("sonolux-thumbs".into()).spawn(move || {
            for job in job_rx {
                let (image, placeholder) = match load_thumbnail(&dirs, &job.id) {
                    Some(img) => (img, false),
                    None => (placeholder(&job.id, job.category, &job.swatch), true),
                };
                if done_tx.send(Done { id: job.id, image, placeholder }).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        let jobs = match spawned {
            Ok(_) => Some(job_tx),
            Err(e) => {
                tracing::error!("cannot start the thumbnail thread: {e}");
                None
            }
        };
        Self { textures: HashMap::new(), pending: HashSet::new(), jobs, done: done_rx }
    }

    /// Upload finished images. Call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(done) = self.done.try_recv() {
            self.pending.remove(&done.id);
            let tex = ctx.load_texture(format!("thumb-{}", done.id), done.image, TextureOptions::LINEAR);
            self.textures.insert(done.id, (tex, done.placeholder));
        }
    }

    /// The texture for `preset`, queueing it if needed.
    pub fn get(&mut self, preset: &PresetInfo, palettes: &[PaletteInfo]) -> Option<&TextureHandle> {
        if !self.textures.contains_key(&preset.id) && !self.pending.contains(&preset.id) {
            if let Some(jobs) = &self.jobs {
                let job = Job {
                    id: preset.id.clone(),
                    category: preset.category,
                    swatch: swatch_for(preset, palettes),
                };
                if jobs.send(job).is_ok() {
                    self.pending.insert(preset.id.clone());
                }
            }
        }
        self.textures.get(&preset.id).map(|(t, _)| t)
    }

    /// Forget generated placeholders (e.g. palettes arrived), keeping real thumbnails.
    pub fn invalidate_placeholders(&mut self) {
        self.textures.retain(|_, (_, placeholder)| !*placeholder);
    }
}

/// Colours for a preset's placeholder: its palette's swatch, or a stable pick.
fn swatch_for(preset: &PresetInfo, palettes: &[PaletteInfo]) -> Vec<[f32; 3]> {
    let palette =
        preset.palette.as_deref().and_then(|id| palettes.iter().find(|p| p.id == id)).or_else(|| {
            (!palettes.is_empty()).then(|| &palettes[hash(&preset.id) as usize % palettes.len()])
        });
    let parse = |hexes: &mut dyn Iterator<Item = &str>| -> Vec<[f32; 3]> {
        hexes.filter_map(|h| Rgb::from_hex(h).map(|c| c.0)).collect()
    };
    let colors = palette.map(|p| parse(&mut p.swatch.iter().map(String::as_str))).unwrap_or_default();
    if colors.len() >= 2 {
        colors
    } else {
        parse(&mut FALLBACK_SWATCH.iter().copied())
    }
}

/// Directories that may hold `<id>.png` thumbnails, most specific first.
pub fn thumbnail_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("SONOLUX_THUMBNAILS") {
        dirs.push(PathBuf::from(d));
    }
    dirs.push(paths::cache_dir().join("thumbnails"));
    dirs.push(paths::data_dir().join("thumbnails"));
    // The Windows download has them next to the program.
    #[cfg(windows)]
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("thumbnails"))) {
        dirs.push(dir);
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(
        data_dirs.split(':').filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("sonolux/thumbnails")),
    );
    if let Some(prefix) = std::env::current_exe().ok().and_then(|e| e.parent()?.parent().map(PathBuf::from)) {
        dirs.push(prefix.join("share/sonolux/thumbnails"));
    }
    // Running from a source checkout: use the repository's thumbnails.
    #[cfg(debug_assertions)]
    dirs.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/thumbnails")));
    dirs
}

fn load_thumbnail(dirs: &[PathBuf], id: &str) -> Option<ColorImage> {
    // Ids are validated by the daemon, but never let one escape the directory.
    if id.contains(['/', '\\']) || id.starts_with('.') {
        return None;
    }
    // `sonolux render --thumbnails` writes JPEG; user presets may ship PNG.
    let path = dirs
        .iter()
        .flat_map(|d| ["jpg", "png"].map(|ext| d.join(format!("{id}.{ext}"))))
        .find(|p| p.is_file())?;
    let img = match image::open(&path) {
        Ok(img) => img,
        Err(e) => {
            tracing::warn!("thumbnail {}: {e}", path.display());
            return None;
        }
    };
    let img = if img.width() > MAX_SIDE || img.height() > MAX_SIDE {
        img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

/// FNV-1a: a stable seed from a preset id.
fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// A tiny deterministic random generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next()
    }
}

/// Sample a swatch as a gradient, `t` in 0..1.
fn sample(swatch: &[[f32; 3]], t: f32) -> [f32; 3] {
    let n = swatch.len();
    if n == 1 {
        return swatch[0];
    }
    let x = t.clamp(0.0, 1.0) * (n - 1) as f32;
    let i = (x.floor() as usize).min(n - 2);
    let f = x - i as f32;
    let (a, b) = (swatch[i], swatch[i + 1]);
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Paint a placeholder thumbnail for a preset.
pub fn placeholder(id: &str, category: Category, swatch: &[[f32; 3]]) -> ColorImage {
    let [w, h] = PLACEHOLDER_SIZE;
    let mut rng = Rng(hash(id) | 1);
    // Use the bright part of the palette for light; the darkest colour, pushed
    // toward night blue, for the background.
    let darkest = swatch.iter().copied().fold([1.0f32; 3], |m, c| if luma(c) < luma(m) { c } else { m });
    let base = [darkest[0] * 0.5 + 0.02, darkest[1] * 0.5 + 0.025, darkest[2] * 0.5 + 0.06];
    let bright = |t: f32| sample(swatch, 0.35 + 0.65 * t);
    let mut px = vec![[0.0f32; 3]; w * h];

    match category {
        Category::Classic => {
            let bars = 28;
            let phase = [rng.range(0.0, 6.3), rng.range(0.0, 6.3), rng.range(0.0, 6.3)];
            let heights: Vec<f32> = (0..bars)
                .map(|i| {
                    let x = i as f32 / bars as f32;
                    let s = 0.55 * (x * 5.0 + phase[0]).sin()
                        + 0.3 * (x * 13.0 + phase[1]).sin()
                        + 0.2 * (x * 29.0 + phase[2]).sin();
                    (0.62 - 0.35 * x + 0.22 * s).clamp(0.08, 0.92)
                })
                .collect();
            let baseline = h as f32 * 0.78;
            for y in 0..h {
                for x in 0..w {
                    let fx = x as f32 / w as f32;
                    let fy = y as f32;
                    let mut c = [base[0], base[1], base[2] + 0.03 * (1.0 - fy / h as f32)];
                    let slot = fx * bars as f32;
                    let i = (slot as usize).min(bars - 1);
                    let inside = (slot - i as f32 - 0.5).abs() < 0.34;
                    let top = baseline - heights[i] * baseline * 0.95;
                    let col = bright(fx);
                    if inside && fy <= baseline && fy >= top {
                        let k = 0.75 + 0.25 * (1.0 - (fy - top) / (baseline - top).max(1.0));
                        c = [col[0] * k, col[1] * k, col[2] * k];
                    } else if inside && fy > baseline + 2.0 {
                        // A faint reflection below the baseline.
                        let d = (fy - baseline) / (h as f32 - baseline);
                        let k = 0.22 * (1.0 - d);
                        c = [c[0] + col[0] * k, c[1] + col[1] * k, c[2] + col[2] * k];
                    } else if fy < top {
                        // Light spilling above each bar.
                        let k = 0.28 * (-(top - fy) / 16.0).exp() * (1.0 - (slot - i as f32 - 0.5).abs());
                        c = [c[0] + col[0] * k, c[1] + col[1] * k, c[2] + col[2] * k];
                    }
                    px[y * w + x] = c;
                }
            }
        }
        Category::Retro => {
            // A media-player-era warp tunnel: spiral bands in log-polar space,
            // dark at the vanishing point, with faint scanlines.
            let (cx, cy) = (rng.range(0.35, 0.65) * w as f32, rng.range(0.4, 0.6) * h as f32);
            let arms = rng.range(3.0, 6.0).round();
            let rings = rng.range(2.5, 4.5);
            let phase = rng.range(0.0, 1.0);
            let hue_shift = rng.range(0.0, 0.3);
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = (x as f32 - cx, y as f32 - cy);
                    let r = (dx * dx + dy * dy).sqrt() / h as f32;
                    let a = dy.atan2(dx) / std::f32::consts::TAU;
                    let depth = 0.32 / (r + 0.04);
                    let v = depth * rings * 0.25 + a * arms + phase;
                    let band = 0.5 + 0.5 * (v * std::f32::consts::TAU).sin();
                    let t = (0.2 + hue_shift + 0.55 * band + 0.1 * (depth * 0.3).sin()).clamp(0.0, 1.0);
                    let c = sample(swatch, t);
                    let fog = (r * 3.2).clamp(0.0, 1.0);
                    let k = fog * (0.25 + 0.75 * band);
                    let scan = if y % 3 == 0 { 0.88 } else { 1.0 };
                    px[y * w + x] = [c[0] * k * scan, c[1] * k * scan, c[2] * k * scan];
                }
            }
        }
        Category::Modern => {
            let blobs: Vec<(f32, f32, f32, [f32; 3])> = (0..4)
                .map(|i| {
                    (
                        rng.range(0.1, 0.9) * w as f32,
                        rng.range(0.15, 0.85) * h as f32,
                        rng.range(45.0, 95.0),
                        bright(i as f32 / 3.0),
                    )
                })
                .collect();
            let amp = rng.range(18.0, 34.0);
            let (k1, k2, ph) = (rng.range(0.018, 0.03), rng.range(0.04, 0.07), rng.range(0.0, 6.3));
            for y in 0..h {
                for x in 0..w {
                    let (fx, fy) = (x as f32, y as f32);
                    let mut c = base;
                    for (bx, by, r, col) in &blobs {
                        let d2 = ((fx - bx).powi(2) + (fy - by).powi(2)) / (r * r);
                        let k = 0.55 * (-d2 * 1.6).exp();
                        c = [c[0] + col[0] * k, c[1] + col[1] * k, c[2] + col[2] * k];
                    }
                    // A ribbon of light whose swing grows to the right.
                    let swing = amp * (0.3 + 0.7 * fx / w as f32);
                    let ry = h as f32 * 0.5 + swing * ((fx * k1 + ph).sin() * 0.8 + (fx * k2).sin() * 0.2);
                    let d = (fy - ry).abs();
                    let core = (-d * d / 3.0).exp();
                    let halo = (-d / 14.0).exp() * 0.35;
                    let col = bright(fx / w as f32);
                    c = [
                        c[0] + col[0] * halo + core * (0.6 + 0.4 * col[0]),
                        c[1] + col[1] * halo + core * (0.6 + 0.4 * col[1]),
                        c[2] + col[2] * halo + core * (0.6 + 0.4 * col[2]),
                    ];
                    px[y * w + x] = c;
                }
            }
        }
    }

    // Soft vignette, then tone-map so additive light never clips harshly.
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / w as f32 - 0.5, y as f32 / h as f32 - 0.5);
            let vig = 1.0 - 0.55 * (u * u + v * v);
            for ch in px[y * w + x] {
                let c = ch * vig;
                let mapped = c / (1.0 + 0.35 * c);
                rgba.push((mapped.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            rgba.push(255);
        }
    }
    ColorImage::from_rgba_unmultiplied([w, h], &rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swatch() -> Vec<[f32; 3]> {
        FALLBACK_SWATCH.iter().filter_map(|h| Rgb::from_hex(h).map(|c| c.0)).collect()
    }

    #[test]
    fn placeholders_are_deterministic_and_distinct() {
        for cat in [Category::Classic, Category::Retro, Category::Modern] {
            let a = placeholder("aurora", cat, &swatch());
            let b = placeholder("aurora", cat, &swatch());
            let c = placeholder("bars", cat, &swatch());
            assert_eq!(a.size, PLACEHOLDER_SIZE);
            assert_eq!(a.pixels, b.pixels);
            assert_ne!(a.pixels, c.pixels, "{cat:?}");
            // Not a flat image: some light, some dark.
            let lum: Vec<u32> =
                a.pixels.iter().map(|p| u32::from(p.r()) + u32::from(p.g()) + u32::from(p.b())).collect();
            let (min, max) = (lum.iter().min().unwrap(), lum.iter().max().unwrap());
            assert!(max - min > 150, "{cat:?}: too flat ({min}..{max})");
        }
    }

    #[test]
    fn swatch_falls_back_when_palette_is_unknown() {
        let preset = PresetInfo {
            id: "x".into(),
            name: "X".into(),
            description: String::new(),
            author: String::new(),
            category: Category::Modern,
            tags: vec![],
            transparent: true,
            cost: sonolux_core::preset::Cost::Low,
            params: vec![],
            origin: "builtin".into(),
            palette: Some("missing".into()),
            curated: false,
        };
        assert_eq!(swatch_for(&preset, &[]).len(), FALLBACK_SWATCH.len());
        let pal = PaletteInfo {
            id: "p".into(),
            name: "P".into(),
            swatch: vec!["#000000".into(), "#ffffff".into()],
        };
        assert_eq!(swatch_for(&preset, &[pal]).len(), 2);
    }

    #[test]
    fn hostile_ids_never_load_files() {
        assert!(load_thumbnail(&[PathBuf::from("/")], "../etc/passwd").is_none());
        assert!(load_thumbnail(&[PathBuf::from("/")], ".hidden").is_none());
    }
}
