//! `sonolux render`: deterministic offline rendering.
//!
//! Audio is decoded up front and fed to the analyzer at a fixed time step
//! (one analysis per output frame), and the renderer uses a fixed seed, so the
//! same command always produces the same pictures. Before the first saved
//! frame the analyzer gets a few seconds of pre-roll (so gain control and
//! tempo have settled) and the renderer a warm-up (so trails and simulations
//! look like they would live).

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use sonolux_audio::{Analyzer, SyntheticSong};
use sonolux_core::config::{Config, GpuMode};
use sonolux_core::palette::PaletteChoice;
use sonolux_core::preset::PresetLibrary;
use sonolux_render::{FrameInfo, OfflineRenderer, RenderSettings, RgbaImage, Transition};

use super::{config_path, find_in_path, pretty_path, ExitError, EXIT_NO_GRAPHICS};
use crate::app::restart::{self, Handoff};
use crate::cli::{GlobalArgs, RenderArgs};
use crate::graphics::{self, Boot, GraphicsState};

/// Analyzer pre-roll before the first rendered frame.
const PREROLL_SECS: f64 = 3.0;
/// Default length of videos and frame sequences.
const DEFAULT_DURATION: f64 = 10.0;
/// Thumbnail size (16:9).
const THUMB_SIZE: (u32, u32) = (384, 216);
/// Length of the synthetic song used without `--audio` (one 32-bar cycle).
const SYNTH_SECS: f64 = 64.0;
/// A lively moment of the synthetic song (the drop).
const SYNTH_HIGHLIGHT: f64 = 44.0;
/// Fixed seed: renders are reproducible.
const SEED: u64 = 0x50_4e_4f_4c_55_58;

/// Decoded audio, interleaved.
struct Pcm {
    rate: u32,
    channels: u16,
    samples: Vec<f32>,
    /// File name for metadata (no directories: renders may be shared).
    label: String,
}

impl Pcm {
    fn load(path: Option<&Path>) -> Result<Self> {
        match path {
            Some(p) => {
                // The error already names the file and the cause (once).
                let audio = sonolux_audio::decode_file(p).map_err(|e| anyhow!("{e}"))?;
                Ok(Self {
                    rate: audio.sample_rate,
                    channels: audio.channels,
                    samples: audio.samples,
                    label: p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                })
            }
            None => {
                let rate = 48_000;
                let mut song = SyntheticSong::new(rate);
                let mut samples = vec![0.0; (SYNTH_SECS * f64::from(rate)) as usize * 2];
                song.fill(&mut samples);
                Ok(Self { rate, channels: 2, samples, label: "synthetic test song".into() })
            }
        }
    }

    fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }

    fn duration(&self) -> f64 {
        self.frames() as f64 / f64::from(self.rate)
    }

    /// Frame index at time `t`, clamped to the audio.
    fn index(&self, t: f64) -> usize {
        ((t.max(0.0) * f64::from(self.rate)) as usize).min(self.frames())
    }

    /// Interleaved samples between two frame indices.
    fn slice(&self, from: usize, to: usize) -> &[f32] {
        let ch = usize::from(self.channels);
        &self.samples[from * ch..to.max(from) * ch]
    }
}

/// What kind of output `--out` names.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    /// Numbered PNG frames in a directory.
    Frames(PathBuf),
    /// One PNG.
    Png(PathBuf),
    /// A video through ffmpeg.
    Video(PathBuf, VideoFormat),
    /// One PNG per `--times` entry in a directory.
    Stills(PathBuf),
    /// `<dir>/<id>.png` thumbnails.
    Thumbnail(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VideoFormat {
    Mp4,
    Webm,
    Gif,
}

fn video_format(path: &Path) -> Option<VideoFormat> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" | "mov" | "mkv" => Some(VideoFormat::Mp4),
        "webm" => Some(VideoFormat::Webm),
        "gif" => Some(VideoFormat::Gif),
        _ => None,
    }
}

fn is_dir_like(path: &Path) -> bool {
    path.is_dir() || path.as_os_str().to_string_lossy().ends_with('/') || path.extension().is_none()
}

