//! Unit tests that need a real GL context (headless EGL). They are skipped,
//! with a note on stderr, when no EGL display is available.

use std::collections::BTreeMap;
use std::sync::Arc;

use glow::HasContext;
use sonolux_core::preset::{Preset, PresetLibrary, PresetOrigin};

use crate::gl_util::{compile_shader, link_program};
use crate::ubo::{FrameUniforms, FRAME_FIELDS};
use crate::{OfflineRenderer, RenderError, RenderSettings, Transition};

pub(crate) fn offline(library: PresetLibrary) -> Option<OfflineRenderer> {
    match OfflineRenderer::new(
        32,
        32,
        Arc::new(library),
        RenderSettings { seed: Some(1), ..Default::default() },
    ) {
        Ok(r) => Some(r),
        Err(RenderError::Context(e)) => {
            eprintln!("skipping GL test: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn frame_block_offsets_match_gl() {
    let Some(off) = offline(PresetLibrary::empty()) else { return };
    let gl = off.gl().clone();
    let fs = format!(
        "#version 330 core\n{}out vec4 fragColor;\nvoid main() {{ fragColor = vec4(uResolution, uAspect, uTime); }}\n",
        crate::shader::FRAME_BLOCK
    );
    let vs = compile_shader(&gl, glow::VERTEX_SHADER, crate::shader::FULLSCREEN_VERTEX).unwrap();
    let fs = compile_shader(&gl, glow::FRAGMENT_SHADER, &fs).unwrap();
    let program = link_program(&gl, vs, fs).unwrap();
    // SAFETY: test-only GL calls on the current context.
    unsafe {
        let block = gl.get_uniform_block_index(program, "SonoluxFrame").expect("block is active");
        let size = gl.get_active_uniform_block_parameter_i32(program, block, glow::UNIFORM_BLOCK_DATA_SIZE);
        assert_eq!(size as usize, std::mem::size_of::<FrameUniforms>());
        let names: Vec<&str> = FRAME_FIELDS.iter().map(|f| f.0).collect();
        let indices: Vec<u32> = gl
            .get_uniform_indices(program, &names)
            .into_iter()
            .zip(&names)
            .map(|(i, n)| i.unwrap_or_else(|| panic!("{n} is not an active uniform")))
            .collect();
        let offsets = gl.get_active_uniforms_parameter(program, &indices, glow::UNIFORM_OFFSET);
        for ((name, expected), got) in FRAME_FIELDS.iter().zip(offsets) {
            assert_eq!(got as usize, *expected, "offset of {name}");
        }
        gl.delete_program(program);
    }
}

const MANIFEST: &str = r#"
    id = "broken"
    name = "Broken"
    description = "Shader errors"
    [[pass]]
    name = "main"
    fragment = "main.frag"
"#;

fn broken(main: &str, util: &str) -> Preset {
    let files = BTreeMap::from([
        ("main.frag".to_owned(), main.to_owned()),
        ("util.glsl".to_owned(), util.to_owned()),
    ]);
    Preset::from_parts("broken", MANIFEST, files, PresetOrigin::Builtin).unwrap()
}

#[test]
fn compile_errors_name_preset_pass_file_and_line() {
    let mut lib = PresetLibrary::empty();
    lib.insert(broken("// line 1\nvoid main() {\n    fragColor = vec4(oops);\n}\n", ""));
    let Some(mut off) = offline(lib) else { return };
    let err = off.renderer().set_preset("broken", Transition::Cut).unwrap_err();
    let RenderError::Shader { preset, pass, file, log } = &err else { panic!("{err}") };
    assert_eq!((preset.as_str(), pass.as_str(), file.as_str()), ("broken", "main", "main.frag"));
    assert!(log.contains("main.frag:3"), "{log}");

    // Errors inside an include point at the included file.
    let mut lib = PresetLibrary::empty();
    lib.insert(broken(
        "#include \"util.glsl\"\nvoid main() {\n    fragColor = vec4(helper());\n}\n",
        "float helper() {\n    return nope;\n}\n",
    ));
    let Some(mut off) = offline(lib) else { return };
    let err = off.renderer().set_preset("broken", Transition::Cut).unwrap_err();
    assert!(err.to_string().contains("util.glsl:2"), "{err}");
}

// --- Runtime behaviour --------------------------------------------------------

use std::time::Duration;

use sonolux_core::audio::{AudioFeatures, AudioFrame, SPECTRUM_BINS, WAVEFORM_SAMPLES};

use crate::{FrameInfo, ParamValue, RgbaImage};

/// Deterministic, music-like synthetic audio: a moving spectral tilt with
/// harmonics, stereo sines and a beat every half second at 60 fps.
fn synth_frame(i: u32) -> AudioFrame {
    let t = i as f32 / 60.0;
    let beat = (-((i % 30) as f32) / 8.0).exp();
    let spectrum: Vec<f32> = (0..SPECTRUM_BINS)
        .map(|b| {
            let x = b as f32 / SPECTRUM_BINS as f32;
            let tilt = (1.0 - x) * 0.6 + 0.15;
            let harm = 0.25 * ((x * 40.0 + t * 3.0).sin() * 0.5 + 0.5);
            (tilt + harm + beat * 0.3 * (1.0 - x)).clamp(0.0, 1.0)
        })
        .collect();
    let wave = |phase: f32| -> Vec<f32> {
        (0..WAVEFORM_SAMPLES)
            .map(|s| {
                let x = s as f32 / WAVEFORM_SAMPLES as f32;
                0.7 * (x * 6.0 * std::f32::consts::TAU + phase).sin() + 0.2 * (x * 47.0 + t).sin()
            })
            .collect()
    };
    AudioFrame {
        peaks: spectrum.iter().map(|v| (v * 1.1).min(1.0)).collect(),
        spectrum_left: spectrum.clone(),
        spectrum_right: spectrum.iter().map(|v| v * 0.8).collect(),
        spectrum,
        waveform_left: wave(0.0),
        waveform_right: wave(1.0),
        features: AudioFeatures {
            bass: 0.5 + 0.4 * beat,
            low_mid: 0.5,
            mid: 0.45,
            high_mid: 0.4,
            treble: 0.35,
            energy: 0.6,
            rms: 0.3,
            beat,
            beat_count: i / 30,
            onset: beat * 0.8,
            kick: beat,
            snare: if (i / 30) % 2 == 1 { beat } else { 0.0 },
            hat: beat * 0.7,
            note: if i % 4 == 2 { 0.8 } else { 0.0 },
            note_pitch: (i % 7) as f32 / 7.0,
            noise: (i as f32 / 90.0).min(1.0),
            bpm: 120.0,
            music_time: f64::from(t) * 1.2,
            silence: 0.0,
            energy_left: 0.6,
            energy_right: 0.5,
            balance: -0.1,
            width: 0.3,
        },
        sequence: u64::from(i),
    }
}

pub(crate) fn info(i: u32, transparent: bool) -> FrameInfo {
    FrameInfo {
        time: f64::from(i) / 60.0,
        delta: 1.0 / 60.0,
        width: 0,
        height: 0,
        opacity: 1.0,
        transparent,
        backdrop: 0.0,
        background_opacity: 1.0,
    }
}

/// Render frames `from..to` and return the last image.
fn run(off: &mut OfflineRenderer, from: u32, to: u32, transparent: bool) -> RgbaImage {
    let mut img = RgbaImage::new(1, 1);
    for i in from..to {
        img = off.render_frame(&synth_frame(i), &info(i, transparent)).unwrap();
    }
    img
}

pub(crate) fn save_debug(img: &RgbaImage, name: &str) {
    if let Ok(dir) = std::env::var("SONOLUX_TEST_OUT") {
        let _ = std::fs::create_dir_all(&dir);
        img.save_png(&std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
    }
}

pub(crate) fn builtin() -> PresetLibrary {
    let lib = PresetLibrary::builtin();
    assert!(lib.errors().is_empty(), "broken built-in presets: {:#?}", lib.errors());
    lib
}

#[test]
fn every_builtin_preset_compiles_and_renders() {
    let lib = builtin();
    let ids: Vec<(String, bool)> = lib.iter().map(|p| (p.id().to_owned(), p.manifest.transparent)).collect();
    assert!(ids.iter().any(|(id, _)| id == "bars") && ids.iter().any(|(id, _)| id == "wave"));
    let Some(mut off) = offline(lib) else { return };
    off.resize(96, 54).unwrap();
    for (id, transparent) in ids {
        off.renderer().set_preset(&id, Transition::Cut).unwrap_or_else(|e| panic!("{e}"));
        let img = run(&mut off, 0, 20, transparent);
        save_debug(&img, &format!("preset-{id}"));
        let scene = off.renderer().read_scene();
        assert!(scene.iter().all(|v| v.is_finite()), "{id}: non-finite HDR output");
        assert!(
            img.data.as_chunks::<4>().0.iter().any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0),
            "{id}: black output"
        );
        if transparent {
            let alphas: Vec<u8> = img.data.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
            assert!(alphas.contains(&0), "{id}: transparent preset covers every pixel");
            assert!(alphas.iter().any(|&a| a > 0), "{id}: transparent preset draws nothing");
            assert!(
                img.data.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]),
                "{id}: not premultiplied"
            );
        }
        save_debug(&img, &format!("preset-{id}"));
    }
}

#[test]
fn backdrop_adds_a_premultiplied_dark_halo() {
    let Some(mut off) = offline(builtin()) else { return };
    off.resize(192, 108).unwrap();
    off.renderer().set_preset("mandala", Transition::Cut).unwrap();
    let plain = run(&mut off, 0, 10, true);
    let mut with = plain.clone();
    for i in 10..11 {
        let info = FrameInfo { backdrop: 0.8, ..info(i, true) };
        with = off.render_frame(&synth_frame(i), &info).unwrap();
    }
    let covered = |img: &RgbaImage| img.data.as_chunks::<4>().0.iter().filter(|p| p[3] > 8).count();
    assert!(covered(&with) > covered(&plain) * 3 / 2, "the halo should add dark, translucent area");
    assert!(
        with.data.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]),
        "not premultiplied"
    );
    // Opaque surfaces ignore it.
    let opaque = FrameInfo { backdrop: 0.8, ..info(12, false) };
    let img = off.render_frame(&synth_frame(12), &opaque).unwrap();
    assert!(img.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
}

