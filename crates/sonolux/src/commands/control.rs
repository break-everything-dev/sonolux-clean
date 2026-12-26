//! Control verbs: talk to the running daemon over IPC and print the result.

use std::io::IsTerminal;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use sonolux_core::config::{Anchor, BackgroundFit, Config, GpuMode, InstanceConfig, Layer, Mode};
use sonolux_core::config_edit::ConfigEditor;
use sonolux_core::ipc::{
    AudioState, Client, ErrorKind, Event, GraphicsStatus, InstanceStatus, IpcError, PaletteInfo, PresetInfo,
    Request, Response, StatusInfo,
};
use sonolux_core::output::OutputInfo;
use sonolux_core::palette::Rgb;
use sonolux_core::preset::ParamKind;

use super::{config_path, socket_path, ExitError, EXIT_NOT_RUNNING};
use crate::cli::{FullscreenArgs, GlobalArgs, ListKind, StartArgs, SubscribeArgs};
use crate::table::{printable, terminal_width, Table};

/// Message shown when no daemon answers.
pub fn not_running_message(path: &Path) -> String {
    let what = if std::fs::symlink_metadata(path).is_ok() {
        format!("nothing answers on {}", path.display())
    } else {
        format!("no socket at {}", path.display())
    };
    #[cfg(windows)]
    let hint: Option<String> = None;
    #[cfg(unix)]
    let hint = super::login::not_running_hint();
    match hint {
        Some(hint) => format!("the Sonolux daemon is not running ({what}).\n{hint}"),
        None => format!(
            "the Sonolux daemon is not running ({what}).\n\
             Start it with `sonolux daemon` or `sonolux service enable`."
        ),
    }
}

/// Connect to the daemon, turning "not running" into a friendly exit error.
pub fn connect(global: &GlobalArgs) -> Result<Client> {
    let path = socket_path(global);
    Client::connect(&path).map_err(|e| match e {
        IpcError::NotRunning(_) => ExitError::new(EXIT_NOT_RUNNING, not_running_message(&path)).into(),
        other => anyhow!(other).context(format!("cannot connect to {}", path.display())),
    })
}

/// Send one request; daemon-side errors become plain messages. Every string
/// in the answer is made [`printable`] before anything prints it.
pub fn request(client: &mut Client, req: Request) -> Result<Response> {
    client.request(req).map(sanitize).map_err(|e| match e {
        IpcError::Remote { kind, message } => RemoteError { kind, message: printable(&message) }.into(),
        other => anyhow!(other),
    })
}

/// The daemon refused a request (kept typed for `--json` error output).
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct RemoteError {
    /// Category.
    pub kind: ErrorKind,
    /// Message for humans.
    pub message: String,
}