/// Where preset `id` goes, given the user's `--out` and whether several presets render.
fn target_for(out: &Path, id: &str, many: bool, stills: bool) -> Result<Target> {
    let text = out.to_string_lossy();
    let out: PathBuf =
        if text.contains("{preset}") { PathBuf::from(text.replace("{preset}", id)) } else { out.into() };
    let templated = text.contains("{preset}");
    if stills || is_dir_like(&out) {
        if out.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
            bail!("--times needs a directory for --out, not {}", out.display());
        }
        let dir = if many && !templated { out.join(id) } else { out };
        return Ok(if stills { Target::Stills(dir) } else { Target::Frames(dir) });
    }
    let file = if many && !templated {
        let stem = out.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let ext = out.extension().map_or_else(String::new, |e| e.to_string_lossy().into_owned());
        out.with_file_name(format!("{stem}-{id}.{ext}"))
    } else {
        out
    };
    if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        return Ok(Target::Png(file));
    }
    match video_format(&file) {
        Some(f) => Ok(Target::Video(file, f)),
        None => {
            bail!("don't know how to write {}: use a directory, a .png, or a .mp4/.webm/.gif", file.display())
        }
    }
}

/// Per-preset metadata written next to frames (read by tools/review_sheet.py).
#[derive(Debug, Serialize)]
struct RenderMeta {
    id: String,
    name: String,
    category: String,
    transparent: bool,
    cost: String,
    size: [u32; 2],
    fps: u32,
    audio: String,
    frames: Vec<FrameMeta>,
}

#[derive(Debug, Serialize)]
struct FrameMeta {
    file: String,
    time: f64,
}

/// Shared state for one `sonolux render` invocation.
struct Job<'a> {
    args: &'a RenderArgs,
    pcm: Pcm,
    config: Config,
    library: Arc<PresetLibrary>,
    renderer: OfflineRenderer,
    image: RgbaImage,
    size: (u32, u32),
    progress: bool,
}