#[test]
fn params_change_output() {
    let Some(mut off) = offline(builtin()) else { return };
    off.renderer().set_preset("bars", Transition::Cut).unwrap();
    let a = run(&mut off, 0, 5, true);
    off.renderer().set_param("bars", ParamValue::Int(12)).unwrap();
    let b = run(&mut off, 5, 10, true);
    assert_ne!(a.data, b.data);
    assert_eq!(off.renderer().param("bars"), Some(&ParamValue::Int(12)));
    assert!(off.renderer().params().contains(&("bars".to_owned(), ParamValue::Int(12))));
    // Values are clamped to the declared range and type-checked.
    off.renderer().set_param("bars", ParamValue::Int(100_000)).unwrap();
    assert_eq!(off.renderer().param("bars"), Some(&ParamValue::Int(256)));
    assert!(matches!(
        off.renderer().set_param("bars", ParamValue::Text("many".into())),
        Err(RenderError::InvalidParam(_))
    ));
    assert!(matches!(
        off.renderer().set_param("nope", ParamValue::Int(1)),
        Err(RenderError::UnknownParam { .. })
    ));
}

const FEEDBACK: &str = r#"
    id = "feedback"
    name = "Feedback"
    description = "Accumulates 0.125 per frame"
    [[buffer]]
    id = "acc"
    scale = 0.5
    format = "rgba32f"
    persistent = true
    [[buffer]]
    id = "tmp"
    size = [4, 4]
    [[pass]]
    name = "accumulate"
    fragment = "acc.frag"
    target = "acc"
    inputs = ["acc"]
    [[pass]]
    name = "scratch"
    fragment = "tmp.frag"
    target = "tmp"
    blend = "add"
    [[pass]]
    name = "show"
    fragment = "show.frag"
    inputs = ["acc", "tmp"]
