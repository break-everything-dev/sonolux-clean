//! Visual identity: colour tokens, type scale, fonts and egui styling.
//!
//! The look is "a dark room where light happens": deep indigo surfaces, cool
//! text, and one signature aurora gradient (teal, violet, pink) that is used
//! only where light means something: the brand, the live meter, the current
//! selection and primary actions.

use std::sync::OnceLock;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke,
    TextStyle, Theme, Visuals,
};
use sonolux_core::palette::{Palette, Rgb};

/// Readable versions of the accents: each reaches a contrast of 4.5:1 (WCAG
/// 2.1 AA for body text) on every background of its theme, a badge's own
/// tint included.
#[derive(Debug, Clone, Copy)]
pub struct Inks {
    /// For [`Tokens::teal`].
    pub teal: Color32,
    /// For [`Tokens::violet`].
    pub violet: Color32,
    /// For [`Tokens::good`].
    pub good: Color32,
    /// For [`Tokens::warn`].
    pub warn: Color32,
    /// For [`Tokens::bad`].
    pub bad: Color32,
}

/// Colour tokens for one theme.
#[derive(Debug, Clone, Copy)]
pub struct Tokens {
    /// True for the dark theme.
    pub dark: bool,
    /// Content background.
    pub bg: Color32,
    /// Navigation rail background.
    pub rail: Color32,
    /// Cards.
    pub surface: Color32,
    /// Inputs, tracks, hovered rows.
    pub raised: Color32,
    /// Hairlines and card borders.
    pub line: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary text.
    pub text_dim: Color32,
    /// Hints and disabled text.
    pub text_faint: Color32,
    /// Aurora gradient start.
    pub teal: Color32,
    /// Aurora gradient middle; also the focus and selection colour.
    pub violet: Color32,
    /// Aurora gradient end.
    pub pink: Color32,
    /// Positive state.
    pub good: Color32,
    /// Attention state.
    pub warn: Color32,
    /// Error state.
    pub bad: Color32,
    /// Text drawn on top of the gradient.
    pub on_accent: Color32,
    /// The accents above as text colours, for [`Tokens::ink`]: the same hue,
    /// dark (or light) enough to read at small sizes.
    pub inks: Inks,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// Dark theme ("night").
pub const DARK: Tokens = Tokens {
    dark: true,
    bg: hex(0x12142a),
    rail: hex(0x0d0f21),
    surface: hex(0x1a1d38),
    raised: hex(0x252949),
    line: hex(0x2e3359),
    text: hex(0xeceefa),
    text_dim: hex(0xa6abcb),
    text_faint: hex(0x8e92b3),
    teal: hex(0x2de2c5),
    violet: hex(0x8b6cff),
    pink: hex(0xff5fb2),
    good: hex(0x3ddc97),
    warn: hex(0xffb648),
    bad: hex(0xff6b7a),
    on_accent: hex(0x0d0f21),
    inks: Inks {
        teal: hex(0x2de2c5),
        violet: hex(0xab95ff),
        good: hex(0x3ddc97),
        warn: hex(0xffb648),
        bad: hex(0xff808d),
    },
};

/// Light theme ("daylight").
pub const LIGHT: Tokens = Tokens {
    dark: false,
    bg: hex(0xf4f5fb),
    rail: hex(0xe8eaf5),
    surface: hex(0xffffff),
    raised: hex(0xeceef8),
    line: hex(0xd9dcec),
    text: hex(0x15172b),
    text_dim: hex(0x4e5479),
    text_faint: hex(0x63677f),
    teal: hex(0x0da893),
    violet: hex(0x6a4cf0),
    pink: hex(0xe03d8d),
    good: hex(0x13945f),
    warn: hex(0xb86e00),
    bad: hex(0xd5384c),
    on_accent: hex(0xffffff),
    inks: Inks {
        teal: hex(0x086d60),
        violet: hex(0x5d43d3),
        good: hex(0x0e6e46),
        warn: hex(0x8a5200),
        bad: hex(0xad2d3e),
    },
};

/// Tokens for the theme currently applied to `ctx`.
pub fn tokens(ctx: &egui::Context) -> &'static Tokens {
    if ctx.style().visuals.dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

impl Tokens {
    /// A colour on the aurora gradient, `t` in 0..1 (teal → violet → pink),
    /// interpolated in OKLab so the middle stays vivid.
    pub fn aurora(&self, t: f32) -> Color32 {
        let lut = if self.dark { &dark_lut()[..] } else { &light_lut()[..] };
        let t = t.clamp(0.0, 1.0) * (LUT_SIZE - 1) as f32;
        let i = t.floor() as usize;
        let j = (i + 1).min(LUT_SIZE - 1);
        lerp_color(lut[i], lut[j], t - i as f32)
    }

