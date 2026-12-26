//! Background images: finding the file a `background_image` setting names
//! (a path, `~/…`, a `file://` URI or `"wallpaper"` for the desktop's own
//! wallpaper) and decoding it into a premultiplied texture image.
//!
//! Everything here may block (it reads files, and asks `gsettings` for the
//! GNOME wallpaper), so the visualizer calls it from a helper thread.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sonolux_core::config::DESKTOP_WALLPAPER;
use sonolux_render::RgbaImage;

/// Longest side of a decoded image: larger pictures are scaled down (a
/// 4096 px texture is sharp on a 4K screen and keeps memory reasonable).
pub const MAX_SIDE: u32 = 4096;

/// A decoded background image.
#[derive(Debug)]
pub struct Loaded {
    /// The file it came from.
    pub path: PathBuf,
    /// The file's modification time when it was read.
    pub modified: Option<SystemTime>,
    /// Premultiplied RGBA, top row first.
    pub image: RgbaImage,
}

/// Whether `source` asks for the desktop's own wallpaper.
pub fn is_desktop_wallpaper(source: &str) -> bool {
    source.trim().eq_ignore_ascii_case(DESKTOP_WALLPAPER)
}

/// The file `source` names. Relative paths are relative to the config
/// directory (the command line makes paths absolute before sending them).
pub fn resolve(source: &str) -> Result<PathBuf, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("no image given".into());
    }
    if is_desktop_wallpaper(source) {
        return desktop_wallpaper();
    }
    let path = expand(source)?;
    let path = if path.is_relative() { sonolux_core::paths::config_dir().join(path) } else { path };
    if path.is_dir() {
        return wallpaper_package_image(&path)
            .ok_or_else(|| format!("{} is a folder without wallpaper images", path.display()));
    }
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }
    Ok(path)
}

/// Read and decode `source` (see [`resolve`]).
pub fn load(source: &str) -> Result<Loaded, String> {
    let path = resolve(source)?;
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let image = decode(&path)?;
    Ok(Loaded { path, modified, image })
}

/// Turn `~/x`, `file:///x` (percent-encoded) and plain paths into a path.
pub fn expand(source: &str) -> Result<PathBuf, String> {
    if let Some(rest) = source.strip_prefix("file://") {
        // file:///path or file://localhost/path
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return Err(format!("{source} is not a local file"));
        }
        // file:///C:/Users/me/x.png
        #[cfg(windows)]
        let rest = if rest.as_bytes().get(2) == Some(&b':') { &rest[1..] } else { rest };
        return Ok(PathBuf::from(percent_decode(rest)?));
    }
    if source.contains("://") {
        return Err(format!("{source} is not a local file"));
    }
    if source == "~" || source.starts_with("~/") || (cfg!(windows) && source.starts_with("~\\")) {
        let home = sonolux_core::paths::home_dir().ok_or("the home folder is unknown")?;
        let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
        return Ok(home.join(source.trim_start_matches('~').trim_start_matches(separators)));
    }
    Ok(PathBuf::from(source))
}

fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3).ok_or_else(|| format!("bad escape in {s}"))?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| format!("bad escape in {s}"))?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("{s} is not valid UTF-8"))
}

/// Decode an image file into premultiplied RGBA, scaled down to
/// [`MAX_SIDE`]. Reads PNG, JPEG, WebP and JPEG XL.
pub fn decode(path: &Path) -> Result<RgbaImage, String> {
    let shown = path.display();
    let jxl = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("jxl")) || is_jxl(path);
    let image = if jxl {
        let file = std::fs::File::open(path).map_err(|e| format!("cannot open {shown}: {e}"))?;
        let decoder = jxl_oxide::integration::JxlDecoder::new(std::io::BufReader::new(file))
            .map_err(|e| format!("cannot read {shown}: {e}"))?;
        image::DynamicImage::from_decoder(decoder).map_err(|e| format!("cannot read {shown}: {e}"))?
    } else {
        image::ImageReader::open(path)
            .map_err(|e| format!("cannot open {shown}: {e}"))?
            .with_guessed_format()
            .map_err(|e| format!("cannot open {shown}: {e}"))?
            .decode()
            .map_err(|e| match e {
                image::ImageError::Unsupported(_) => {
                    format!("{shown} is not an image Sonolux can read (PNG, JPEG, WebP or JPEG XL)")
                }
                e => format!("cannot read {shown}: {e}"),
            })?
    };
    let image = if image.width().max(image.height()) > MAX_SIDE {
        image.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut data = rgba.into_raw();
    premultiply(&mut data);
    Ok(RgbaImage { width, height, data })
}