impl Job<'_> {
    /// Render `count` frames starting at `start`, after pre-roll and warm-up,
    /// calling `sink` for each saved frame with its index and time.
    fn segment(
        &mut self,
        id: &str,
        start: f64,
        count: usize,
        mut sink: impl FnMut(usize, f64, &RgbaImage) -> Result<()>,
    ) -> Result<()> {
        let fps = f64::from(self.args.fps);
        let dt = 1.0 / fps;
        let render_from = (start - warmup_secs(self.args)).max(0.0);
        let analyze_from = (render_from - PREROLL_SECS).max(0.0);
        let n_pre = ((render_from - analyze_from) * fps).floor() as usize;
        let first_saved = ((start - analyze_from) * fps).round() as usize;
        let total = first_saved + count;

        self.renderer.renderer().set_preset(id, Transition::Cut).map_err(|e| anyhow!("{e}"))?;
        for (name, value) in &self.args.params {
            self.renderer
                .renderer()
                .set_param(name, value.clone())
                .map_err(|e| anyhow!("--param {name}: {e}"))?;
        }
        let mut analyzer = Analyzer::new(&self.config.analysis, self.pcm.rate);
        let mut cursor = self.pcm.index(analyze_from);
        // Over a picture, presets leave their own backdrop out.
        let transparent = self.args.transparent || self.args.background_image.is_some();
        let started = Instant::now();
        // Frame k shows the music up to its own time t, as a live frame
        // drawn at t would, so the picture never runs ahead of the sound.
        for k in 0..total {
            let t = analyze_from + k as f64 * dt;
            let next = self.pcm.index(t);
            analyzer.push_interleaved(self.pcm.slice(cursor, next), self.pcm.channels);
            cursor = next;
            let frame = analyzer.update(dt as f32);
            if k < n_pre {
                continue;
            }
            let info = FrameInfo {
                time: t,
                delta: dt as f32,
                width: self.size.0,
                height: self.size.1,
                opacity: 1.0,
                transparent,
                backdrop: self.args.backdrop,
                background_opacity: 1.0,
            };
            self.renderer.render_frame_into(frame, &info, &mut self.image).map_err(|e| anyhow!("{e}"))?;
            if k >= first_saved {
                let i = k - first_saved;
                sink(i, t, &self.image)?;
                if self.progress && count > 1 {
                    let fps_now = (i + 1) as f64 / started.elapsed().as_secs_f64().max(1e-3);
                    eprint!("\r  {id}: frame {}/{count} ({fps_now:.1} fps)   ", i + 1);
                }
            }
        }
        if self.progress && count > 1 {
            eprint!("\r\x1b[2K");
        }
        Ok(())
    }

    fn meta(&self, id: &str, frames: Vec<FrameMeta>) -> RenderMeta {
        let preset = self.library.get(id);
        let m = preset.map(|p| &p.manifest);
        RenderMeta {
            id: id.to_owned(),
            name: m.map_or_else(|| id.to_owned(), |m| m.name.clone()),
            category: m.map_or_else(String::new, |m| m.category.to_string()),
            transparent: m.is_some_and(|m| m.transparent),
            cost: m.map_or_else(String::new, |m| format!("{:?}", m.cost).to_lowercase()),
            size: [self.size.0, self.size.1],
            fps: self.args.fps,
            audio: self.pcm.label.clone(),
            frames,
        }
    }

    fn write_meta(&self, dir: &Path, meta: &RenderMeta) -> Result<()> {
        let path = dir.join("render.json");
        std::fs::write(&path, serde_json::to_string_pretty(meta)?)
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// Render preset `id` to `target`. Returns the paths written.
    fn render(&mut self, id: &str, target: &Target, start: f64, duration: f64) -> Result<PathBuf> {
        match target {
            Target::Png(path) => {
                ensure_parent(path)?;
                self.segment(id, start, 1, |_, _, img| save_png(img, path))?;
                Ok(path.clone())
            }
            Target::Thumbnail(path) => {
                ensure_parent(path)?;
                self.segment(id, start, 1, |_, _, img| save_jpeg(img, path))?;
                Ok(path.clone())
            }
            Target::Frames(dir) => {
                std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
                let count = frame_count(duration, self.args.fps);
                let mut frames = Vec::with_capacity(count);
                self.segment(id, start, count, |i, t, img| {
                    let file = format!("frame-{i:05}.png");
                    frames.push(FrameMeta { file: file.clone(), time: round_ms(t) });
                    save_png(img, &dir.join(file))
                })?;
                self.write_meta(dir, &self.meta(id, frames))?;
                Ok(dir.clone())
            }
            Target::Stills(dir) => {
                std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
                let mut frames = Vec::new();
                for &t in &self.args.times {
                    let file = format!("t{t:06.2}.png");
                    let path = dir.join(&file);
                    self.segment(id, t, 1, |_, _, img| save_png(img, &path))?;
                    frames.push(FrameMeta { file, time: t });
                }
                self.write_meta(dir, &self.meta(id, frames))?;
                Ok(dir.clone())
            }
            Target::Video(path, format) => {
                ensure_parent(path)?;
                let count = frame_count(duration, self.args.fps);
                let audio =
                    if *format == VideoFormat::Gif { None } else { Some(self.audio_clip(start, duration)?) };
                let mut ff = Ffmpeg::spawn(
                    path,
                    *format,
                    self.size,
                    self.args.fps,
                    self.args.transparent,
                    audio.as_ref().map(|a| a.path()),
                )?;
                let straight = ff.alpha;
                let result = self.segment(id, start, count, |_, _, img| {
                    if straight {
                        ff.write(&img.unpremultiplied().data)
                    } else {
                        ff.write(&img.data)
                    }
                });
                let finished = ff.finish();
                result?;
                finished?;
                Ok(path.clone())
            }
        }
    }

    /// The audio of `[start, start + duration)` as a temporary WAV for muxing.
    fn audio_clip(&self, start: f64, duration: f64) -> Result<TempFile> {
        let from = self.pcm.index(start);
        let to = self.pcm.index(start + duration);
        // A fresh name, created exclusively (never following a planted
        // symlink in the shared temporary directory).
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path =
            std::env::temp_dir().join(format!("sonolux-render-{}-{from}-{nanos}.wav", std::process::id()));
        write_wav(&path, self.pcm.rate, self.pcm.channels, self.pcm.slice(from, to))?;
        Ok(TempFile(path))
    }
}

fn round_ms(t: f64) -> f64 {
    (t * 1000.0).round() / 1000.0
}