/// Replace control characters in every string of `value` (see [`printable`]).
pub fn sanitize<T: serde::Serialize + serde::de::DeserializeOwned>(value: T) -> T {
    fn walk(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) if s.chars().any(char::is_control) => *s = printable(s),
            serde_json::Value::Array(a) => a.iter_mut().for_each(walk),
            serde_json::Value::Object(o) => o.values_mut().for_each(walk),
            _ => {}
        }
    }
    let Ok(mut json) = serde_json::to_value(&value) else { return value };
    walk(&mut json);
    serde_json::from_value(json).unwrap_or(value)
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Run a simple command that answers `Ok`, then report the affected instances.
pub fn simple(global: &GlobalArgs, req: Request, instance: Option<&str>, report: Report) -> Result<()> {
    let mut client = connect(global)?;
    let response = request(&mut client, req)?;
    if global.quiet {
        return Ok(());
    }
    if report == Report::Nothing {
        if global.json {
            print_json(&response)?;
        }
        return Ok(());
    }
    let Response::Instances(all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    let affected: Vec<&InstanceStatus> =
        all.iter().filter(|i| instance.is_none_or(|name| i.name == name)).collect();
    if global.json {
        return print_json(&affected);
    }
    let presets = if report == Report::Preset { preset_names(&mut client) } else { Vec::new() };
    let note = targeting_note(instance, &affected);
    for inst in affected {
        let line = match report {
            Report::Preset => {
                let name = presets.iter().find(|(id, _)| *id == inst.preset).map_or("", |(_, n)| n.as_str());
                format!("{}: {} ({})", inst.name, name, inst.preset)
            }
            Report::Pause => format!("{}: {}", inst.name, if inst.paused { "paused" } else { "playing" }),
            Report::Palette => format!("{}: palette {}", inst.name, inst.palette),
            Report::Opacity => format!("{}: opacity {:.2}", inst.name, inst.opacity),
            Report::Layer => match inst.layer {
                Some(layer) => format!("{}: {}", inst.name, layer.describe()),
                None => continue,
            },
            Report::Params => {
                let params: Vec<String> = inst.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
                format!("{}: {} {}", inst.name, inst.preset, params.join(" "))
            }
            Report::Nothing => continue,
        };
        println!("{line}");
    }
    if let Some(note) = note {
        eprintln!("{note}");
    }
    Ok(())
}

/// `next`, `prev`, `random` and `set`: switch (and with `keep`, keep the
/// new one), then save what is kept for instances from the config file.
pub fn switch(global: &GlobalArgs, req: Request, instance: Option<&str>, keep: bool) -> Result<()> {
    let mut client = connect(global)?;
    request(&mut client, req)?;
    if keep {
        request(&mut client, Request::Keep { instance: instance.map(str::to_owned), keep: true })?;
    }
    let Response::Instances(all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    let affected: Vec<&InstanceStatus> =
        all.iter().filter(|i| instance.is_none_or(|name| i.name == name)).collect();
    save_kept(global, &affected)?;
    if global.quiet {
        return Ok(());
    }
    if global.json {
        return print_json(&affected);
    }
    let presets = preset_names(&mut client);
    for inst in &affected {
        let kept = if inst.kept { ", kept" } else { "" };
        println!("{}: {}{kept}", inst.name, preset_label(inst, &presets));
    }
    if let Some(note) = targeting_note(instance, &affected) {
        eprintln!("{note}");
    }
    Ok(())
}

/// `sonolux keep`: keep what each instance shows (or with `off`, let the
/// playlist rotate again), and remember it for instances from the config file.
pub fn keep(global: &GlobalArgs, off: bool, instance: Option<&str>) -> Result<()> {
    let mut client = connect(global)?;
    request(&mut client, Request::Keep { instance: instance.map(str::to_owned), keep: !off })?;
    let Response::Instances(all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    let affected: Vec<&InstanceStatus> =
        all.iter().filter(|i| instance.is_none_or(|name| i.name == name)).collect();
    let saved = save_kept(global, &affected)?;
    if global.quiet {
        return Ok(());
    }
    if global.json {
        return print_json(&affected);
    }
    let presets = preset_names(&mut client);
    for inst in &affected {
        if inst.kept {
            println!("{}: keeping {}", inst.name, preset_label(inst, &presets));
        } else {
            println!("{}: {}, the playlist changes it again", inst.name, preset_label(inst, &presets));
        }
    }
    if !saved.is_empty() {
        println!("Saved in {}.", super::pretty_path(&config_path(global)));
    }
    if let Some(note) = targeting_note(instance, &affected) {
        eprintln!("{note}");
    }
    Ok(())
}

/// "Aurora (aurora)", or "(no preset)".
fn preset_label(inst: &InstanceStatus, presets: &[(String, String)]) -> String {
    if inst.preset.is_empty() {
        return "(no preset)".to_owned();
    }
    match presets.iter().find(|(id, _)| *id == inst.preset) {
        Some((_, name)) => format!("{name} ({})", inst.preset),
        None => inst.preset.clone(),
    }
}

/// Write each instance's kept preset (or its absence) into the config file,
/// for the instances defined there; returns their names. Others (started on
/// demand, wallpaper streams) keep it only while they run.
fn save_kept(global: &GlobalArgs, instances: &[&InstanceStatus]) -> Result<Vec<String>> {
    let path = config_path(global);
    let Ok(mut editor) = ConfigEditor::load(&path) else {
        return Ok(Vec::new()); // an unreadable file is reported by the daemon
    };
    let configured = editor.edited.effective_instances();
    let mut saved = Vec::new();
    for inst in instances {
        let Some(cfg) = configured.iter().find(|c| c.name == inst.name) else { continue };
        let want = inst.kept.then(|| inst.preset.clone()).filter(|p| !p.is_empty());
        if cfg.preset != want && editor.set_kept_preset(&inst.name, want) {
            saved.push(inst.name.clone());
        }
    }
    if !saved.is_empty() {
        editor.save().map_err(|e| anyhow!("cannot save {}: {e}", super::pretty_path(&path)))?;
    }
    Ok(saved)
}

/// `sonolux layer` without a value: where each desktop visualizer sits.
pub fn layer_show(global: &GlobalArgs, instance: Option<&str>) -> Result<()> {
    let mut client = connect(global)?;
    let Response::Instances(all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    if let Some(name) = instance {
        match all.iter().find(|i| i.name == name) {
            None => return Err(anyhow!("no instance named {name:?} (see `sonolux list instances`)")),
            Some(i) if i.mode != Mode::Desktop => {
                return Err(anyhow!("{name:?} is a window: windows and full screen stack like any window"))
            }
            Some(_) => {}
        }
    }
    let shown: Vec<&InstanceStatus> =
        all.iter().filter(|i| instance.is_none_or(|n| i.name == n)).filter(|i| i.layer.is_some()).collect();
    if global.json {
        let out: Vec<_> =
            shown.iter().map(|i| serde_json::json!({ "instance": i.name, "layer": i.layer })).collect();
        return print_json(&out);
    }
    if shown.is_empty() {
        println!("No desktop visualizer is running (windows and full screen stack like any window).");
    }
    for i in shown {
        let layer = i.layer.unwrap_or_default();
        println!("{}: {} (layer = \"{layer}\")", i.name, layer.describe());
    }
    Ok(())
}

/// What `sonolux background` is given, as the daemon and the config file
/// get it: `wallpaper`, or a checked image path (`~/...` under the home
/// folder). The desktop wallpaper is looked up here too, so a desktop
/// without one is reported right away.
pub fn background_source(given: &str) -> Result<String> {
    let given = given.trim();
    if crate::background::is_desktop_wallpaper(given) {
        let path = crate::background::desktop_wallpaper().map_err(|e| anyhow!(e))?;
        crate::background::probe(&path).map_err(|e| anyhow!("your desktop wallpaper: {e}"))?;
        return Ok(sonolux_core::config::DESKTOP_WALLPAPER.to_owned());
    }
    let path = crate::background::expand(given).map_err(|e| anyhow!(e))?;
    let path = std::path::absolute(&path).with_context(|| format!("cannot use {given}"))?;
    let path = if path.is_dir() {
        crate::background::resolve(&path.to_string_lossy()).map_err(|e| anyhow!(e))?
    } else {
        path
    };
    if !path.exists() {
        return Err(anyhow!("{} does not exist", path.display()));
    }
    crate::background::probe(&path).map_err(|e| anyhow!(e))?;
    Ok(super::pretty_path(&path))
}

/// `sonolux background`: set (or show) instances' background picture.
/// Running instances change at once; configured ones are saved too.
pub fn background(
    global: &GlobalArgs,
    image: Option<&str>,
    fit: Option<BackgroundFit>,
    instance: Option<&str>,
) -> Result<()> {
    let mut client = connect(global)?;
    let Response::Instances(all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    let path = config_path(global);
    let mut editor = ConfigEditor::load(&path).ok();
    let configured: Vec<InstanceConfig> =
        editor.as_ref().map(|e| e.edited.effective_instances()).unwrap_or_default();
    let running: Vec<&InstanceStatus> = all.iter().filter(|i| instance.is_none_or(|n| i.name == n)).collect();
    let saved_only = instance.filter(|n| running.is_empty() && configured.iter().any(|c| c.name == *n));
    if let Some(name) = instance {
        if running.is_empty() && saved_only.is_none() {
            return Err(anyhow!("no instance named {name:?} (see `sonolux list instances`)"));
        }
    }
    if image.is_none() && fit.is_none() {
        return background_show(
            global,
            &running,
            saved_only.and_then(|n| configured.iter().find(|c| c.name == n)),
        );
    }
    if running.is_empty() && saved_only.is_none() {
        return Err(anyhow!("nothing is running; start Sonolux first"));
    }
    // Some(None) removes the picture; None keeps each instance's.
    let wanted: Option<Option<String>> = match image {
        None => None,
        Some(s) if ["none", "off", ""].contains(&s.trim().to_ascii_lowercase().as_str()) => Some(None),
        Some(s) => Some(Some(background_source(s)?)),
    };
    for inst in &running {
        let new = wanted.clone().unwrap_or_else(|| inst.background.as_ref().map(|(i, _)| i.clone()));
        let response = request(
            &mut client,
            Request::SetBackground { instance: Some(inst.name.clone()), image: new, fit },
        )?;
        if let Response::Error { message, .. } = response {
            return Err(anyhow!("{}: {message}", inst.name));
        }
    }
    // Keep it for configured instances.
    let mut saved = Vec::new();
    if let Some(editor) = &mut editor {
        let names: Vec<String> = match saved_only {
            Some(n) => vec![n.to_owned()],
            None => running.iter().map(|i| i.name.clone()).collect(),
        };
        for name in names {
            let Some(cfg) = configured.iter().find(|c| c.name == name) else { continue };
            let new = wanted.clone().unwrap_or_else(|| cfg.background_image.clone());
            if editor.set_background(&name, new, fit) {
                saved.push(name);
            }
        }
        editor.save().map_err(|e| anyhow!("{e}"))?;
    }
    if global.quiet {
        return Ok(());
    }
    let Response::Instances(all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    let affected: Vec<&InstanceStatus> =
        all.iter().filter(|i| instance.is_none_or(|n| i.name == n)).collect();
    let saved_cfg = saved_only
        .and_then(|n| editor.as_ref()?.edited.effective_instances().into_iter().find(|c| c.name == n));
    background_show(global, &affected, saved_cfg.as_ref())?;
    if !global.json {
        if let Some(note) = targeting_note(instance, &affected) {
            eprintln!("note: {note}");
        }
        if saved_only.is_some() {
            println!("Saved in {}; it shows when that instance starts.", super::pretty_path(&path));
        }
    }
    Ok(())
}

fn background_line(image: Option<&str>, fit: BackgroundFit) -> String {
    match image {
        None => "no background picture".to_owned(),
        Some(i) if crate::background::is_desktop_wallpaper(i) => format!("your desktop wallpaper ({fit})"),
        Some(i) => format!("{} ({fit})", printable(i)),
    }
}

fn background_show(
    global: &GlobalArgs,
    running: &[&InstanceStatus],
    saved: Option<&InstanceConfig>,
) -> Result<()> {
    if global.json {
        let mut out: Vec<_> = running
            .iter()
            .map(|i| {
                serde_json::json!({
                    "instance": i.name,
                    "image": i.background.as_ref().map(|(img, _)| img),
                    "fit": i.background.as_ref().map(|(_, f)| f),
                    "error": i.background_error,
                })
            })
            .collect();
        if let Some(c) = saved {
            out.push(serde_json::json!({
                "instance": c.name, "image": c.background_image, "fit": c.background_fit,
                "error": null, "running": false,
            }));
        }
        return print_json(&out);
    }
    if running.is_empty() && saved.is_none() {
        println!("Nothing is running.");
    }
    for i in running {
        let (image, fit) = match &i.background {
            Some((image, fit)) => (Some(image.as_str()), *fit),
            None => (None, BackgroundFit::default()),
        };
        println!("{}: {}", i.name, background_line(image, fit));
        if let Some(e) = &i.background_error {
            println!("  cannot show it: {}", printable(e));
        }
    }
    if let Some(c) = saved {
        println!(
            "{} (not running): {}",
            c.name,
            background_line(c.background_image.as_deref(), c.background_fit)
        );
    }
    Ok(())
}

/// The reminder printed when a command without `-i` changed several instances.
pub fn targeting_note(instance: Option<&str>, affected: &[&InstanceStatus]) -> Option<String> {
    if instance.is_some() || affected.len() < 2 {
        return None;
    }
    let names: Vec<&str> = affected.iter().map(|i| i.name.as_str()).collect();
    Some(format!("applied to {} instances ({}); use -i NAME to pick one", affected.len(), names.join(", ")))
}

/// The running instances a command is about, and the presets they show.
fn affected(global: &GlobalArgs, instance: Option<&str>) -> Result<(Vec<InstanceStatus>, Vec<PresetInfo>)> {
    let mut client = connect(global)?;
    let Response::Instances(mut all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    if let Some(name) = instance {
        all.retain(|i| i.name == name);
        if all.is_empty() {
            return Err(anyhow!("no instance named {name:?} (see `sonolux list instances`)"));
        }
    }
    if all.is_empty() {
        return Err(anyhow!("no visualizer is running"));
    }
    let Response::Presets(presets) = request(&mut client, Request::ListPresets)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    Ok((all, presets))
}

/// `sonolux param --reset [NAME]`: back to the visualization's own defaults.
pub fn param_reset(global: &GlobalArgs, name: Option<&str>, instance: Option<&str>) -> Result<()> {
    let (all, presets) = affected(global, instance)?;
    let mut client = connect(global)?;
    for inst in &all {
        let specs = presets.iter().find(|p| p.id == inst.preset).map(|p| p.params.as_slice()).unwrap_or(&[]);
        let wanted: Vec<_> = specs.iter().filter(|s| name.is_none_or(|n| s.id == n)).collect();
        if let (Some(n), true) = (name, wanted.is_empty()) {
            return Err(anyhow!("{} has no parameter {n:?} (see `sonolux param --list`)", inst.preset));
        }
        for spec in wanted {
            let req = Request::SetParam {
                instance: Some(inst.name.clone()),
                name: spec.id.clone(),
                value: spec.default.clone(),
            };
            request(&mut client, req)?;
        }
    }
    let ping = Request::Ping; // the values are read back by the report
    simple(global, ping, instance, Report::Params)
}

/// `sonolux param --save`: use the values shown now whenever this
/// visualization plays (`[presets.<id>]`), like the control panel's "Save as
/// default".
pub fn param_save(global: &GlobalArgs, instance: Option<&str>) -> Result<()> {
    let (all, presets) = affected(global, instance)?;
    let path = config_path(global);
    let mut editor = ConfigEditor::load(&path).map_err(|e| anyhow!("{e}"))?;
    let mut saved: Vec<&str> = Vec::new();
    for inst in &all {
        if saved.contains(&inst.preset.as_str()) {
            return Err(anyhow!("several instances show {}; use -i NAME to pick one", inst.preset));
        }
        let Some(preset) = presets.iter().find(|p| p.id == inst.preset) else { continue };
        let changed: Vec<_> = inst
            .params
            .iter()
            .filter(|(id, v)| {
                let spec = preset.params.iter().find(|s| &s.id == id);
                spec.is_some_and(|s| s.coerce(v).ok() != s.coerce(&s.default).ok())
            })
            .cloned()
            .collect();
        editor.clear_preset_overrides(&inst.preset);
        if !changed.is_empty() {
            editor.set_preset_overrides(&inst.preset, changed);
        }
        saved.push(&inst.preset);
    }
    editor.save().map_err(|e| anyhow!("cannot save {}: {e}", super::pretty_path(&path)))?;
    if !global.quiet && !global.json {
        println!("Saved as the defaults for {} in {}.", saved.join(", "), super::pretty_path(&path));
    }
    Ok(())
}

/// `sonolux layer LAYER --save`: keep the layer for configured instances.
pub fn layer_save(global: &GlobalArgs, layer: Layer, instance: Option<&str>) -> Result<()> {
    let (all, _) = affected(global, instance)?;
    let path = config_path(global);
    let mut editor = ConfigEditor::load(&path).map_err(|e| anyhow!("{e}"))?;
    let mut names = Vec::new();
    for inst in all.iter().filter(|i| i.layer.is_some()) {
        if editor.instance(&inst.name).is_some() && editor.set_layer(&inst.name, layer) {
            names.push(printable(&inst.name));
        }
    }
    editor.save().map_err(|e| anyhow!("cannot save {}: {e}", super::pretty_path(&path)))?;
    if !global.quiet && !global.json {
        if names.is_empty() {
            println!("Not saved: these visualizers are not in the config file.");
        } else {
            println!("Saved for {} in {}.", names.join(", "), super::pretty_path(&path));
        }
    }
    Ok(())
}

/// `sonolux param --list`: the parameters of each instance's current
/// visualization, with ranges and current values.
pub fn param_list(global: &GlobalArgs, instance: Option<&str>) -> Result<()> {
    let mut client = connect(global)?;
    let Response::Instances(mut all) = request(&mut client, Request::ListInstances)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    if let Some(name) = instance {
        all.retain(|i| i.name == name);
        if all.is_empty() {
            return Err(anyhow!("no instance named {name:?} (see `sonolux list instances`)"));
        }
    }
    let Response::Presets(presets) = request(&mut client, Request::ListPresets)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    if global.json {
        let out: Vec<_> = all
            .iter()
            .map(|i| {
                let specs = presets.iter().find(|p| p.id == i.preset).map(|p| p.params.clone());
                serde_json::json!({ "instance": i.name, "preset": i.preset, "specs": specs, "values": i.params })
            })
            .collect();
        return print_json(&out);
    }
    if all.is_empty() {
        println!("No visualizer is running.");
        return Ok(());
    }
    for (n, inst) in all.iter().enumerate() {
        if n > 0 {
            println!();
        }
        print!("{}", format_params(inst, presets.iter().find(|p| p.id == inst.preset)));
    }
    Ok(())
}

/// One instance's parameter table.
pub fn format_params(inst: &InstanceStatus, preset: Option<&PresetInfo>) -> String {
    let heading =
        format!("{}: {}\n", inst.name, if inst.preset.is_empty() { "(no preset)" } else { &inst.preset });
    let Some(preset) = preset.filter(|p| !p.params.is_empty()) else {
        return format!("{heading}  no adjustable parameters\n");
    };
    let mut t = Table::new(["PARAM", "RANGE", "DEFAULT", "NOW", "DESCRIPTION"]).max_width(terminal_width());
    for spec in &preset.params {
        let range = match (spec.kind, spec.min, spec.max) {
            (ParamKind::Bool, ..) => "true/false".to_owned(),
            (ParamKind::Color, ..) => "#rrggbb".to_owned(),
            (_, Some(lo), Some(hi)) => format!("{lo}..{hi}"),
            _ => String::new(),
        };
        let now = inst.params.iter().find(|(k, _)| *k == spec.id).map_or(&spec.default, |(_, v)| v);
        t.row([
            spec.id.clone(),
            range,
            spec.default.to_string(),
            now.to_string(),
            spec.description.clone().unwrap_or_else(|| spec.label.clone()),
        ]);
    }
    format!("{heading}{}", t.render())
}

/// What to print after a successful simple command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    /// Nothing (JSON: the raw reply).
    Nothing,
    /// The new preset of each affected instance.
    Preset,
    /// Pause state.
    Pause,
    /// Palette.
    Palette,
    /// Opacity.
    Opacity,
    /// Parameters.
    Params,
    /// Stacking layer (desktop instances).
    Layer,
}

fn preset_names(client: &mut Client) -> Vec<(String, String)> {
    match request(client, Request::ListPresets) {
        Ok(Response::Presets(p)) => p.into_iter().map(|p| (p.id, p.name)).collect(),
        _ => Vec::new(),
    }
}

/// `sonolux status`.
pub fn status(global: &GlobalArgs, instance: Option<&str>) -> Result<()> {
    let mut client = connect(global)?;
    let Response::Status(mut st) = request(&mut client, Request::Status)? else {
        return Err(anyhow!("unexpected reply from the daemon"));
    };
    if let Some(name) = instance {
        st.instances.retain(|i| i.name == name);
        if st.instances.is_empty() {
            return Err(anyhow!("no instance named {name:?}"));
        }
    }
    if global.json {
        return print_json(&st);
    }
    print!("{}", format_status(&st));
    Ok(())
}

fn format_duration(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    match (d, h, m) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{m}m {s:02}s"),
        (0, _, _) => format!("{h}h {m:02}m"),
        _ => format!("{d}d {h}h"),
    }
}

/// Human-readable status report.
pub fn format_status(st: &StatusInfo) -> String {
    let audio_state = match &st.audio_state {
        AudioState::Playing => "playing".to_owned(),
        AudioState::Silent => "silent".to_owned(),
        AudioState::Connecting => "connecting".to_owned(),
        AudioState::Paused => "paused (every visualizer is paused)".to_owned(),
        AudioState::Error(e) => format!("error: {e}"),
    };
    let device =
        if st.audio_device.is_empty() { String::new() } else { format!(" \u{b7} {}", st.audio_device) };
    let mut out = format!(
        "Sonolux {} \u{b7} pid {} \u{b7} up {}\n\
         Audio     {}{} \u{b7} {}\n\
         Platform  {} \u{b7} {}\n",
        st.version,
        st.pid,
        format_duration(st.uptime_secs),
        st.audio_backend,
        device,
        audio_state,
        st.platform,
        st.compositor,
    );
    if let Some(g) = &st.graphics {
        out.push_str(&format!("Graphics  {}\n", format_graphics(g)));
        if let Some(problem) = &g.problem {
            out.push_str(&format!("          {problem}\n"));
        }
    }
    if st.instances.is_empty() {
        out.push_str("\nNo visualizer is running. Try `sonolux start desktop` or `sonolux fullscreen`.\n");
    } else {
        out.push('\n');
        out.push_str(&instances_table(&st.instances).render());
        for i in &st.instances {
            if let Some(problem) = &i.problem {
                out.push_str(&format!("{}: {problem}\n", i.name));
            }
        }
    }
    out
}

/// `GPU · RENDERER`, `software (render.gpu = software) · RENDERER`...
fn format_graphics(g: &GraphicsStatus) -> String {
    let how = match (g.software, g.requested, g.active) {
        (false, _, _) => "GPU".to_owned(),
        (true, GpuMode::Software, _) => "software (render.gpu = software)".to_owned(),
        (true, GpuMode::Auto, GpuMode::Software) => "software (fallback)".to_owned(),
        (true, GpuMode::Auto, GpuMode::Auto) => "software (no GPU in use)".to_owned(),
    };
    match &g.renderer {
        Some(r) => format!("{how} \u{b7} {r}"),
        None => how,
    }
}

/// The MODE column: desktop instances by where they sit ("on top",
/// "desktop"...), windows by their mode.
fn mode_cell(i: &InstanceStatus) -> &'static str {
    match (i.mode, i.layer) {
        (Mode::Desktop, Some(Layer::Top)) => "on top",
        (Mode::Desktop, Some(Layer::Overlay)) => "overlay",
        (Mode::Desktop, Some(Layer::Background)) => "wallpaper",
        (mode, _) => mode_name(mode),
    }
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Desktop => "desktop",
        Mode::Window => "window",
        Mode::Fullscreen => "fullscreen",
        Mode::Stream => "stream",
    }
}

fn instances_table(instances: &[InstanceStatus]) -> Table {
    let mut t = Table::new(["INSTANCE", "MODE", "OUTPUTS", "PRESET", "PALETTE", "STATE", "FPS", "OPACITY"]);
    for i in instances {
        let state = if i.problem.is_some() && i.outputs.is_empty() {
            "no output"
        } else if i.paused {
            "paused"
        } else if i.idle {
            "idle"
        } else {
            "playing"
        };
        let outputs = if i.outputs.is_empty() { "-".to_owned() } else { i.outputs.join(",") };
        t.row([
            i.name.clone(),
            mode_cell(i).to_owned(),
            outputs,
            match (i.preset.is_empty(), i.kept) {
                (true, _) => "(none)".to_owned(),
                (false, true) => format!("{} (kept)", i.preset),
                (false, false) => i.preset.clone(),
            },
            i.palette.clone(),
            state.to_owned(),
            format!("{:.0}", i.fps),
            format!("{:.2}", i.opacity),
        ]);
    }
    t
}

/// What `list` shows when no daemon runs: presets and palettes come from
/// the local library (built-in plus user presets, exactly what a daemon
/// would load), monitors from the display server. `None` for instances.
fn list_offline(what: ListKind) -> Option<Result<Response>> {
    let library = || sonolux_core::preset::PresetLibrary::load(&crate::app::user_preset_dirs());
    Some(match what {
        ListKind::Presets => Ok(Response::Presets(PresetInfo::list(&library()))),
        ListKind::Palettes => {
            Ok(Response::Palettes(library().palettes().map(PaletteInfo::from_palette).collect()))
        }
        ListKind::Outputs => sonolux_platform::list_outputs()
            .map(Response::Outputs)
            .map_err(|e| anyhow!("cannot list monitors without the daemon: {e}")),
        ListKind::Instances | ListKind::Sources => return None,
    })
}

/// `sonolux list sources`: asks the sound system itself, not the daemon.
fn list_sound_sources(global: &GlobalArgs) -> Result<()> {
    let sources = sonolux_audio::list_sources().map_err(|e| anyhow!("cannot list sound sources: {e}"))?;
    if global.json {
        let list: Vec<_> = sources
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name,
                    "description": s.description,
                    "kind": if s.is_monitor { "output" } else { "input" },
                    "default": s.is_default,
                })
            })
            .collect();
        return print_json(&list);
    }
    if sources.is_empty() {
        println!("No sound sources found.");
        return Ok(());
    }
    let mut t = Table::new(["NAME", "HEARS", "DEFAULT", "DESCRIPTION"]).max_width(terminal_width());
    for s in &sources {
        t.row([
            printable(&s.name),
            if s.is_monitor { "what an output plays" } else { "an input" }.to_owned(),
            if s.is_default { "\u{2713}".to_owned() } else { String::new() },
            printable(&s.description),
        ]);
    }
    print!("{}", t.render());
    Ok(())
}