/// Check that `path` is an image Sonolux can read, from its header only
/// (fast, for the command line). Returns its size.
pub fn probe(path: &Path) -> Result<(u32, u32), String> {
    use image::ImageDecoder;
    let shown = path.display();
    if is_jxl(path) {
        let file = std::fs::File::open(path).map_err(|e| format!("cannot open {shown}: {e}"))?;
        let decoder = jxl_oxide::integration::JxlDecoder::new(std::io::BufReader::new(file))
            .map_err(|e| format!("cannot read {shown}: {e}"))?;
        return Ok(decoder.dimensions());
    }
    image::ImageReader::open(path)
        .map_err(|e| format!("cannot open {shown}: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("cannot open {shown}: {e}"))?
        .into_dimensions()
        .map_err(|e| match e {
            image::ImageError::Unsupported(_) => {
                format!("{shown} is not an image Sonolux can read (PNG, JPEG, WebP or JPEG XL)")
            }
            e => format!("cannot read {shown}: {e}"),
        })
}

/// JPEG XL files start with a bare codestream (`FF 0A`) or a container box.
fn is_jxl(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 12];
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let Ok(n) = f.read(&mut head) else { return false };
    let head = &head[..n];
    head.starts_with(&[0xFF, 0x0A]) || head.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' '])
}

fn premultiply(data: &mut [u8]) {
    for px in data.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
}

/// The wallpaper of Windows.
#[cfg(windows)]
pub fn desktop_wallpaper() -> Result<PathBuf, String> {
    sonolux_core::windows::wallpaper()
        .ok_or_else(|| "the desktop has a plain colour, not a picture; give an image file instead".into())
}

/// The wallpaper of the running desktop (KDE Plasma or GNOME and its
/// relatives: Ubuntu, Budgie, Cinnamon's GNOME schema...).
#[cfg(unix)]
pub fn desktop_wallpaper() -> Result<PathBuf, String> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_lowercase();
    let kde_first = desktop.split(':').any(|d| d == "kde");
    let mut tried = Vec::new();
    let order: [fn() -> Result<PathBuf, String>; 2] =
        if kde_first { [kde_wallpaper, gnome_wallpaper] } else { [gnome_wallpaper, kde_wallpaper] };
    for find in order {
        match find() {
            Ok(path) => return Ok(path),
            Err(e) => tried.push(e),
        }
    }
    Err(format!(
        "cannot tell which wallpaper this desktop uses ({}); give an image file instead",
        tried.join("; ")
    ))
}

/// Plasma keeps each desktop's wallpaper in its applets file.
#[cfg(unix)]
fn kde_wallpaper() -> Result<PathBuf, String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or("HOME is not set")?;
    let file = config.join("plasma-org.kde.plasma.desktop-appletsrc");
    let text = std::fs::read_to_string(&file).map_err(|_| "no Plasma desktop configuration".to_owned())?;
    let image = kde_image_setting(&text).unwrap_or_default();
    let path = if image.is_empty() {
        // Not set: Plasma's default wallpaper.
        PathBuf::from("/usr/share/wallpapers/Next")
    } else {
        expand(&image)?
    };
    if path.is_dir() {
        return wallpaper_package_image(&path)
            .ok_or_else(|| format!("the Plasma wallpaper {} has no images", path.display()));
    }
    path.exists().then_some(path).ok_or_else(|| "the Plasma wallpaper file is missing".into())
}