    /// The gradient as a fill behind [`Tokens::on_accent`] text (buttons):
    /// deeper in the light theme, where white text needs it.
    pub fn aurora_fill(&self, t: f32) -> Color32 {
        let c = self.aurora(t);
        if self.dark {
            c
        } else {
            lerp_color(c, Color32::BLACK, 0.24)
        }
    }

    /// `color` for text: an accent becomes its readable version, text colours
    /// stay as they are.
    pub fn ink(&self, color: Color32) -> Color32 {
        [
            (self.teal, self.inks.teal),
            (self.violet, self.inks.violet),
            (self.good, self.inks.good),
            (self.warn, self.inks.warn),
            (self.bad, self.inks.bad),
        ]
        .into_iter()
        .find_map(|(accent, ink)| (accent == color).then_some(ink))
        .unwrap_or(color)
    }

    /// The fill of a badge in `color`, as opaque as the painter draws it.
    pub fn badge_fill(&self, color: Color32) -> Color32 {
        fade(color, if self.dark { 0.16 } else { 0.12 })
    }
}

const LUT_SIZE: usize = 64;

fn build_lut(tokens: &Tokens) -> Vec<Color32> {
    let to_rgb = |c: Color32| Rgb([c.r(), c.g(), c.b()].map(|v| f32::from(v) / 255.0));
    let palette =
        Palette::even("ui", "UI", &[to_rgb(tokens.teal), to_rgb(tokens.violet), to_rgb(tokens.pink)]);
    palette.lut(LUT_SIZE).into_iter().map(|[r, g, b, _]| Color32::from_rgb(r, g, b)).collect()
}

fn dark_lut() -> &'static Vec<Color32> {
    static LUT: OnceLock<Vec<Color32>> = OnceLock::new();
    LUT.get_or_init(|| build_lut(&DARK))
}

fn light_lut() -> &'static Vec<Color32> {
    static LUT: OnceLock<Vec<Color32>> = OnceLock::new();
    LUT.get_or_init(|| build_lut(&LIGHT))
}

/// Linear interpolation of two opaque-ish colours in sRGB space (fine for
/// neighbouring LUT entries and subtle tints).
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

/// `color` with its opacity multiplied by `alpha` (premultiplied-safe).
pub fn fade(color: Color32, alpha: f32) -> Color32 {
    color.gamma_multiply(alpha.clamp(0.0, 1.0))
}

/// Spacing scale, in points.
pub mod space {
    /// Hairline gaps.
    pub const XS: f32 = 4.0;
    /// Between related controls.
    pub const S: f32 = 8.0;
    /// Inside compact groups.
    pub const M: f32 = 12.0;
    /// Card padding, between rows.
    pub const L: f32 = 16.0;
    /// Between cards and sections.
    pub const XL: f32 = 24.0;
    /// Page margins.
    pub const XXL: f32 = 32.0;
}

/// Corner radii by hierarchy: the bigger the element, the softer the corner.
pub mod radius {
    /// Inputs and small buttons.
    pub const CONTROL: u8 = 8;
    /// Thumbnails.
    pub const THUMB: u8 = 12;
    /// Cards.
    pub const CARD: u8 = 14;
    /// The now-playing hero.
    pub const HERO: u8 = 20;
    /// Pills and chips (fully round at their height).
    pub const PILL: u8 = 255;
}

/// Font family for semibold labels.
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Font family for display headings.
pub fn display() -> FontFamily {
    FontFamily::Name("display".into())
}

/// Type scale (modular, ratio ~1.25 from a 14 pt body).
pub mod font {
    use super::*;

    /// Small print: badges, hints, captions.
    pub fn caption() -> FontId {
        FontId::new(12.0, FontFamily::Proportional)
    }
    /// Running text.
    pub fn body() -> FontId {
        FontId::new(14.0, FontFamily::Proportional)
    }
    /// Labels and buttons.
    pub fn label() -> FontId {
        FontId::new(14.0, semibold())
    }
    /// Small labels on badges.
    pub fn label_small() -> FontId {
        FontId::new(12.0, semibold())
    }
    /// Card titles.
    pub fn title() -> FontId {
        FontId::new(17.0, semibold())
    }
    /// Page titles.
    pub fn heading() -> FontId {
        FontId::new(24.0, display())
    }
    /// The now-playing preset name.
    pub fn display_large() -> FontId {
        FontId::new(30.0, display())
    }
}