fn frame_count(duration: f64, fps: u32) -> usize {
    ((duration * f64::from(fps)).round() as usize).max(1)
}

fn ensure_parent(path: &Path) -> Result<()> {
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display())),
        None => Ok(()),
    }
}

fn save_png(img: &RgbaImage, path: &Path) -> Result<()> {
    img.save_png(path).map_err(|e| anyhow!("{e}"))
}

/// JPEG quality of gallery thumbnails: no visible banding in gradients, ~20 KB.
const THUMB_JPEG_QUALITY: u8 = 88;

/// Save a thumbnail as a 24-bit JPEG. Thumbnails are opaque; the renderer's
/// premultiplied colour is exactly the image composited over black.
fn save_jpeg(img: &RgbaImage, path: &Path) -> Result<()> {
    let rgb: Vec<u8> = img.data.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let file = std::fs::File::create(path).with_context(|| format!("cannot write {}", path.display()))?;
    let mut out = std::io::BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, THUMB_JPEG_QUALITY)
        .encode(&rgb, img.width, img.height, image::ExtendedColorType::Rgb8)
        .with_context(|| format!("cannot encode {}", path.display()))?;
    out.flush().with_context(|| format!("cannot write {}", path.display()))
}

/// A file deleted on drop.
struct TempFile(PathBuf);

impl TempFile {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Write 16-bit PCM WAV.
fn write_wav(path: &Path, rate: u32, channels: u16, samples: &[f32]) -> Result<()> {
    let data_len = u32::try_from(samples.len() * 2).context("audio clip too long")?;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32_767.0).round() as i16).to_le_bytes());
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(&out).with_context(|| format!("cannot write {}", path.display()))
}

/// An ffmpeg process reading raw RGBA frames on stdin.
struct Ffmpeg {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Send straight (not premultiplied) alpha: the output keeps transparency.
    alpha: bool,
    path: PathBuf,
}