/// `sonolux list ...`. Presets, palettes, monitors and sound sources also
/// work without a daemon.
pub fn list(global: &GlobalArgs, what: ListKind, instance: Option<&str>) -> Result<()> {
    let req = match what {
        ListKind::Sources => return list_sound_sources(global),
        ListKind::Presets => Request::ListPresets,
        ListKind::Palettes => Request::ListPalettes,
        ListKind::Outputs => Request::ListOutputs,
        ListKind::Instances => Request::ListInstances,
    };
    let response = match connect(global) {
        Ok(mut client) => request(&mut client, req)?,
        Err(e) => match (e.downcast_ref::<ExitError>().map(|x| x.code), list_offline(what)) {
            (Some(EXIT_NOT_RUNNING), Some(offline)) => sanitize(offline?),
            _ => return Err(e),
        },
    };
    match response {
        Response::Presets(p) if global.json => print_json(&p),
        Response::Presets(p) => {
            print!("{}", presets_table(&p).render());
            Ok(())
        }
        Response::Palettes(p) if global.json => print_json(&p),
        Response::Palettes(p) => {
            print!("{}", palettes_table(&p, use_color()).render());
            Ok(())
        }
        Response::Outputs(o) if global.json => print_json(&o),
        Response::Outputs(o) => {
            if o.is_empty() {
                println!("No monitors reported (headless daemon?).");
            } else {
                print!("{}", outputs_table(&o).render());
            }
            Ok(())
        }
        Response::Instances(mut i) => {
            if let Some(name) = instance {
                i.retain(|x| x.name == name);
            }
            if global.json {
                print_json(&i)
            } else if i.is_empty() {
                println!("No visualizer is running.");
                Ok(())
            } else {
                print!("{}", instances_table(&i).render());
                Ok(())
            }
        }
        _ => Err(anyhow!("unexpected reply from the daemon")),
    }
}