/// Install Manrope (OFL-1.1, bundled) in three static weights, keeping egui's
/// default fonts as fallbacks for scripts and symbols Manrope lacks.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        fonts.font_data.insert(name.to_owned(), std::sync::Arc::new(FontData::from_static(bytes)));
    };
    add(&mut fonts, "manrope-medium", include_bytes!("../assets/fonts/Manrope-Medium.ttf"));
    add(&mut fonts, "manrope-semibold", include_bytes!("../assets/fonts/Manrope-SemiBold.ttf"));
    add(&mut fonts, "manrope-extrabold", include_bytes!("../assets/fonts/Manrope-ExtraBold.ttf"));

    let fallbacks = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let family = |first: &str| {
        let mut list = vec![first.to_owned()];
        list.extend(fallbacks.iter().cloned());
        list
    };
    fonts.families.insert(FontFamily::Proportional, family("manrope-medium"));
    fonts.families.insert(semibold(), family("manrope-semibold"));
    fonts.families.insert(display(), family("manrope-extrabold"));
    ctx.set_fonts(fonts);
}

/// Apply the Sonolux style to both egui themes.
pub fn install_style(ctx: &egui::Context) {
    for (theme, tokens) in [(Theme::Dark, &DARK), (Theme::Light, &LIGHT)] {
        ctx.style_mut_of(theme, |style| {
            style.visuals = visuals(tokens);
            style.text_styles = [
                (TextStyle::Small, font::caption()),
                (TextStyle::Body, font::body()),
                (TextStyle::Button, font::label()),
                (TextStyle::Heading, font::heading()),
                (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
            ]
            .into();
            let s = &mut style.spacing;
            s.item_spacing = egui::vec2(space::S, space::S);
            s.button_padding = egui::vec2(14.0, 7.0);
            s.interact_size = egui::vec2(36.0, 32.0);
            s.slider_width = 220.0;
            s.combo_width = 200.0;
            s.text_edit_width = 220.0;
            s.icon_width = 18.0;
            s.icon_spacing = 8.0;
            s.menu_margin = Margin::same(8);
            s.window_margin = Margin::same(20);
            s.scroll.bar_width = 8.0;
            s.scroll.floating = true;
            style.animation_time = 0.12;
            style.interaction.tooltip_delay = 0.35;
            style.url_in_tooltip = false;
        });
    }
}

fn visuals(t: &Tokens) -> Visuals {
    let mut v = if t.dark { Visuals::dark() } else { Visuals::light() };
    let control = CornerRadius::same(radius::CONTROL);
    v.panel_fill = t.bg;
    v.window_fill = t.surface;
    v.window_stroke = Stroke::new(1.0_f32, t.line);
    v.window_corner_radius = CornerRadius::same(radius::CARD);
    v.window_shadow = Shadow {
        offset: [0, 12],
        blur: 36,
        spread: 0,
        color: Color32::from_black_alpha(if t.dark { 140 } else { 40 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(if t.dark { 120 } else { 30 }),
    };
    v.menu_corner_radius = CornerRadius::same(radius::CONTROL + 2);
    v.extreme_bg_color = t.raised;
    v.text_edit_bg_color = Some(t.raised);
    v.faint_bg_color = t.raised;
    v.code_bg_color = t.raised;
    v.hyperlink_color = t.violet;
    v.warn_fg_color = t.warn;
    v.error_fg_color = t.bad;
    v.selection.bg_fill = fade(t.violet, if t.dark { 0.55 } else { 0.35 });
    v.selection.stroke = Stroke::new(1.5_f32, t.violet);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.striped = false;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = t.surface;
    w.noninteractive.weak_bg_fill = t.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, t.line);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, t.text_dim);
    w.noninteractive.corner_radius = control;

    w.inactive.bg_fill = t.raised;
    w.inactive.weak_bg_fill = t.raised;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.fg_stroke = Stroke::new(1.0_f32, t.text);
    w.inactive.corner_radius = control;
    w.inactive.expansion = 0.0;

    let hover_fill = if t.dark { hex(0x2e3358) } else { hex(0xe2e5f4) };
    w.hovered.bg_fill = hover_fill;
    w.hovered.weak_bg_fill = hover_fill;
    w.hovered.bg_stroke = Stroke::new(1.0_f32, fade(t.violet, 0.6));
    w.hovered.fg_stroke = Stroke::new(1.5_f32, t.text);
    w.hovered.corner_radius = control;
    w.hovered.expansion = 0.0;

    // egui shows keyboard focus with the "active" look, so its outline doubles
    // as the focus ring.
    w.active.bg_fill = hover_fill;
    w.active.weak_bg_fill = hover_fill;
    w.active.bg_stroke = Stroke::new(1.5_f32, t.violet);
    w.active.fg_stroke = Stroke::new(1.5_f32, t.text);
    w.active.corner_radius = control;
    w.active.expansion = 0.0;

    w.open = w.active;
    v
}

/// The user's appearance choice for the control panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Appearance {
    /// Follow the desktop's light/dark preference (dark when unknown).
    #[default]
    System,
    /// Always dark.
    Dark,
    /// Always light.
    Light,
}