/// The `Image=` of the image wallpaper of the desktop on the first screen
/// (or of any desktop when none says which screen it is on).
#[cfg(unix)]
fn kde_image_setting(text: &str) -> Option<String> {
    // [Containments][N] holds `lastScreen=` and `wallpaperplugin=`;
    // [Containments][N][Wallpaper][org.kde.image][General] holds `Image=`.
    let mut screen: std::collections::HashMap<String, (Option<i64>, Option<String>)> = Default::default();
    let mut images: Vec<(String, String)> = Vec::new();
    let mut section = String::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line.to_owned();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let Some(rest) = section.strip_prefix("[Containments][") else { continue };
        let Some((id, tail)) = rest.split_once(']') else { continue };
        match (tail, key.trim()) {
            ("", "lastScreen") => screen.entry(id.to_owned()).or_default().0 = value.trim().parse().ok(),
            ("", "wallpaperplugin") => {
                screen.entry(id.to_owned()).or_default().1 = Some(value.trim().to_owned())
            }
            ("[Wallpaper][org.kde.image][General]", "Image") => {
                images.push((id.to_owned(), value.trim().to_owned()))
            }
            _ => {}
        }
    }
    let uses_image =
        |id: &str| screen.get(id).and_then(|s| s.1.as_deref()).is_none_or(|p| p == "org.kde.image");
    let on_first = |id: &str| screen.get(id).and_then(|s| s.0) == Some(0);
    images
        .iter()
        .find(|(id, _)| on_first(id) && uses_image(id))
        .or_else(|| images.iter().find(|(id, _)| uses_image(id)))
        .map(|(_, image)| image.clone())
}

/// A wallpaper package (`contents/images/1920x1080.png`, ...): its largest image.
fn wallpaper_package_image(dir: &Path) -> Option<PathBuf> {
    let images = dir.join("contents/images");
    let entries = std::fs::read_dir(if images.is_dir() { &images } else { dir }).ok()?;
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["png", "jpg", "jpeg", "webp", "jxl"].contains(&e.to_ascii_lowercase().as_str())
            })
        })
        .max_by_key(|p| {
            // Name like 3840x2160.png: prefer the most pixels, then the biggest file.
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            let pixels = stem
                .split_once('x')
                .and_then(|(w, h)| Some(w.parse::<u64>().ok()? * h.parse::<u64>().ok()?))
                .unwrap_or(0);
            (pixels, std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        })
}

/// GNOME (and Ubuntu, Budgie...): `org.gnome.desktop.background`, the
/// dark variant when the desktop prefers dark.
#[cfg(unix)]
fn gnome_wallpaper() -> Result<PathBuf, String> {
    let get = |schema: &str, key: &str| -> Option<String> {
        let out = std::process::Command::new("gsettings")
            .args(["get", schema, key])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| gvariant_string(&String::from_utf8_lossy(&out.stdout))).flatten()
    };
    let dark = get("org.gnome.desktop.interface", "color-scheme").is_some_and(|s| s == "prefer-dark");
    let uri = dark
        .then(|| get("org.gnome.desktop.background", "picture-uri-dark"))
        .flatten()
        .filter(|u| !u.is_empty())
        .or_else(|| get("org.gnome.desktop.background", "picture-uri"))
        .filter(|u| !u.is_empty())
        .ok_or("no GNOME wallpaper setting")?;
    let path = expand(&uri)?;
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")) {
        let xml =
            std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        return slideshow_image(&xml).ok_or_else(|| format!("no image in {}", path.display()));
    }
    path.exists().then_some(path).ok_or_else(|| "the GNOME wallpaper file is missing".into())
}

/// `'text'` (as `gsettings get` prints a string) without the quotes.
#[cfg(unix)]
fn gvariant_string(s: &str) -> Option<String> {
    let s = s.trim();
    let inner = s.strip_prefix('\'').and_then(|s| s.strip_suffix('\''))?;
    Some(inner.replace("\\'", "'").replace("\\\\", "\\"))
}