fn use_color() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

/// Table of presets.
pub fn presets_table(presets: &[PresetInfo]) -> Table {
    let mut t =
        Table::new(["ID", "NAME", "CATEGORY", "DESKTOP", "COST", "DESCRIPTION"]).max_width(terminal_width());
    let mut sorted: Vec<&PresetInfo> = presets.iter().collect();
    sorted.sort_by(|a, b| (a.category, &a.id).cmp(&(b.category, &b.id)));
    for p in sorted {
        t.row([
            p.id.clone(),
            p.name.clone(),
            p.category.to_string(),
            if p.transparent { "\u{2713}".to_owned() } else { String::new() },
            format!("{:?}", p.cost).to_lowercase(),
            p.description.clone(),
        ]);
    }
    t
}

fn palettes_table(palettes: &[PaletteInfo], color: bool) -> Table {
    let mut t = Table::new(["ID", "NAME", "COLOURS"]);
    for p in palettes {
        let swatch = if color {
            p.swatch
                .iter()
                .filter_map(|hex| Rgb::from_hex(hex))
                .map(|c| {
                    let [r, g, b] = c.to_srgb8();
                    format!("\x1b[48;2;{r};{g};{b}m   \x1b[0m")
                })
                .collect::<String>()
        } else {
            p.swatch.join(" ")
        };
        t.row([p.id.clone(), p.name.clone(), swatch]);
    }
    t
}