"#;

fn feedback_library() -> PresetLibrary {
    let files = BTreeMap::from([
        ("acc.frag".to_owned(), "void main() { fragColor = texture(acc, vUv) + vec4(0.125); }\n".to_owned()),
        ("tmp.frag".to_owned(), "void main() { fragColor = vec4(0.25); }\n".to_owned()),
        (
            "show.frag".to_owned(),
            "void main() { fragColor = vec4(texture(acc, vUv).r, texture(tmp, vec2(0.5)).r, 0.0, 1.0); }\n"
                .to_owned(),
        ),
    ]);
    let mut lib = PresetLibrary::empty();
    lib.insert(Preset::from_parts("feedback", FEEDBACK, files, PresetOrigin::Builtin).unwrap());
    lib
}

#[test]
fn ping_pong_accumulates_and_clears_follow_the_contract() {
    let Some(mut off) = offline(feedback_library()) else { return };
    off.resize(32, 16).unwrap();
    off.renderer().set_preset("feedback", Transition::Cut).unwrap();
    for frame in 1..=6u32 {
        run(&mut off, frame, frame + 1, false);
        let scene = off.renderer().read_scene();
        // Persistent ping-pong buffer accumulates; the non-persistent buffer
        // is cleared once per frame, so additive blending does not pile up.
        assert_eq!(scene[0], 0.125 * frame as f32, "acc after {frame} frames");
        assert_eq!(scene[1], 0.25, "tmp after {frame} frames");
    }
    // Resizing keeps persistent contents (rescaled) and keeps accumulating.
    off.resize(64, 40).unwrap();
    let img = run(&mut off, 7, 8, false);
    assert_eq!((img.width, img.height), (64, 40));
    let scene = off.renderer().read_scene();
    assert_eq!(scene.len(), 64 * 40 * 4);
    assert_eq!(scene[0], 0.875);
    // 0.875 is above the composite's 0.8 knee, so it is gently rolled off.
    assert!((215..=223).contains(&img.pixel(32, 20)[0]), "{:?}", img.pixel(32, 20));
}