/// The first existing image of a GNOME slideshow or day/night XML file.
#[cfg(unix)]
fn slideshow_image(xml: &str) -> Option<PathBuf> {
    let mut rest = xml;
    while let Some(start) = rest.find('>') {
        rest = &rest[start + 1..];
        let end = rest.find('<').unwrap_or(rest.len());
        let text = rest[..end].trim();
        if text.starts_with('/') {
            let path = PathBuf::from(text);
            let is_image = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["png", "jpg", "jpeg", "webp", "jxl"].contains(&e.to_ascii_lowercase().as_str())
            });
            if is_image && path.exists() {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_expand_to_paths() {
        assert_eq!(expand("file:///a%20b/c.png").unwrap(), PathBuf::from("/a b/c.png"));
        assert_eq!(expand("file://localhost/x.jpg").unwrap(), PathBuf::from("/x.jpg"));
        #[cfg(windows)]
        assert_eq!(expand("file:///C:/a%20b/c.png").unwrap(), PathBuf::from("C:/a b/c.png"));
        assert!(expand("https://example.org/x.png").is_err());
        assert!(expand("file://host/x.png").is_err());
        assert_eq!(expand("/abs/x.png").unwrap(), PathBuf::from("/abs/x.png"));
        assert!(is_desktop_wallpaper(" Wallpaper "));
        assert!(!is_desktop_wallpaper("wallpaper.png"));
    }

    #[cfg(unix)]
    #[test]
    fn plasma_settings_pick_the_first_screen() {
        let text = "\
[Containments][7]
lastScreen=1
wallpaperplugin=org.kde.image

[Containments][7][Wallpaper][org.kde.image][General]
Image=file:///second.png

[Containments][3]
lastScreen=0
wallpaperplugin=org.kde.image

[Containments][3][Wallpaper][org.kde.image][General]
Image=file:///first.png
";
        assert_eq!(kde_image_setting(text).as_deref(), Some("file:///first.png"));
        let other_plugin = text.replace(
            "lastScreen=0\nwallpaperplugin=org.kde.image",
            "lastScreen=0\nwallpaperplugin=org.kde.color",
        );
        assert_eq!(kde_image_setting(&other_plugin).as_deref(), Some("file:///second.png"));
        assert_eq!(kde_image_setting("[General]\nImage=x"), None);
    }

    #[cfg(unix)]
    #[test]
    fn gnome_values_and_slideshows() {
        assert_eq!(gvariant_string("'file:///usr/x.png'\n").as_deref(), Some("file:///usr/x.png"));
        assert_eq!(gvariant_string("''").as_deref(), Some(""));
        assert_eq!(gvariant_string("@as []"), None);
        let dir = tempdir();
        let img = dir.join("day.webp");
        std::fs::write(&img, b"x").unwrap();
        let xml = format!(
            "<background><starttime><year>2024</year></starttime><static><duration>1</duration><file>{}</file></static></background>",
            img.display()
        );
        assert_eq!(slideshow_image(&xml), Some(img));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn packages_use_their_largest_image() {
        let dir = tempdir();
        let images = dir.join("contents/images");
        std::fs::create_dir_all(&images).unwrap();
        for name in ["1920x1080.png", "3840x2160.png", "1280x1024.jpg", "notes.txt"] {
            std::fs::write(images.join(name), b"x").unwrap();
        }
        assert_eq!(wallpaper_package_image(&dir), Some(images.join("3840x2160.png")));
        assert_eq!(resolve(dir.to_str().unwrap()).unwrap(), images.join("3840x2160.png"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn decoding_premultiplies_and_scales_down() {
        let dir = tempdir();
        let path = dir.join("big.png");
        let mut img = image::RgbaImage::new(MAX_SIDE + 100, 10);
        for p in img.pixels_mut() {
            *p = image::Rgba([200, 100, 50, 128]);
        }
        img.save(&path).unwrap();
        let out = decode(&path).unwrap();
        assert_eq!((out.width, out.height), (MAX_SIDE, 10));
        let px = out.pixel(5, 5);
        assert_eq!(px, [100, 50, 25, 128]);
        let text = dir.join("notes.txt");
        std::fs::write(&text, b"not an image").unwrap();
        assert!(decode(&text).unwrap_err().contains("not an image Sonolux can read"));
        let broken = dir.join("broken.png");
        std::fs::write(&broken, b"not an image").unwrap();
        assert!(decode(&broken).unwrap_err().starts_with("cannot read"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sonolux-bg-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