fn outputs_table(outputs: &[OutputInfo]) -> Table {
    let mut t = Table::new(["OUTPUT", "SIZE", "POSITION", "SCALE", "REFRESH", "PRIMARY", "DESCRIPTION"]);
    for o in outputs {
        t.row([
            o.name.clone(),
            format!("{}x{}", o.width, o.height),
            format!("{},{}", o.x, o.y),
            format!("{}", o.scale),
            if o.refresh_mhz > 0 { format!("{:.0} Hz", o.refresh_mhz as f64 / 1000.0) } else { "-".into() },
            if o.primary { "\u{2713}".into() } else { String::new() },
            o.description.clone(),
        ]);
    }
    t
}

/// The first anchor no running or configured desktop instance uses, so a new
/// one does not stack exactly on top of another.
pub fn free_anchor(global: &GlobalArgs, config: &Config) -> Anchor {
    let mut taken: Vec<Anchor> =
        config.effective_instances().iter().filter(|i| i.mode == Mode::Desktop).map(|i| i.anchor).collect();
    if let Ok(mut client) = connect(global) {
        if let Ok(Response::Instances(running)) = request(&mut client, Request::ListInstances) {
            taken.extend(running.iter().filter(|i| i.mode == Mode::Desktop).filter_map(|i| i.anchor));
        }
    }
    Anchor::first_free(taken)
}