#[test]
fn repeat_runs_a_pass_n_times_with_ping_pong() {
    // `acc` steps 3 times per frame; `tmp` adds uRepeatIndex + 1 over 4
    // runs (1 + 2 + 3 + 4 = 10) into a buffer cleared once per frame.
    let manifest = FEEDBACK
        .replace("inputs = [\"acc\"]\n", "inputs = [\"acc\"]\n    repeat = 3\n")
        .replace("blend = \"add\"\n", "blend = \"add\"\n    repeat = 4\n")
        .replace("format = \"rgba32f\"\n    persistent = true\n    [[buffer]]\n    id = \"tmp\"\n", "format = \"rgba32f\"\n    persistent = true\n    [[buffer]]\n    id = \"tmp\"\n    format = \"rgba32f\"\n");
    assert_eq!(manifest.matches("repeat").count(), 2, "{manifest}");
    let files = BTreeMap::from([
        ("acc.frag".to_owned(), "void main() { fragColor = texture(acc, vUv) + vec4(0.125); }\n".to_owned()),
        (
            "tmp.frag".to_owned(),
            "void main() { fragColor = vec4(float(uRepeatIndex + 1) / float(uRepeatCount * 16)); }\n"
                .to_owned(),
        ),
        (
            "show.frag".to_owned(),
            "void main() { fragColor = vec4(texture(acc, vUv).r, texture(tmp, vec2(0.5)).r, 0.0, 1.0); }\n"
                .to_owned(),
        ),
    ]);
    let mut lib = PresetLibrary::empty();
    lib.insert(Preset::from_parts("feedback", &manifest, files, PresetOrigin::Builtin).unwrap());
    let Some(mut off) = offline(lib) else { return };
    off.resize(32, 16).unwrap();
    off.renderer().set_preset("feedback", Transition::Cut).unwrap();
    for frame in 1..=2u32 {
        run(&mut off, frame, frame + 1, false);
        let scene = off.renderer().read_scene();
        assert_eq!(scene[0], 0.375 * frame as f32, "acc after {frame} frames");
        assert_eq!(scene[1], 10.0 / 64.0, "tmp: four runs, cleared once per frame");
    }
}

