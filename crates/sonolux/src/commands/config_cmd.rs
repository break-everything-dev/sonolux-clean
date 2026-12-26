//! `sonolux config init|path|show|check|edit`.

use std::path::Path;
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use sonolux_core::config::{Config, InstanceConfig};
use sonolux_core::ipc::{Client, Request};
use sonolux_core::palette::PaletteChoice;
use sonolux_core::preset::PresetLibrary;

use super::{config_path, pretty_path, socket_path};
use crate::cli::{ConfigAction, GlobalArgs};

/// The commented default config written by `sonolux config init`.
pub const TEMPLATE: &str = include_str!("config_template.toml");

/// Run a `config` action.
pub fn run(global: &GlobalArgs, action: &ConfigAction) -> Result<()> {
    let path = config_path(global);
    match action {
        ConfigAction::Path => {
            println!("{}", path.display());
            if !path.exists() && !global.quiet {
                eprintln!("(not created yet; `sonolux config init` writes a commented default)");
            }
            Ok(())
        }
        ConfigAction::Init { force } => init(&path, *force, global.quiet),
        ConfigAction::Example => {
            print!("{TEMPLATE}");
            Ok(())
        }
        ConfigAction::Show { default } => {
            let cfg = if *default {
                Config { instances: vec![InstanceConfig::default()], ..Config::default() }
            } else {
                let mut cfg = Config::load(&path)?;
                cfg.instances = cfg.effective_instances();
                cfg
            };
            if global.json {
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            } else {
                print!("{}", cfg.to_toml()?);
            }
            Ok(())
        }
        ConfigAction::Check => {
            let report = check(&path)?;
            if global.json {
                let json = serde_json::json!({
                    "path": path,
                    "exists": report.exists,
                    "valid": report.is_ok(),
                    "errors": report.errors,
                    "warnings": report.warnings,
                });
                println!("{}", serde_json::to_string_pretty(&json)?);
                // The report says it all; exit 1 without a second JSON document.
                return if report.is_ok() { Ok(()) } else { Err(super::ExitError::new(1, "").into()) };
            }
            print_report(&path, &report, global.quiet);
            if report.is_ok() {
                Ok(())
            } else {
                Err(anyhow!("the config file has errors"))
            }
        }
        ConfigAction::Edit => edit(global, &path),
        ConfigAction::Get { key } => super::settings::get(global, key),
        ConfigAction::Set { key, value } if value.trim().is_empty() => {
            bail!("{key} needs a value; `sonolux config unset {key}` goes back to the default")
        }
        ConfigAction::Set { key, value } => super::settings::set(global, key, value),
        ConfigAction::Unset { key } => super::settings::set(global, key, ""),
    }
}

fn init(path: &Path, force: bool, quiet: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "{} already exists, so it was left alone (the control panel and `sonolux` write a short \
             version of it as soon as you change a setting).\n\
             To read the commented template without touching the file: `sonolux config example` \
             (print it, or add a section from it with `sonolux config edit`).\n\
             To replace your file with the template: `sonolux config init --force` (your settings are lost).",
            pretty_path(path)
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
    }
    std::fs::write(path, TEMPLATE).with_context(|| format!("cannot write {}", path.display()))?;
    if !quiet {
        println!("Wrote {}", pretty_path(path));
    }
    Ok(())
}

/// Problems found in a config file.
#[derive(Debug, Default)]
pub struct CheckReport {
    /// The file exists.
    pub exists: bool,
    /// Fatal problems (the daemon would refuse the file).
    pub errors: Vec<String>,
    /// Keys Sonolux does not know (typos?) and references to unknown presets.
    pub warnings: Vec<String>,
}