/// `sonolux start`.
pub fn start(global: &GlobalArgs, args: &StartArgs) -> Result<()> {
    let name = args.name.clone().or_else(|| args.target.instance.clone());
    let config = Config::load(&config_path(global)).context("cannot read the config file")?;
    let configured = match &name {
        // The default instance can be started by name even when the config
        // file says not to start it by itself.
        Some(n) => config
            .effective_instances()
            .into_iter()
            .chain(config.instances.is_empty().then(InstanceConfig::default))
            .find(|i| &i.name == n),
        // Neither a name nor a mode: the first configured instance, like `run`.
        None if args.mode.is_none() => {
            Some(config.effective_instances().into_iter().next().unwrap_or_default())
        }
        None => None,
    };
    let mut cfg = match (configured, args.mode) {
        (Some(cfg), _) => cfg,
        (None, Some(mode)) => {
            let mode: Mode = mode.into();
            InstanceConfig {
                name: name.clone().unwrap_or_else(|| mode_name(mode).to_owned()),
                mode,
                output: if mode == Mode::Desktop { "all".into() } else { "primary".into() },
                anchor: if mode == Mode::Desktop {
                    free_anchor(global, &config)
                } else {
                    InstanceConfig::default().anchor
                },
                autostart: false,
                ..InstanceConfig::default()
            }
        }
        (None, None) => {
            let known: Vec<String> = config.effective_instances().into_iter().map(|i| i.name).collect();
            return Err(anyhow!(
                "no instance named {:?} in the config (configured: {}).\nUse --mode to start a new one.",
                name.unwrap_or_default(),
                known.join(", ")
            ));
        }
    };
    if let Some(mode) = args.mode {
        cfg.mode = mode.into();
    }
    if let Some(output) = &args.output {
        cfg.output.clone_from(output);
    }
    if let Some(layer) = args.layer {
        cfg.layer = layer;
    }
    if let Some(preset) = &args.preset {
        cfg.preset = Some(preset.clone());
    }
    let instance_name = cfg.name.clone();
    simple(global, Request::StartInstance { instance: cfg }, Some(&instance_name), Report::Preset)
}