#[test]
fn long_running_presets_refresh_and_music_rate_is_measured() {
    let manifest = "id = \"clock\"\nname = \"Clock\"\ndescription = \"d\"\n\
                    [[param]]\nid = \"k\"\nlabel = \"K\"\nkind = \"float\"\ndefault = 1.0\nmax = 9.0\n\
                    [[pass]]\nfragment = \"main.frag\"\n";
    let files = BTreeMap::from([(
        "main.frag".to_owned(),
        "void main() { fragColor = vec4(uTime, uMusicRate, p_k, 1.0); }\n".to_owned(),
    )]);
    let mut lib = PresetLibrary::empty();
    lib.insert(Preset::from_parts("clock", manifest, files, PresetOrigin::Builtin).unwrap());
    let Some(mut off) = offline(lib) else { return };
    let mut s = off.renderer().settings().clone();
    s.refresh_after = Duration::from_secs(1);
    off.renderer().set_settings(s);
    off.renderer().set_preset("clock", Transition::Cut).unwrap();
    off.renderer().set_param("k", ParamValue::Float(3.0)).unwrap();
    // synth_frame's music time runs at 1.2x, so uMusicTime reaches 1 s first.
    run(&mut off, 0, 45, false);
    let scene = off.renderer().read_scene();
    assert!((scene[1] - 1.2).abs() < 0.01, "uMusicRate = {}", scene[1]);
    assert!(!off.renderer().in_transition());
    run(&mut off, 45, 60, false);
    assert!(off.renderer().in_transition(), "refreshed after 1 s of music time");
    assert_eq!(off.renderer().current_preset(), "clock");
    let scene = off.renderer().read_scene();
    assert!(scene[0] < 0.25, "the fresh copy's uTime restarted: {}", scene[0]);
    assert_eq!(scene[2], 3.0, "parameters are kept");
}

#[test]
fn present_shows_the_last_frame_without_advancing() {
    let mut lib = builtin();
    lib.insert(feedback_library().get("feedback").unwrap().as_ref().clone());
    let Some(mut off) = offline(lib) else { return };
    off.resize(48, 24).unwrap();
    // A fresh renderer has no frame yet: present renders one instead of
    // leaving the target undefined.
    off.renderer().set_preset("bars", Transition::Cut).unwrap();
    off.present(&synth_frame(0), &info(0, true)).unwrap();
    let mut img = RgbaImage::new(1, 1);
    off.read_image(&mut img).unwrap();
    assert!(img.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0), "first present draws a frame");

    // Grain changes every frame, so an identical re-present proves the
    // frozen pattern; the feedback buffer proves no pass ran.
    let mut s = off.renderer().settings().clone();
    s.post.grain = Some(0.8);
    off.renderer().set_settings(s);
    off.renderer().set_preset("feedback", Transition::Cut).unwrap();
    let last = run(&mut off, 1, 4, false);
    for _ in 0..3 {
        off.present(&synth_frame(99), &info(99, false)).unwrap();
        off.read_image(&mut img).unwrap();
        assert_eq!(img.data, last.data, "present repeats the last frame exactly");
    }
    assert_eq!(off.renderer().read_scene()[0], 0.125 * 3.0, "no preset pass ran");
    run(&mut off, 4, 5, false);
    assert_eq!(off.renderer().read_scene()[0], 0.125 * 4.0, "rendering resumes where it was");

    // A resize while paused scales the frozen frame to the new size.
    off.resize(96, 40).unwrap();
    off.present(&synth_frame(99), &info(99, false)).unwrap();
    off.read_image(&mut img).unwrap();
    assert_eq!((img.width, img.height), (96, 40));
    assert!(img.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "opaque output");
    assert!(img.pixel(48, 20)[0] > 100, "frozen picture shown: {:?}", img.pixel(48, 20));

    // In the middle of a transition the frozen frame is the mix.
    off.renderer().set_preset("bars", Transition::Crossfade(Duration::from_secs(1))).unwrap();
    let mid = run(&mut off, 5, 15, true);
    off.present(&synth_frame(99), &info(99, true)).unwrap();
    off.read_image(&mut img).unwrap();
    assert_eq!(img.data, mid.data);
    assert!(off.renderer().in_transition());
}