impl Appearance {
    /// Resolve to a concrete theme given the detected system preference.
    pub fn resolve(self, system: Option<Theme>) -> Theme {
        match self {
            Self::Dark => Theme::Dark,
            Self::Light => Theme::Light,
            Self::System => system.unwrap_or(Theme::Dark),
        }
    }
}

/// Whether Windows shows apps dark or light.
#[cfg(windows)]
pub fn detect_system_theme() -> Option<Theme> {
    sonolux_core::windows::apps_use_light_theme().map(|light| if light { Theme::Light } else { Theme::Dark })
}

/// Ask the desktop whether it prefers dark or light.
///
/// winit does not report the system theme on Linux, so this asks the XDG
/// desktop portal (implemented by both GNOME and KDE), then falls back to
/// GNOME's gsettings and KDE's `kdeglobals`. Spawns short-lived processes:
/// call it off the UI thread.
#[cfg(unix)]
pub fn detect_system_theme() -> Option<Theme> {
    portal_color_scheme().or_else(gsettings_color_scheme).or_else(kde_color_scheme).or_else(|| {
        std::env::var("GTK_THEME").ok().map(|t| {
            if t.to_ascii_lowercase().contains("dark") {
                Theme::Dark
            } else {
                Theme::Light
            }
        })
    })
}

#[cfg(unix)]
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Portal `color-scheme`: 1 = prefer dark, 2 = prefer light, 0 = no preference.
#[cfg(unix)]
fn portal_color_scheme() -> Option<Theme> {
    let out = run(
        "busctl",
        &[
            "--user",
            "--timeout=1",
            "call",
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "ReadOne",
            "ss",
            "org.freedesktop.appearance",
            "color-scheme",
        ],
    )
    .or_else(|| {
        run(
            "gdbus",
            &[
                "call",
                "--session",
                "--timeout=1",
                "--dest",
                "org.freedesktop.portal.Desktop",
                "--object-path",
                "/org/freedesktop/portal/desktop",
                "--method",
                "org.freedesktop.portal.Settings.ReadOne",
                "org.freedesktop.appearance",
                "color-scheme",
            ],
        )
    })?;
    parse_portal_reply(&out)
}

/// Parse busctl (`v u 1`) or gdbus (`(<<uint32 1>>,)`) replies.
#[cfg(any(unix, test))]
fn parse_portal_reply(out: &str) -> Option<Theme> {
    let digit = out.trim().trim_end_matches([')', ',', '>']).chars().rev().find(|c| c.is_ascii_digit())?;
    match digit {
        '1' => Some(Theme::Dark),
        '2' => Some(Theme::Light),
        _ => None,
    }
}

#[cfg(unix)]
fn gsettings_color_scheme() -> Option<Theme> {
    let out = run("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"])?;
    if out.contains("prefer-dark") {
        Some(Theme::Dark)
    } else if out.contains("prefer-light") {
        Some(Theme::Light)
    } else {
        None
    }
}

/// KDE: judge by the window background colour of the active colour scheme.
#[cfg(unix)]
fn kde_color_scheme() -> Option<Theme> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    let text = std::fs::read_to_string(base.join("kdeglobals")).ok()?;
    parse_kdeglobals(&text)
}