/// `sonolux fullscreen`. Returns `Ok(false)` if the caller should fall back
/// to a standalone full-screen visualizer.
pub fn fullscreen(global: &GlobalArgs, args: &FullscreenArgs) -> Result<bool> {
    let req = match &args.target.instance {
        Some(name) => Request::StartInstance {
            instance: InstanceConfig {
                name: name.clone(),
                mode: Mode::Fullscreen,
                output: args.output.clone().unwrap_or_else(|| "primary".into()),
                preset: args.preset.clone(),
                autostart: false,
                ..InstanceConfig::default()
            },
        },
        None => Request::OpenFullscreen { output: args.output.clone(), preset: args.preset.clone() },
    };
    match simple(global, req, args.target.instance.as_deref(), Report::Nothing) {
        Err(e)
            if args.fallback_run
                && e.downcast_ref::<ExitError>().is_some_and(|x| x.code == EXIT_NOT_RUNNING) =>
        {
            Ok(false)
        }
        Ok(()) => {
            if !global.quiet && !global.json {
                println!("Opened the full-screen visualizer (Esc closes it).");
            }
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

/// `sonolux quit`: ask the daemon to exit and wait until it is gone.
pub fn quit(global: &GlobalArgs) -> Result<()> {
    let path = socket_path(global);
    let mut client = connect(global)?;
    request(&mut client, Request::Quit)?;
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(5);
    while path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if path.exists() {
        return Err(anyhow!("the daemon did not exit within 5 seconds"));
    }
    if global.json {
        print_json(&Response::Ok)?;
    } else if !global.quiet {
        println!("Sonolux daemon stopped.");
    }
    Ok(())
}

/// `sonolux reload`: re-read the config (or only the presets) and say what
/// still needs a restart.
pub fn reload(global: &GlobalArgs, presets_only: bool) -> Result<()> {
    let mut client = connect(global)?;
    let req = if presets_only { Request::ReloadPresets } else { Request::ReloadConfig };
    let response = request(&mut client, req)?;
    if global.json {
        return print_json(&response);
    }
    let restart_needed = match &response {
        Response::Reloaded { restart_needed } => restart_needed.as_slice(),
        _ => &[],
    };
    if restart_needed.is_empty() {
        if !global.quiet {
            println!("Reloaded.");
        }
    } else {
        // Also shown with --quiet: the user would otherwise think it applied.
        println!(
            "Reloaded, but {} only take effect after a restart:\n  {}",
            restart_needed.iter().map(|k| printable(k)).collect::<Vec<_>>().join(", "),
            super::service::restart_command(super::service::runs_under_systemd())
        );
    }
    Ok(())
}

/// `sonolux ping`.
pub fn ping(global: &GlobalArgs) -> Result<()> {
    let mut client = connect(global)?;
    match request(&mut client, Request::Ping)? {
        Response::Pong { version } if global.json => print_json(&Response::Pong { version }),
        Response::Pong { version } => {
            if !global.quiet {
                println!("pong (sonolux {version})");
            }
            Ok(())
        }
        _ => Err(anyhow!("unexpected reply from the daemon")),
    }
}

/// `sonolux subscribe`.
pub fn subscribe(global: &GlobalArgs, args: &SubscribeArgs) -> Result<()> {
    let open = || -> Result<_> {
        connect(global)?.subscribe(args.levels).map_err(|e| match e {
            IpcError::Remote { kind, message } => {
                anyhow::Error::from(RemoteError { kind, message: printable(&message) })
            }
            other => anyhow!(other),
        })
    };
    let mut events = open()?;
    let timeout = args.timeout.filter(|t| *t > 0.0).and_then(|t| Duration::try_from_secs_f64(t).ok());
    let mut seen = 0usize;
    while args.count.is_none_or(|c| seen < c) {
        let event = match events.next(timeout) {
            Ok(e) => sanitize(e),
            // The daemon closed the stream without saying it is shutting
            // down: it is restarting in place (graphics mode change, GPU
            // recovery). Follow it to the new process.
            Err(IpcError::Closed) => match reconnect(&open) {
                Some(next) => {
                    events = next;
                    continue;
                }
                None => break,
            },
            Err(IpcError::Timeout) => break,
            Err(e) => return Err(e.into()),
        };
        if let Some(name) = &args.target.instance {
            if event_instance(&event).is_some_and(|i| i != name) {
                continue;
            }
        }
        seen += 1;
        if global.json {
            println!("{}", serde_json::to_string(&event)?);
        } else {
            println!("{}", format_event(&event));
        }
        if matches!(event, Event::ShuttingDown) {
            break;
        }
    }
    Ok(())
}

/// Try `open` for a few seconds (a daemon restarting in place answers again
/// within about a second).
fn reconnect<T>(open: &impl Fn() -> Result<T>) -> Option<T> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Ok(stream) = open() {
            return Some(stream);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    None
}

fn event_instance(event: &Event) -> Option<&str> {
    match event {
        Event::PresetChanged { instance, .. }
        | Event::InstanceStarted { instance }
        | Event::InstanceStopped { instance }
        | Event::PausedChanged { instance, .. }
        | Event::PaletteChanged { instance, .. }
        | Event::OpacityChanged { instance, .. }
        | Event::ParamChanged { instance, .. } => Some(instance),
        _ => None,
    }
}

fn meter(v: f32) -> String {
    let n = (v.clamp(0.0, 1.0) * 10.0).round() as usize;
    format!("{}{}", "\u{2588}".repeat(n), "\u{b7}".repeat(10 - n))
}

/// One line describing an event.
pub fn format_event(event: &Event) -> String {
    match event {
        Event::PresetChanged { instance, preset } => format!("{instance}: preset \u{2192} {preset}"),
        Event::InstanceStarted { instance } => format!("{instance}: started"),
        Event::InstanceStopped { instance } => format!("{instance}: stopped"),
        Event::PausedChanged { instance, paused } => {
            format!("{instance}: {}", if *paused { "paused" } else { "resumed" })
        }
        Event::PaletteChanged { instance, palette } => format!("{instance}: palette \u{2192} {palette}"),
        Event::OpacityChanged { instance, opacity } => format!("{instance}: opacity \u{2192} {opacity:.2}"),
        Event::ParamChanged { instance, name, value } => format!("{instance}: {name} \u{2192} {value}"),
        Event::ConfigReloaded => "config reloaded".into(),
        Event::Levels { energy, bass, mid, treble, beat } => format!(
            "energy {} bass {} mid {} treble {} {}",
            meter(*energy),
            meter(*bass),
            meter(*mid),
            meter(*treble),
            if *beat > 0.5 { "\u{25cf}" } else { "\u{25cb}" }
        ),
        Event::ShuttingDown => "daemon shutting down".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_formatting() {
        let st = StatusInfo {
            version: "0.1.0".into(),
            pid: 42,
            uptime_secs: 3725,
            audio_backend: "pulse".into(),
            audio_device: "speakers.monitor".into(),
            audio_state: AudioState::Playing,
            platform: "x11".into(),
            compositor: "KWin".into(),
            graphics: None,
            instances: vec![InstanceStatus {
                name: "desktop".into(),
                mode: Mode::Desktop,
                outputs: vec!["DP-1".into()],
                preset: "bars".into(),
                params: vec![],
                palette: "preset".into(),
                paused: false,
                idle: true,
                fps: 0.0,
                opacity: 1.0,
                allow_opaque_presets: false,
                anchor: None,
                problem: None,
                layer: None,
                background: None,
                background_error: None,
                kept: false,
                config: None,
            }],
        };
        let text = format_status(&st);
        assert!(text.contains("up 1h 02m"), "{text}");
        assert!(text.contains("pulse \u{b7} speakers.monitor \u{b7} playing"));
        assert!(text.contains("desktop") && text.contains("idle") && text.contains("DP-1"));
        assert!(!text.contains("Graphics"), "{text}");

        // After a fall-back: say so, and show an instance that cannot draw.
        let mut st = st;
        st.graphics = Some(Box::new(GraphicsStatus {
            requested: GpuMode::Auto,
            active: GpuMode::Software,
            renderer: Some("llvmpipe (LLVM 19.1.7, 256 bits)".into()),
            software: true,
            problem: Some("the GPU failed (no driver); drawing on the CPU until it works again".into()),
        }));
        st.instances[0].outputs.clear();
        st.instances[0].problem = Some("cannot create a renderer".into());
        let text = format_status(&st);
        assert!(text.contains("Graphics  software (fallback) \u{b7} llvmpipe"), "{text}");
        assert!(text.contains("drawing on the CPU until it works again"), "{text}");
        assert!(text.contains("no output") && text.contains("desktop: cannot create a renderer"), "{text}");
        let gpu = GraphicsStatus {
            requested: GpuMode::Auto,
            active: GpuMode::Auto,
            renderer: Some("AMD Radeon".into()),
            software: false,
            problem: None,
        };
        assert_eq!(format_graphics(&gpu), "GPU \u{b7} AMD Radeon");
    }

    #[test]
    fn event_formatting() {
        assert_eq!(
            format_event(&Event::PresetChanged { instance: "d".into(), preset: "bars".into() }),
            "d: preset \u{2192} bars"
        );
        assert!(format_event(&Event::Levels { energy: 1.0, bass: 0.0, mid: 0.5, treble: 0.2, beat: 1.0 })
            .contains('\u{25cf}'));
    }

    #[test]
    fn daemon_strings_are_made_printable() {
        let st = InstanceStatus {
            name: "\u{1b}[31mred".into(),
            mode: Mode::Desktop,
            outputs: vec!["DP-1\n".into()],
            preset: "bars".into(),
            params: vec![("tint".into(), sonolux_core::preset::ParamValue::Text("\u{7}".into()))],
            palette: "preset".into(),
            paused: false,
            idle: false,
            fps: 1.0,
            opacity: 1.0,
            allow_opaque_presets: false,
            anchor: None,
            problem: None,
            layer: None,
            background: None,
            background_error: None,
            kept: false,
            config: None,
        };
        let clean = sanitize(Response::Instances(vec![st]));
        let Response::Instances(clean_list) = &clean else { unreachable!() };
        let text = instances_table(clean_list).render();
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'), "{text:?}");
        assert!(text.contains("\u{fffd}[31mred"));
        let Response::Instances(i) = clean else { unreachable!() };
        assert_eq!(i[0].params[0].1, sonolux_core::preset::ParamValue::Text("\u{fffd}".into()));
    }

    fn status(name: &str) -> InstanceStatus {
        InstanceStatus {
            name: name.into(),
            mode: Mode::Desktop,
            outputs: vec![],
            preset: "bars".into(),
            params: vec![("count".into(), sonolux_core::preset::ParamValue::Int(48))],
            palette: "preset".into(),
            paused: false,
            idle: false,
            fps: 0.0,
            opacity: 1.0,
            allow_opaque_presets: false,
            anchor: None,
            problem: None,
            layer: None,
            background: None,
            background_error: None,
            kept: false,
            config: None,
        }
    }

    #[test]
    fn several_instances_without_a_target_get_a_note() {
        let (a, b) = (status("desktop"), status("fullscreen"));
        let note = targeting_note(None, &[&a, &b]).unwrap();
        assert_eq!(note, "applied to 2 instances (desktop, fullscreen); use -i NAME to pick one");
        assert!(targeting_note(None, &[&a]).is_none());
        assert!(targeting_note(Some("desktop"), &[&a, &b]).is_none());
    }

    #[test]
    fn param_table_shows_ranges_and_values() {
        let spec: sonolux_core::preset::ParamSpec = serde_json::from_value(serde_json::json!({
            "id": "count", "label": "Bars", "kind": "int", "default": 64, "min": 8.0, "max": 128.0
        }))
        .unwrap();
        let mut info =
            PresetInfo::from_preset(sonolux_core::preset::PresetLibrary::load(&[]).iter().next().unwrap());
        info.id = "bars".into();
        info.params = vec![spec];
        let text = format_params(&status("desktop"), Some(&info));
        assert!(text.contains("desktop: bars") && text.contains("8..128"), "{text}");
        assert!(text.contains("64") && text.contains("48"), "{text}");
    }

    #[test]
    fn durations() {
        assert_eq!(format_duration(5), "5s");
        assert_eq!(format_duration(65), "1m 05s");
        assert_eq!(format_duration(90_000), "1d 1h");
    }
}