#[test]
fn render_scale_and_resize() {
    let mut lib = builtin();
    lib.insert(feedback_library().get("feedback").unwrap().as_ref().clone());
    let Some(mut off) = offline(lib) else { return };
    let mut settings = off.renderer().settings().clone();
    settings.render_scale = 0.5;
    off.renderer().set_settings(settings);
    off.renderer().set_preset("bars", Transition::Cut).unwrap();
    for (w, h) in [(80, 40), (160, 90), (33, 17)] {
        off.resize(w, h).unwrap();
        let img = run(&mut off, 0, 3, true);
        assert_eq!((img.width, img.height), (w, h));
        assert!(img.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0), "{w}x{h}: nothing drawn");
        let scene = off.renderer().read_scene();
        let expect = (w as f32 * 0.5).round() as usize * (h as f32 * 0.5).round() as usize * 4;
        assert_eq!(scene.len(), expect, "{w}x{h}: preset output follows render_scale");
    }
}

#[test]
fn failed_set_preset_keeps_the_previous_one() {
    let mut lib = builtin();
    lib.insert(broken("void main() { fragColor = vec4(oops); }\n", ""));
    let Some(mut off) = offline(lib) else { return };
    off.renderer().set_preset("bars", Transition::Cut).unwrap();
    let before = run(&mut off, 0, 3, true);
    assert!(off.renderer().set_preset("broken", Transition::Crossfade(Duration::from_secs(1))).is_err());
    assert!(matches!(
        off.renderer().set_preset("missing", Transition::Cut),
        Err(RenderError::UnknownPreset(_))
    ));
    assert_eq!(off.renderer().current_preset(), "bars");
    assert!(!off.renderer().in_transition());
    let after = run(&mut off, 3, 6, true);
    assert!(after.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    assert_eq!(before.width, after.width);
}

#[test]
fn transitions_complete() {
    let Some(mut off) = offline(builtin()) else { return };
    off.resize(160, 90).unwrap();
    for (n, transition) in
        [Transition::Crossfade(Duration::from_millis(500)), Transition::Dissolve(Duration::from_millis(500))]
            .into_iter()
            .enumerate()
    {
        off.renderer().set_preset("bars", Transition::Cut).unwrap();
        let start = run(&mut off, 0, 10, true);
        off.renderer().set_preset("wave", transition).unwrap();
        assert!(off.renderer().in_transition());
        assert_eq!(off.renderer().current_preset(), "wave");
        let mid = run(&mut off, 10, 25, true);
        assert!(off.renderer().in_transition(), "still blending at 250 ms");
        save_debug(&mid, &format!("transition-{n}-mid"));
        let end = run(&mut off, 25, 45, true);
        assert!(!off.renderer().in_transition(), "{transition:?} finished");
        assert_ne!(mid.data, start.data);
        assert_ne!(mid.data, end.data);
    }
    // A cut ends any running transition at once.
    off.renderer().set_preset("bars", Transition::Crossfade(Duration::from_secs(5))).unwrap();
    off.renderer().set_preset("wave", Transition::Cut).unwrap();
    assert!(!off.renderer().in_transition());
}

#[test]
fn osd_and_post_effects_draw() {
    let Some(mut off) = offline(builtin()) else { return };
    off.resize(320, 180).unwrap();
    off.renderer().set_preset("wave", Transition::Cut).unwrap();
    let plain = run(&mut off, 0, 3, false);
    off.renderer().show_osd("Wave", "Sonolux", Duration::from_secs(3));
    let with_text = run(&mut off, 3, 40, false);
    save_debug(&with_text, "osd");
    // Text lives in the bottom-left corner.
    let bright = |img: &RgbaImage| {
        let mut n = 0;
        for y in 130..175 {
            for x in 5..120 {
                if img.pixel(x, y)[1] > 150 {
                    n += 1;
                }
            }
        }
        n
    };
    assert!(bright(&with_text) > bright(&plain) + 20, "OSD text visible");
    off.renderer().hide_osd();
    assert!(!off.renderer().osd_visible());

    // Vignette darkens corners in opaque mode; grain/aberration/saturation run.
    let mut s = off.renderer().settings().clone();
    s.post.vignette = Some(1.0);
    s.post.grain = Some(0.5);
    s.post.chromatic_aberration = Some(0.5);
    s.post.saturation = 1.4;
    off.renderer().set_settings(s);
    let graded = run(&mut off, 40, 43, false);
    assert_ne!(graded.data, plain.data);
    save_debug(&graded, "post");
}

#[test]
fn destroy_releases_gl_objects() {
    let Some(mut off) = offline(builtin()) else { return };
    off.renderer().set_preset("bars", Transition::Cut).unwrap();
    off.renderer().show_osd("Bars", "", Duration::from_secs(2));
    run(&mut off, 0, 3, true);
    off.renderer().set_preset("wave", Transition::Dissolve(Duration::from_secs(1))).unwrap();
    run(&mut off, 3, 5, true);
    let gl = off.gl().clone();
    let count = |gl: &glow::Context| {
        let mut n = 0;
        for i in 1..512u32 {
            let name = std::num::NonZeroU32::new(i).unwrap();
            // SAFETY: test-only queries on the current context.
            unsafe {
                n += usize::from(gl.is_texture(glow::NativeTexture(name)));
                n += usize::from(gl.is_program(glow::NativeProgram(name)));
                n += usize::from(gl.is_framebuffer(glow::NativeFramebuffer(name)));
                n += usize::from(gl.is_buffer(glow::NativeBuffer(name)));
            }
        }
        n
    };
    let before = count(&gl);
    off.renderer().destroy();
    let after = count(&gl);
    // Only the offline target (texture + framebuffer) remains.
    assert!(before > 20, "{before} objects while rendering");
    assert_eq!(after, 2, "objects left after destroy");
    assert!(matches!(off.renderer().set_preset("bars", Transition::Cut), Err(RenderError::Destroyed)));
}

// --- No per-frame allocations ---------------------------------------------------

mod alloc_counter {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }

    /// Counts Rust heap allocations per thread (driver mallocs are not seen).
    pub struct Counting;

    // SAFETY: forwards to the system allocator unchanged.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = COUNT.try_with(|c| c.set(c.get() + 1));
            // SAFETY: same contract as the caller's.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: same contract as the caller's.
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let _ = COUNT.try_with(|c| c.set(c.get() + 1));
            // SAFETY: same contract as the caller's.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    pub fn count() -> usize {
        COUNT.with(Cell::get)
    }
}

#[global_allocator]
static ALLOCATOR: alloc_counter::Counting = alloc_counter::Counting;

#[test]
fn steady_state_rendering_does_not_allocate() {
    let Some(mut off) = offline(builtin()) else { return };
    off.resize(64, 36).unwrap();
    let audio: Vec<AudioFrame> = (0..40).map(synth_frame).collect();
    for (preset, transition) in
        [("bars", Transition::Cut), ("wave", Transition::Dissolve(Duration::from_secs(10)))]
    {
        off.renderer().set_preset(preset, transition).unwrap();
        off.renderer().show_osd("Title", "Subtitle", Duration::from_secs(30));
        for (i, a) in audio.iter().enumerate().take(10) {
            off.render(a, &info(i as u32, true)).unwrap();
        }
        let before = alloc_counter::count();
        for (i, a) in audio.iter().enumerate().skip(10) {
            off.render(a, &info(i as u32, true)).unwrap();
        }
        let n = alloc_counter::count() - before;
        assert_eq!(n, 0, "{preset}: {n} heap allocations in 30 steady-state frames");
    }
    assert!(off.renderer().in_transition(), "measured while a transition and the OSD were active");
}