impl Ffmpeg {
    fn spawn(
        path: &Path,
        format: VideoFormat,
        (w, h): (u32, u32),
        fps: u32,
        transparent: bool,
        audio: Option<&Path>,
    ) -> Result<Self> {
        let ffmpeg = find_in_path("ffmpeg")
            .ok_or_else(|| anyhow!("video output needs ffmpeg; install it (e.g. `sudo apt install ffmpeg`) or write PNG frames to a directory"))?;
        // Premultiplied colour with the alpha dropped is exactly "over black";
        // only WebM (VP9) keeps an alpha channel.
        let alpha = transparent && format == VideoFormat::Webm;
        let mut cmd = Command::new(ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba"]).args([
            "-s",
            &format!("{w}x{h}"),
            "-r",
            &fps.to_string(),
            "-i",
            "-",
        ]);
        if let Some(a) = audio {
            cmd.arg("-i").arg(a).args(["-map", "0:v", "-map", "1:a", "-shortest"]);
        }
        match format {
            VideoFormat::Mp4 => {
                cmd.args(["-c:v", "libx264", "-preset", "medium", "-crf", "18", "-pix_fmt", "yuv420p"]);
                cmd.args(["-movflags", "+faststart", "-c:a", "aac", "-b:a", "192k"]);
            }
            VideoFormat::Webm => {
                let pix = if alpha { "yuva420p" } else { "yuv420p" };
                cmd.args(["-c:v", "libvpx-vp9", "-crf", "30", "-b:v", "0", "-row-mt", "1", "-pix_fmt", pix]);
                cmd.args(["-c:a", "libopus", "-b:a", "128k"]);
            }
            VideoFormat::Gif => {
                cmd.args([
                    "-vf",
                    "split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=sierra2_4a",
                ]);
                cmd.args(["-loop", "0"]);
            }
        }
        // `file:` keeps ffmpeg from reading a name starting with `-` as an
        // option or `proto:...` as a protocol.
        let mut target = std::ffi::OsString::from("file:");
        target.push(path.as_os_str());
        cmd.arg(target).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().context("cannot start ffmpeg")?;
        let stdin = child.stdin.take();
        Ok(Self { child, stdin, alpha, path: path.to_owned() })
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| anyhow!("ffmpeg input closed"))?;
        stdin.write_all(data).map_err(|e| anyhow!("ffmpeg stopped reading frames ({e})"))
    }

    fn finish(mut self) -> Result<()> {
        drop(self.stdin.take());
        let out = self.child.wait_with_output().context("ffmpeg did not finish")?;
        if out.status.success() {
            Ok(())
        } else {
            Err(anyhow!(
                "ffmpeg failed to write {} ({}): {}",
                self.path.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

/// The headless renderer, on the CPU when asked to (never on a GPU then),
/// and falling back to the CPU when the GPU cannot render (by running this
/// command again in software mode).
fn headless_renderer(
    size: (u32, u32),
    library: Arc<PresetLibrary>,
    settings: RenderSettings,
    boot: &Boot,
) -> Result<OfflineRenderer> {
    let active = boot.state.active;
    let failure = match OfflineRenderer::new(size.0, size.1, library, settings) {
        Ok(renderer) => {
            let (name, _) = renderer.renderer_info().unwrap_or_default();
            if active == GpuMode::Software && !graphics::renderer_is_software(&name, active) {
                format!("software rendering was asked for, but the driver offers only {name:?}")
            } else if active == GpuMode::Auto && graphics::debug::gpu_failing() {
                "simulated GPU failure (SONOLUX_DEBUG_GPU)".to_owned()
            } else {
                tracing::debug!("rendering with {name}");
                return Ok(renderer);
            }
        }
        Err(e) => format!("cannot create a headless OpenGL context: {e}"),
    };
    if active == GpuMode::Auto {
        eprintln!("sonolux: the GPU cannot render ({failure}); rendering on the CPU instead");
        let graphics = GraphicsState {
            active: GpuMode::Software,
            gpu_problem: Some(failure),
            ..GraphicsState::default()
        };
        return Err(restart::exec(&Handoff { graphics, instances: None, stopped_by_user: Vec::new() }, None));
    }
    Err(ExitError::new(EXIT_NO_GRAPHICS, failure).into())
}

/// Warm-up before a still frame when `--warmup` is not given. Thumbnails get
/// longer: many presets build up over a few bars (trails, histories, slow
/// envelopes), and a thumbnail should show them as they look while music plays.
const THUMBNAIL_WARMUP_SECS: f64 = 4.5;
/// Warm-up for other stills and clips when `--warmup` is not given.
const DEFAULT_WARMUP_SECS: f64 = 1.5;

/// Seconds rendered before each still frame: `--warmup` if given (negative or
/// NaN counts as none), otherwise a default that depends on the mode.
fn warmup_secs(args: &RenderArgs) -> f64 {
    let default = if args.thumbnails.is_some() { THUMBNAIL_WARMUP_SECS } else { DEFAULT_WARMUP_SECS };
    args.warmup.unwrap_or(default).max(0.0)
}

/// Run `sonolux render`.
pub fn run(global: &GlobalArgs, args: &RenderArgs, boot: &Boot) -> Result<()> {
    let config = Config::load(&config_path(global))?;
    let library = Arc::new(PresetLibrary::load(&crate::app::user_preset_dirs()));
    for e in library.errors() {
        tracing::warn!("preset error: {e}");
    }
    let thumbnails = args
        .thumbnails
        .as_ref()
        .map(|dir| dir.clone().unwrap_or_else(|| sonolux_core::paths::cache_dir().join("thumbnails")));
    let ids: Vec<String> = if args.all || (thumbnails.is_some() && args.preset.is_empty()) {
        library.ids().map(str::to_owned).collect()
    } else {
        args.preset.clone()
    };
    if ids.is_empty() {
        bail!("choose what to render: --preset ID, --all or --thumbnails");
    }
    for id in &ids {
        if library.get(id).is_none() {
            bail!("unknown preset {id:?}; see `sonolux list presets`");
        }
    }
    let size = if thumbnails.is_some() { THUMB_SIZE } else { args.size };
    // Check everything that can be checked before the (slow) audio decode
    // and GL set-up: output paths, palette.
    let many = ids.len() > 1;
    let targets: Vec<(String, Target)> = ids
        .iter()
        .map(|id| {
            let target = match (&thumbnails, &args.out) {
                (Some(dir), _) => Ok(Target::Thumbnail(dir.join(format!("{id}.jpg")))),
                (None, Some(out)) => target_for(out, id, many, !args.times.is_empty()),
                (None, None) => Err(anyhow!("--out is required")),
            };
            target.map(|t| (id.clone(), t))
        })
        .collect::<Result<_>>()?;
    let even = |v: u32| v & !1;
    let size = match targets.first().map(|(_, t)| t) {
        Some(Target::Video(_, VideoFormat::Mp4 | VideoFormat::Webm))
            if size.0 % 2 == 1 || size.1 % 2 == 1 =>
        {
            tracing::warn!("video size rounded down to even numbers");
            (even(size.0), even(size.1))
        }
        _ => size,
    };

    let mut settings = RenderSettings::from_config(&config);
    settings.seed = Some(SEED);
    if let Some(p) = &args.palette {
        let choice = p.parse::<PaletteChoice>().map_err(|e| anyhow!("--palette: {e}"))?;
        choice.check(&library).map_err(|e| anyhow!("--palette: {e}"))?;
        let accent = match choice {
            PaletteChoice::Accent => crate::accent::read_with_timeout().map(|(rgb, _)| rgb),
            _ => None,
        };
        settings.palette = crate::app::palette_selector(p, accent);
    }

    let pcm = Pcm::load(args.audio.as_deref())?;
    let duration = args.duration.unwrap_or(DEFAULT_DURATION).max(1.0 / f64::from(args.fps));
    let default_start = match (&thumbnails, &args.audio) {
        (Some(_), None) => SYNTH_HIGHLIGHT,
        (Some(_), Some(_)) => (pcm.duration() * 0.66).min((pcm.duration() - 1.0).max(0.0)),
        _ => 0.0,
    };
    // Thumbnails use each preset's own moment (`thumbnail_time`) when it has one.
    let start_for = |id: &str| -> f64 {
        args.start.unwrap_or_else(|| {
            thumbnails
                .as_ref()
                .and_then(|_| library.get(id)?.manifest.thumbnail_time)
                .map_or(default_start, |t| f64::from(t).min((pcm.duration() - 1.0).max(0.0)))
        })
    };
    if let Some(start) = args.start.filter(|s| *s > pcm.duration()) {
        bail!("--start {start} is past the end of the audio ({:.1} s)", pcm.duration());
    }
    let starts: Vec<f64> = targets.iter().map(|(id, _)| start_for(id)).collect();
    if args.backdrop > 0.0 && !args.transparent && args.background_image.is_none() {
        bail!("--backdrop needs --transparent or --background-image");
    }
    let background = match &args.background_image {
        Some(source) => {
            Some(crate::background::load(source).map_err(|e| anyhow!("--background-image: {e}"))?)
        }
        None => None,
    };
    let mut renderer = headless_renderer(size, library.clone(), settings, boot)?;
    if let Some(bg) = &background {
        renderer
            .renderer()
            .set_background(Some(&bg.image), args.background_fit)
            .map_err(|e| anyhow!("{e}"))?;
    }
    let progress = std::io::stderr().is_terminal() && !global.quiet;
    let mut job =
        Job { args, pcm, config, library, renderer, image: RgbaImage::new(size.0, size.1), size, progress };

    let mut written = Vec::new();
    let mut failed = Vec::new();
    let started = Instant::now();
    for (n, (id, target)) in targets.iter().enumerate() {
        if progress {
            eprint!("\r  {id} ({}/{})   ", n + 1, targets.len());
        }
        match job.render(id, target, starts[n], duration) {
            Ok(path) => {
                if progress {
                    eprint!("\r\x1b[2K");
                }
                if !global.quiet && !global.json {
                    println!("\u{2713} {id} \u{2192} {}", pretty_path(&path));
                }
                written.push(serde_json::json!({ "preset": id, "path": path }));
            }
            Err(e) => {
                if progress {
                    eprint!("\r\x1b[2K");
                }
                eprintln!("\u{2717} {id}: {e:#}");
                failed.push(id.clone());
            }
        }
    }
    if global.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "written": written, "failed": failed }))?
        );
    } else if !global.quiet && targets.len() > 1 {
        println!("{} rendered in {:.1} s", written.len(), started.elapsed().as_secs_f64());
    }
    if !failed.is_empty() {
        bail!("{} preset(s) failed: {}", failed.len(), failed.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn render_args(args: &[&str]) -> RenderArgs {
        let mut argv = vec!["sonolux", "render"];
        argv.extend_from_slice(args);
        match crate::cli::Cli::try_parse_from(argv).map(|c| c.command) {
            Ok(crate::cli::Command::Render(r)) => *r,
            other => panic!("not a render command: {other:?}"),
        }
    }

    #[test]
    fn thumbnails_warm_up_longer_unless_told() {
        assert_eq!(warmup_secs(&render_args(&["--thumbnails"])), THUMBNAIL_WARMUP_SECS);
        assert_eq!(warmup_secs(&render_args(&["--preset", "bars", "--out", "x.png"])), DEFAULT_WARMUP_SECS);
        assert_eq!(warmup_secs(&render_args(&["--thumbnails", "--warmup", "2"])), 2.0);
        assert_eq!(warmup_secs(&render_args(&["--thumbnails", "--warmup=-3"])), 0.0);
        assert_eq!(warmup_secs(&render_args(&["--thumbnails", "--warmup", "NaN"])), 0.0);
    }

    #[test]
    fn targets_from_out() {
        let t = |out: &str, many: bool| target_for(Path::new(out), "bars", many, false).unwrap();
        assert_eq!(t("x.png", false), Target::Png("x.png".into()));
        assert_eq!(t("x.png", true), Target::Png("x-bars.png".into()));
        assert_eq!(t("v/{preset}.mp4", true), Target::Video("v/bars.mp4".into(), VideoFormat::Mp4));
        assert_eq!(t("frames/", false), Target::Frames("frames/".into()));
        assert_eq!(t("frames", true), Target::Frames("frames/bars".into()));
        assert_eq!(t("a.webm", false), Target::Video("a.webm".into(), VideoFormat::Webm));
        assert_eq!(t("a.gif", false), Target::Video("a.gif".into(), VideoFormat::Gif));
        assert!(target_for(Path::new("a.txt"), "bars", false, false).is_err());
        assert_eq!(
            target_for(Path::new("strips/"), "bars", true, true).unwrap(),
            Target::Stills("strips/bars".into())
        );
        assert!(target_for(Path::new("s.png"), "bars", true, true).is_err());
    }

    #[test]
    fn thumbnails_are_24_bit_jpeg() {
        let mut img = RgbaImage::new(64, 36);
        for (i, px) in img.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px.copy_from_slice(&[(i % 64 * 4) as u8, 90, 200, 255]);
        }
        let path = std::env::temp_dir().join(format!("sonolux-thumb-{}.jpg", std::process::id()));
        save_jpeg(&img, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..3], &[0xff, 0xd8, 0xff], "JPEG signature");
        let back = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!((back.width(), back.height()), (64, 36));
        let [r, g, b] = back.get_pixel(40, 20).0;
        assert!(r.abs_diff(160) < 12 && g.abs_diff(90) < 12 && b.abs_diff(200) < 12, "{r} {g} {b}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wav_header_is_valid() {
        let path = std::env::temp_dir().join(format!("sonolux-wav-{}.wav", std::process::id()));
        let _ = std::fs::remove_file(&path);
        write_wav(&path, 44_100, 2, &[0.0, 0.5, -0.5, 1.0]).unwrap();
        assert!(write_wav(&path, 44_100, 2, &[0.0]).is_err(), "never overwrites or follows a planted file");
        let back = sonolux_audio::decode_file(&path).unwrap();
        assert_eq!((back.sample_rate, back.channels, back.samples.len()), (44_100, 2, 4));
        assert!((back.samples[1] - 0.5).abs() < 1e-3);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn synthetic_pcm_and_indexing() {
        let pcm = Pcm::load(None).unwrap();
        assert!((pcm.duration() - SYNTH_SECS).abs() < 0.01);
        assert_eq!(pcm.index(-1.0), 0);
        assert_eq!(pcm.index(1e9), pcm.frames());
        assert_eq!(pcm.slice(10, 20).len(), 20);
    }
}