impl CheckReport {
    /// No errors (warnings are fine).
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Parse `text` collecting unknown keys. Values are not range-checked here:
/// see [`Config::problems`].
pub fn parse_with_unknown_keys(text: &str) -> Result<(Config, Vec<String>), String> {
    let de = toml::Deserializer::parse(text).map_err(|e| e.to_string())?;
    let mut unknown = Vec::new();
    let cfg: Config = serde_ignored::deserialize(de, |path| unknown.push(path.to_string()))
        .map_err(|e: toml::de::Error| e.to_string())?;
    Ok((cfg, unknown))
}

/// Check `path`: syntax, schema, ranges, unknown keys, and references to
/// presets, parameters and palettes that do not exist.
pub fn check(path: &Path) -> Result<CheckReport> {
    let mut report = CheckReport::default();
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    report.exists = true;
    let (cfg, unknown) = match parse_with_unknown_keys(&text) {
        Ok(x) => x,
        Err(e) => {
            report.errors.push(e.trim().to_owned());
            return Ok(report);
        }
    };
    report.warnings.extend(unknown.into_iter().map(|k| format!("unknown key `{k}` (ignored)")));
    // The same validation the daemon, `run` and `reload` apply, all problems at once.
    report.errors.extend(cfg.problems());
    let library = PresetLibrary::load(&[sonolux_core::paths::user_presets_dir()]);
    report.warnings.extend(reference_warnings(&cfg, &library));
    Ok(report)
}

/// Warnings for ids in `cfg` that `library` does not know.
pub fn reference_warnings(cfg: &Config, library: &PresetLibrary) -> Vec<String> {
    let mut w = Vec::new();
    for id in cfg.playlist.presets.iter().chain(&cfg.playlist.exclude) {
        if library.get(id).is_none() && id != sonolux_core::preset::ALL_PRESETS {
            w.push(format!("playlist: unknown preset `{id}`"));
        }
    }
    for inst in &cfg.instances {
        match inst.preset.as_ref().map(|id| (id, library.get(id))) {
            Some((id, None)) => w.push(format!("instance `{}`: unknown preset `{id}`", inst.name)),
            Some((id, Some(p)))
                if inst.mode == sonolux_core::config::Mode::Desktop
                    && !inst.allow_opaque_presets
                    && !p.manifest.transparent =>
            {
                w.push(format!(
                    "instance `{}`: preset `{id}` is not desktop-ready (opaque background); \
                     set allow_opaque_presets = true or pick another",
                    inst.name
                ));
            }
            _ => {}
        }
    }
    for (id, params) in &cfg.presets {
        let Some(preset) = library.get(id) else {
            w.push(format!("[presets.{id}]: unknown preset"));
            continue;
        };
        for (name, value) in params {
            match preset.param(name) {
                None => w.push(format!("[presets.{id}]: `{id}` has no parameter `{name}`")),
                Some(spec) => {
                    if let Err(e) = spec.coerce(value) {
                        w.push(format!("[presets.{id}]: {e}"));
                    }
                }
            }
        }
    }
    if let Ok(choice) = cfg.render.palette.parse::<PaletteChoice>() {
        if let Err(e) = choice.check(library) {
            w.push(format!("render.palette: {e}"));
        }
    }
    w
}

fn print_report(path: &Path, report: &CheckReport, quiet: bool) {
    if !report.exists {
        if !quiet {
            println!("\u{2713} {} does not exist; the defaults are used", pretty_path(path));
        }
        return;
    }
    for e in &report.errors {
        eprintln!("\u{2717} {e}");
    }
    for w in &report.warnings {
        eprintln!("\u{26a0} {w}");
    }
    if report.is_ok() && !quiet {
        println!("\u{2713} {} is valid", pretty_path(path));
    }
}

fn editor() -> String {
    ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.trim().is_empty())
        .or_else(|| cfg!(windows).then(|| "notepad".to_owned()))
        .or_else(|| ["nano", "vi"].iter().find(|e| super::find_in_path(e).is_some()).map(|e| (*e).to_owned()))
        .unwrap_or_else(|| "vi".to_owned())
}