#[cfg(any(unix, test))]
fn parse_kdeglobals(text: &str) -> Option<Theme> {
    let mut in_window = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_window = line == "[Colors:Window]";
        } else if in_window {
            if let Some(value) = line.strip_prefix("BackgroundNormal=") {
                let rgb: Vec<f32> = value.split(',').filter_map(|c| c.trim().parse().ok()).collect();
                if rgb.len() >= 3 {
                    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
                    return Some(if luma < 128.0 { Theme::Dark } else { Theme::Light });
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_replies_parse() {
        assert_eq!(parse_portal_reply("v u 1\n"), Some(Theme::Dark));
        assert_eq!(parse_portal_reply("v u 2\n"), Some(Theme::Light));
        assert_eq!(parse_portal_reply("v u 0\n"), None);
        assert_eq!(parse_portal_reply("(<<uint32 1>>,)\n"), Some(Theme::Dark));
    }

    #[test]
    fn kdeglobals_parse() {
        let dark = "[General]\nColorScheme=BreezeDark\n[Colors:Window]\nBackgroundNormal=32,35,38\n";
        assert_eq!(parse_kdeglobals(dark), Some(Theme::Dark));
        let light = "[Colors:Window]\nBackgroundNormal=239,240,241\n";
        assert_eq!(parse_kdeglobals(light), Some(Theme::Light));
        assert_eq!(parse_kdeglobals("[General]\n"), None);
    }

    #[test]
    fn aurora_endpoints_match_tokens() {
        assert_eq!(DARK.aurora(0.0), DARK.teal);
        assert_eq!(DARK.aurora(1.0), DARK.pink);
        assert_eq!(LIGHT.aurora(0.0), LIGHT.teal);
    }

    /// WCAG 2.1 contrast ratio of two opaque colours.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let luminance = |c: Color32| {
            let lin = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_in_both_themes() {
        for t in [&DARK, &LIGHT] {
            let backgrounds = [("bg", t.bg), ("rail", t.rail), ("surface", t.surface), ("raised", t.raised)];
            let texts = [("text", t.text), ("text_dim", t.text_dim), ("text_faint", t.text_faint)];
            for (bg_name, bg) in backgrounds {
                for (name, c) in texts {
                    let ratio = contrast(c, bg);
                    assert!(ratio >= 4.5, "dark={}: {name} on {bg_name}: {ratio:.2}", t.dark);
                }
                let accents = [
                    ("teal", t.teal),
                    ("violet", t.violet),
                    ("good", t.good),
                    ("warn", t.warn),
                    ("bad", t.bad),
                ];
                for (name, c) in accents {
                    let ink = t.ink(c);
                    let ratio = contrast(ink, bg);
                    assert!(ratio >= 4.5, "dark={}: {name} ink on {bg_name}: {ratio:.2}", t.dark);
                    // A badge: the ink on the accent's own tint.
                    let tint = lerp_color(bg, c, if t.dark { 0.16 } else { 0.12 });
                    let ratio = contrast(ink, tint);
                    assert!(ratio >= 4.5, "dark={}: {name} badge on {bg_name}: {ratio:.2}", t.dark);
                }
            }
            // Button labels on the gradient.
            for i in 0..=20 {
                let fill = t.aurora_fill(i as f32 / 20.0);
                let ratio = contrast(t.on_accent, fill);
                assert!(ratio >= 4.5, "dark={}: button text at {i}/20: {ratio:.2}", t.dark);
            }
        }
    }

    #[test]
    fn inks_keep_the_accents_hue() {
        // Green stays green, amber amber, red red: the channel order survives.
        let order = |c: Color32| {
            let mut v = [(c.r(), 0), (c.g(), 1), (c.b(), 2)];
            v.sort_unstable();
            v.map(|(_, i)| i)
        };
        for t in [&DARK, &LIGHT] {
            for c in [t.teal, t.violet, t.good, t.warn, t.bad] {
                assert_eq!(order(c), order(t.ink(c)), "dark={}: {c:?}", t.dark);
            }
            assert_eq!(t.ink(t.text_dim), t.text_dim);
        }
    }

    #[test]
    fn appearance_resolves() {
        assert_eq!(Appearance::System.resolve(None), Theme::Dark);
        assert_eq!(Appearance::System.resolve(Some(Theme::Light)), Theme::Light);
        assert_eq!(Appearance::Dark.resolve(Some(Theme::Light)), Theme::Dark);
    }
}