fn edit(global: &GlobalArgs, path: &Path) -> Result<()> {
    if !path.exists() {
        init(path, false, global.quiet)?;
    }
    let editor = editor();
    // $EDITOR may contain arguments ("code --wait"): let the shell split it.
    #[cfg(unix)]
    let mut command = Command::new("sh");
    #[cfg(unix)]
    command.arg("-c").arg(format!("{editor} \"$1\"")).arg("sonolux").arg(path);
    #[cfg(windows)]
    let mut command = Command::new("cmd");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(
        &mut command,
        format!("/d /s /c \"{editor} \"{}\"\"", path.display()),
    );
    let status = command.status().with_context(|| format!("cannot start editor {editor:?}"))?;
    if !status.success() {
        bail!("the editor exited with {status}");
    }
    let report = check(path)?;
    print_report(path, &report, global.quiet);
    if !report.is_ok() {
        bail!("the config file has errors; run `sonolux config edit` again to fix them");
    }
    // Apply it right away if a daemon is running.
    if let Ok(mut client) = Client::connect(&socket_path(global)) {
        match client.request(Request::ReloadConfig) {
            Ok(_) if !global.quiet => println!("Applied to the running daemon."),
            Ok(_) => {}
            Err(e) => eprintln!(
                "\u{26a0} the daemon did not accept the new config: {}",
                crate::table::printable(&e.to_string())
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples users copy from (the `config init` template, with its
    /// commented examples switched on, and the manual's full example) must
    /// be valid and only use keys, presets and parameters that exist.
    #[test]
    fn example_configs_are_valid() {
        let library = PresetLibrary::builtin();
        let uncommented: String = TEMPLATE
            .lines()
            .map(|l| l.strip_prefix("# ").filter(|rest| looks_like_toml(rest)).unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n");
        let manual = include_str!("../../../../docs/_static/example-config.toml");
        for (name, text) in
            [("template", TEMPLATE), ("template, examples on", &uncommented), ("manual", manual)]
        {
            let (cfg, unknown) = parse_with_unknown_keys(text).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(unknown.is_empty(), "{name}: unknown keys {unknown:?}");
            assert!(cfg.problems().is_empty(), "{name}: {:?}", cfg.problems());
            let warnings = reference_warnings(&cfg, &library);
            assert!(warnings.is_empty(), "{name}: {warnings:?}");
        }
        assert!(uncommented.contains("\nbars = 96"), "the examples were switched on");
    }

    /// A commented line that is TOML (a table header or `key = value`),
    /// rather than prose.
    fn looks_like_toml(line: &str) -> bool {
        let line = line.trim();
        (line.starts_with('[') && line.ends_with(']'))
            || line.split_once(" = ").is_some_and(|(k, _)| {
                !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
    }

    #[test]
    fn init_on_an_existing_file_points_to_the_example() {
        let dir = std::env::temp_dir().join(format!("sonolux-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[render]\nfps = 30\n").unwrap();
        let err = init(&path, false, true).unwrap_err().to_string();
        assert!(err.contains("sonolux config example") && err.contains("--force"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[render]\nfps = 30\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn template_parses_to_the_defaults() {
        let (cfg, unknown) = parse_with_unknown_keys(TEMPLATE).unwrap();
        assert!(unknown.is_empty(), "{unknown:?}");
        let expected = Config { instances: vec![InstanceConfig::default()], ..Config::default() };
        assert_eq!(cfg, expected);
    }

    #[test]
    fn unknown_keys_are_reported() {
        let (_, mut unknown) =
            parse_with_unknown_keys("[render]\nfsp = 30\n[[instance]]\nname = \"a\"\nmood = \"x\"\n")
                .unwrap();
        unknown.sort();
        assert_eq!(unknown, vec!["instance.0.mood".to_owned(), "render.fsp".to_owned()]);
        assert!(parse_with_unknown_keys("[render").is_err());
    }

    #[test]
    fn check_reports_every_bad_value() {
        let dir = std::env::temp_dir().join(format!("sonolux-cfgall-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[render]\nfps = 0\nrender_scale = 99\ntransition_secs = nan\n\
             [analysis]\nfft_size = 1000\nmin_freq = 900.0\nmax_freq = 100.0\n",
        )
        .unwrap();
        let r = check(&path).unwrap();
        assert_eq!(r.errors.len(), 5, "{:#?}", r.errors);
        for key in ["render.fps", "render.render_scale", "transition_secs", "fft_size", "max_freq"] {
            assert!(r.errors.iter().any(|e| e.contains(key)), "{key} missing from {:#?}", r.errors);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_are_checked() {
        let mut lib = PresetLibrary::empty();
        let manifest = "id = \"bars\"\nname = \"Bars\"\ndescription = \"d\"\n[[param]]\nid = \"count\"\nlabel = \"C\"\nkind = \"int\"\ndefault = 4\n[[pass]]\nfragment = \"m.frag\"\n";
        let files = std::collections::BTreeMap::from([("m.frag".to_owned(), String::new())]);
        lib.insert(
            sonolux_core::preset::Preset::from_parts(
                "bars",
                manifest,
                files,
                sonolux_core::preset::PresetOrigin::Builtin,
            )
            .unwrap(),
        );
        let cfg = Config::from_toml(
            "[playlist]\npresets = [\"bars\", \"ghost\"]\n[render]\npalette = \"nope\"\n\
             [presets.bars]\ncount = \"many\"\nwidth = 3\n[presets.ghost]\nx = 1\n",
        )
        .unwrap();
        let w = reference_warnings(&cfg, &lib);
        assert_eq!(w.len(), 5, "{w:#?}");
    }

    #[test]
    fn check_reports_missing_and_broken_files() {
        let dir = std::env::temp_dir().join(format!("sonolux-cfgcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let _ = std::fs::remove_file(&path);
        assert!(!check(&path).unwrap().exists);
        std::fs::write(&path, "[render]\nfps = \"fast\"\n").unwrap();
        let r = check(&path).unwrap();
        assert!(!r.is_ok());
        init(&path, true, true).unwrap();
        assert!(check(&path).unwrap().is_ok());
        assert!(init(&path, false, true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
