//! End-to-end: a headless daemon driven through the real `sonolux` CLI.
//!
//! Everything runs in a private temporary XDG environment with its own
//! socket and test presets, so it neither needs a display nor touches the
//! user's setup.
#![allow(clippy::unwrap_used)] // test helpers: a panic is the right failure

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use sonolux_core::ipc::{Client, Event, Request, Response};

const BIN: &str = env!("CARGO_BIN_EXE_sonolux");
/// Never touch a real sound server from tests.
const AUDIO: &str = "[audio]\nbackend = \"synthetic\"\n";

/// Where Sonolux looks for the user's presets in the sandbox (on Windows next
/// to the config file).
const PRESETS: &str = if cfg!(windows) { "config/sonolux/presets" } else { "data/sonolux/presets" };

struct Sandbox {
    root: PathBuf,
    socket: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("sonolux-e2e-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["config/sonolux", PRESETS, "cache", "runtime"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (id, transparent) in [("alpha", true), ("beta", true), ("gamma", false)] {
            let dir = root.join(PRESETS).join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("preset.toml"),
                format!(
                    "id = \"{id}\"\nname = \"Test {id}\"\ndescription = \"e2e\"\ntransparent = {transparent}\n\
                     [[param]]\nid = \"speed\"\nlabel = \"Speed\"\nkind = \"float\"\ndefault = 1.0\nmin = 0.0\nmax = 4.0\n\
                     [[pass]]\nfragment = \"main.frag\"\n"
                ),
            )
            .unwrap();
            std::fs::write(dir.join("main.frag"), "void main() { fragColor = vec4(0.0); }\n").unwrap();
        }
        // Only our test presets rotate, in a fixed order.
        std::fs::write(
            root.join("config/sonolux/config.toml"),
            format!("{AUDIO}[playlist]\npresets = [\"alpha\", \"beta\", \"gamma\"]\nshuffle = false\n"),
        )
        .unwrap();
        let socket = root.join("runtime/sonolux/sonolux.sock");
        Self { root, socket }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_RUNTIME_DIR", self.root.join("runtime"))
            .env("SONOLUX_SOCKET", &self.socket)
            .env("RUST_LOG", "sonolux=debug");
        #[cfg(windows)]
        cmd.env("APPDATA", self.root.join("config"))
            .env("LOCALAPPDATA", self.root.join("state"))
            // Without it, Windows finds no sockets.
            .env("SystemRoot", std::env::var_os("SystemRoot").unwrap_or_default());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        let out = self.command().args(args).output().unwrap();
        eprintln!(
            "$ sonolux {}\n{}{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "sonolux {args:?} failed: {:?}", out.status);
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut all = args.to_vec();
        all.push("--json");
        serde_json::from_str(&self.ok(&all)).unwrap()
    }

    fn start_daemon(&self) -> Daemon {
        // Output goes to a file: an inherited or unread pipe would keep the
        // test harness waiting (or block the daemon) if a test fails.
        let log = std::fs::File::create(self.root.join("daemon.log")).unwrap();
        let child = self
            .command()
            .args(["daemon", "--headless"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let daemon = Daemon(child);
        wait_for(|| Client::connect(&self.socket).is_ok(), "daemon socket");
        daemon
    }
}

/// A daemon process that is killed if a test fails before stopping it.
struct Daemon(Child);

impl std::ops::Deref for Daemon {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Daemon {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Stop a daemon a failed test left behind (e.g. a detached one).
        if let Ok(mut client) = Client::connect(&self.socket) {
            let _ = client.request(Request::Quit);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait_for(mut cond: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("daemon did not exit");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn current_preset(sb: &Sandbox) -> String {
    let st = sb.json(&["status"]);
    st["instances"][0]["preset"].as_str().unwrap().to_owned()
}

#[test]
fn control_commands_against_a_headless_daemon() {
    let sb = Sandbox::new("control");

    // Not running yet: friendly message and exit status 3.
    let out = sb.run(&["next"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("sonolux daemon"));

    let mut daemon = sb.start_daemon();
    #[cfg(unix)]
    {
        let mode = std::fs::metadata(sb.socket.parent().unwrap()).unwrap();
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777, 0o700);
    }

    // A second daemon refuses to start.
    let second = sb.run(&["daemon", "--headless"]);
    assert_eq!(second.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));

    // Status and listings.
    let st = sb.json(&["status"]);
    assert_eq!(st["platform"], "headless");
    assert_eq!(st["audio_backend"], "synthetic");
    assert_eq!(st["instances"][0]["name"], "desktop");
    assert_eq!(st["instances"][0]["preset"], "alpha");
    let human = sb.ok(&["status"]);
    assert!(human.contains("desktop") && human.contains("alpha"), "{human}");
    let presets = sb.json(&["list", "presets"]);
    let ids: Vec<&str> = presets.as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    for id in ["alpha", "beta", "gamma"] {
        assert!(ids.contains(&id), "{ids:?}");
    }
    assert!(sb.ok(&["list", "presets"]).contains("Test beta"));
    assert!(sb.json(&["list", "outputs"]).as_array().unwrap().is_empty());

    // Switching.
    assert!(sb.ok(&["next"]).contains("desktop: Test beta (beta)"));
    assert_eq!(current_preset(&sb), "beta");
    sb.ok(&["prev"]);
    assert_eq!(current_preset(&sb), "alpha");
    // "gamma" is not desktop-ready: the desktop layer refuses it.
    let opaque = sb.run(&["set", "gamma", "--instance", "desktop"]);
    assert_eq!(opaque.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&opaque.stderr).contains("not desktop-ready"));
    assert_eq!(current_preset(&sb), "alpha");
    sb.ok(&["set", "beta", "--instance", "desktop"]);
    assert_eq!(current_preset(&sb), "beta");
    let bad = sb.run(&["set", "nope"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown preset"));
    assert_eq!(sb.run(&["next", "--instance", "ghost"]).status.code(), Some(1));

    // Parameters, palette, opacity, pause.
    assert!(sb.ok(&["param", "speed", "9"]).contains("speed=4"));
    assert_eq!(sb.run(&["param", "warp", "1"]).status.code(), Some(1));
    sb.ok(&["opacity", "0.5"]);
    sb.ok(&["palette", "auto"]);
    sb.ok(&["pause"]);
    let st = sb.json(&["status"]);
    assert_eq!(st["instances"][0]["paused"], true);
    assert_eq!(st["instances"][0]["palette"], "auto");
    assert_eq!(st["instances"][0]["opacity"], 0.5);
    assert!(sb.ok(&["toggle"]).contains("playing"));

    // Instances.
    sb.ok(&["fullscreen", "--preset", "beta"]);
    let inst = sb.json(&["list", "instances"]);
    assert_eq!(inst.as_array().unwrap().len(), 2);
    assert_eq!(inst[1]["name"], "fullscreen");
    assert_eq!(inst[1]["mode"], "fullscreen");
    sb.ok(&["stop", "fullscreen"]);
    sb.ok(&["start", "extra", "--mode", "window", "--preset", "alpha"]);
    assert!(sb.ok(&["list", "instances"]).contains("extra"));
    sb.ok(&["stop", "--instance", "extra"]);

    // Reload picks up config changes.
    std::fs::write(
        sb.root.join("config/sonolux/config.toml"),
        format!("{AUDIO}[playlist]\npresets = [\"beta\"]\nshuffle = false\n[render]\npalette = \"auto\"\n"),
    )
    .unwrap();
    sb.ok(&["reload"]);
    sb.ok(&["next"]);
    assert_eq!(current_preset(&sb), "beta");
    std::fs::write(sb.root.join("config/sonolux/config.toml"), "[render]\nfps = 0\n").unwrap();
    assert_eq!(sb.run(&["reload"]).status.code(), Some(1));

    // Events: the CLI's `subscribe` prints the next preset change.
    let mut sub = Daemon(
        sb.command()
            .args(["subscribe", "--json", "--count", "1", "--timeout", "20"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while sub.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "subscribe never saw an event");
        sb.ok(&["random"]);
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut line = String::new();
    BufReader::new(sub.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let event: Event = serde_json::from_str(&line).unwrap();
    assert!(matches!(event, Event::PresetChanged { ref instance, .. } if instance == "desktop"), "{line}");

    // A raw client also sees the shutdown event.
    let mut watcher = Client::connect(&sb.socket).unwrap();
    assert_eq!(watcher.request(Request::Subscribe { levels: false }).unwrap(), Response::Ok);

    // Quit: the daemon exits cleanly and removes its socket.
    assert!(sb.ok(&["quit"]).contains("stopped"));
    assert!(!sb.socket.exists());
    assert!(wait_exit(&mut daemon).success());
    let mut saw_shutdown = false;
    while let Ok(ev) = watcher.next_event(Some(Duration::from_secs(2))) {
        saw_shutdown |= ev == Event::ShuttingDown;
    }
    assert!(saw_shutdown);
    assert_eq!(sb.run(&["status"]).status.code(), Some(3));
}

#[cfg(unix)]
#[test]
fn sigterm_shuts_down_gracefully_and_stale_sockets_are_replaced() {
    let sb = Sandbox::new("signals");
    let mut daemon = sb.start_daemon();
    let pid = daemon.id().to_string();
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    assert!(wait_exit(&mut daemon).success());
    assert!(!sb.socket.exists(), "socket removed on SIGTERM");

    // Leave a stale socket behind (as after a crash): the next daemon replaces it.
    drop(std::os::unix::net::UnixListener::bind(&sb.socket).unwrap());
    assert!(sb.socket.exists());
    let mut daemon = sb.start_daemon();
    sb.ok(&["ping"]);
    let pid = daemon.id().to_string();
    assert!(Command::new("kill").args(["-INT", &pid]).status().unwrap().success());
    assert!(wait_exit(&mut daemon).success());
    assert!(!sb.socket.exists());
}

#[test]
fn detach_returns_once_the_daemon_answers() {
    let sb = Sandbox::new("detach");
    let out = sb.ok(&["daemon", "--headless", "--detach"]);
    assert!(out.contains("started"), "{out}");
    sb.ok(&["ping"]);
    sb.ok(&["quit"]);
    assert!(!sb.socket.exists());
}

#[test]
fn config_commands_work_without_a_daemon() {
    let sb = Sandbox::new("config");
    let cfg = sb.root.join("config/sonolux/config.toml");
    std::fs::remove_file(&cfg).unwrap();
    let shown = PathBuf::from(sb.ok(&["config", "path"]).trim_end());
    assert_eq!(shown.canonicalize().ok(), None, "it does not exist");
    assert!(shown.ends_with(if cfg!(windows) {
        "config/Sonolux/config.toml"
    } else {
        "config/sonolux/config.toml"
    }));
    assert!(sb.ok(&["config", "check"]).contains("defaults"));
    sb.ok(&["config", "init"]);
    assert!(cfg.exists());
    assert_eq!(sb.run(&["config", "init"]).status.code(), Some(1));
    assert!(sb.ok(&["config", "check"]).contains("valid"));
    std::fs::write(&cfg, "[render]\nfsp = 30\n").unwrap();
    let out = sb.run(&["config", "check"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("render.fsp"));
    std::fs::write(&cfg, "[render]\nfps = \"fast\"\n").unwrap();
    assert!(!sb.run(&["config", "check"]).status.success());
    assert!(sb.ok(&["config", "show", "--default"]).contains("[[instance]]"));
}

#[test]
fn errors_listings_and_bad_configs_without_a_daemon() {
    let sb = Sandbox::new("offline");
    // Presets and palettes come from the local library (user presets included).
    let presets = sb.json(&["list", "presets"]);
    let ids: Vec<&str> = presets.as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"alpha") && ids.contains(&"bars"), "{ids:?}");
    assert!(sb.ok(&["list", "palettes"]).contains("aurora"));

    // --json errors are JSON on stdout, with the usual exit status.
    let out = sb.run(&["--json", "status"]);
    assert_eq!(out.status.code(), Some(3));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["error"]["kind"], "not_running");
    assert_eq!(sb.run(&["list", "instances"]).status.code(), Some(3));

    // A broken config: `config check` lists every problem (as JSON too), and
    // the daemon refuses to start instead of running with the defaults.
    let cfg = sb.root.join("config/sonolux/config.toml");
    std::fs::write(&cfg, "[render]\nfps = 0\ntransition_secs = nan\n").unwrap();
    let out = sb.run(&["--json", "config", "check"]);
    assert_eq!(out.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["errors"].as_array().unwrap().len(), 2, "{report}");
    let out = sb.run(&["daemon", "--headless"]);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("render.fps"));
    assert!(!sb.socket.exists());
}

#[test]
fn usage_with_and_without_a_daemon() {
    use sonolux_core::usage::{PresetShare, Sample, UsageHistory};
    let sb = Sandbox::new("usage");
    // A saved history, as a visualizer leaves it.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let mut history = UsageHistory::default();
    let presets = [PresetShare { preset: "bars".into(), weight: 1.0, frames: 300 }];
    history.record(&Sample {
        end: now - 60.0,
        secs: 600.0,
        cpu_secs: 90.0,
        frames: 300,
        software: true,
        presets: &presets,
    });
    let file = sb.root.join("state/sonolux/usage.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, history.to_json()).unwrap();

    // No daemon: the saved history.
    let text = sb.ok(&["usage", "--hours"]);
    assert!(text.starts_with("Sonolux is not running"), "{text}");
    assert!(
        text.contains("Last 24 hours: 1 min of CPU time")
            || text.contains("Last 24 hours: 2 min of CPU time"),
        "{text}"
    );
    assert!(text.contains("  bars "), "{text}");
    assert!(text.contains("By hour") && text.contains("Last 7 days"), "{text}");
    let json = sb.json(&["usage"]);
    assert_eq!(json["slots"].as_array().unwrap().len(), history.slots.len(), "{json}");

    // A daemon answers with its own figures too (a headless one keeps them
    // in memory only).
    let mut daemon = sb.start_daemon();
    let json = sb.json(&["usage"]);
    assert!(json["cpus"].as_u64().unwrap() >= 1, "{json}");
    assert_eq!(json["saved"], false);
    assert!(sb.ok(&["usage"]).contains("covers this run only"));
    sb.ok(&["quit"]);
    assert!(wait_exit(&mut daemon).success());
    // The saved file is untouched by a headless daemon (compared as text:
    // parsing may round the last digit of a number).
    assert_eq!(std::fs::read_to_string(&file).unwrap(), history.to_json());
}

#[test]
fn no_instance_starts_when_the_config_says_so() {
    let sb = Sandbox::new("no-default");
    let config = sb.root.join("config/sonolux/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("default_instance = false\n{text}")).unwrap();

    let mut daemon = sb.start_daemon();
    let count = |sb: &Sandbox| sb.json(&["status"])["instances"].as_array().unwrap().len();
    assert_eq!(count(&sb), 0, "nothing starts by itself");
    sb.ok(&["reload"]);
    assert_eq!(count(&sb), 0, "nor after a reload");
    // Asked for, the default instance starts, by name or without one.
    for args in [&["start"][..], &["start", "desktop"]] {
        sb.ok(args);
        assert_eq!(sb.json(&["status"])["instances"][0]["name"], "desktop");
        sb.ok(&["stop", "desktop"]);
        assert_eq!(count(&sb), 0);
    }
    sb.ok(&["quit"]);
    assert!(wait_exit(&mut daemon).success());
}

#[test]
fn the_usage_history_can_be_deleted_and_switched_off() {
    let sb = Sandbox::new("usage-off");
    let file = sb.root.join("state/sonolux/usage.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, sonolux_core::usage::UsageHistory::default().to_json()).unwrap();
    assert!(sb.ok(&["usage", "--clear"]).contains("Deleted the usage history."));
    assert!(!file.exists());
    assert!(sb.ok(&["usage", "--clear"]).contains("There is no saved usage history."));

    let config = sb.root.join("config/sonolux/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("{text}[usage]\nhistory = false\n")).unwrap();
    assert!(sb.ok(&["usage"]).contains("switched off"));
    let mut daemon = sb.start_daemon();
    assert_eq!(sb.json(&["usage"])["switched_off"], true);
    sb.ok(&["quit"]);
    assert!(wait_exit(&mut daemon).success());
    assert!(!file.exists(), "nothing was written");
}

#[test]
fn settings_and_instances_from_the_command_line() {
    let sb = Sandbox::new("settings");
    let config = sb.root.join("config/sonolux/config.toml");
    let file = || std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("# keep me\n{}", file())).unwrap();
    let refused = |args: &[&str], why: &str| {
        let before = file();
        let out = sb.run(args);
        assert!(!out.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(why), "{args:?}: {out:?}");
        assert_eq!(file(), before, "{args:?} left the file alone");
    };

    // Without a daemon: only the file.
    sb.ok(&["config", "set", "render.palette", "ocean"]);
    assert_eq!(sb.ok(&["config", "get", "render.palette"]).trim(), "ocean");
    sb.ok(&["config", "set", "playlist.exclude", "beta"]);
    assert!(file().contains("# keep me") && file().contains("exclude = [\"beta\"]"), "{}", file());
    sb.ok(&["config", "unset", "playlist.exclude"]);
    assert_eq!(sb.json(&["config", "get", "playlist.exclude"]), serde_json::json!([]));
    refused(&["config", "set", "render.fps", "0"], "render.fps");
    refused(&["config", "set", "render.nope", "1"], "no setting called");
    refused(&["config", "unset", "render.nope"], "no setting called");
    refused(&["config", "get", "render.nope"], "no setting called");
    refused(&["config", "set", "instance.desktop.height", "1"], "sonolux instance");
    assert!(
        String::from_utf8_lossy(&sb.run(&["config", "get", "render.post.bloom"]).stderr).contains("not set")
    );

    // With one, changes apply at once.
    let mut daemon = sb.start_daemon();
    sb.ok(&["config", "set", "render.palette", "aurora"]);
    assert_eq!(sb.json(&["status"])["instances"][0]["palette"], "aurora");

    // Instances: add (the default one stays), edit, list, remove.
    sb.ok(&["instance", "add", "side", "anchor=left", "width=20%", "backdrop=0.3", "margin=1,2,3,4"]);
    let names = |sb: &Sandbox| -> Vec<String> {
        let st = sb.json(&["status"]);
        let list = st["instances"].as_array().unwrap();
        list.iter().map(|i| i["name"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(names(&sb), ["desktop", "side"]);
    refused(&["instance", "add", "side"], "already");
    refused(&["instance", "add", "bad name"], "name");
    refused(&["instance", "edit", "side", "opacity=7"], "opacity");
    refused(&["instance", "edit", "side", "glow=1"], "no setting called");
    refused(&["instance", "edit", "side", "name=other"], "renamed");
    refused(&["instance", "edit", "ghost", "opacity=1"], "no instance named");
    sb.ok(&["instance", "edit", "side", "opacity=0.5", "autostart=false", "allow_opaque_presets=true"]);
    let side = |sb: &Sandbox| {
        let all = sb.json(&["instance", "list"]);
        all.as_array().unwrap().iter().find(|i| i["name"] == "side").cloned().unwrap()
    };
    let got = side(&sb);
    assert_eq!((&got["saved"], &got["running"]), (&true.into(), &true.into()), "{got}");
    assert_eq!(got["config"]["margin"], serde_json::json!([1, 2, 3, 4]));
    assert_eq!(got["config"]["autostart"], false);
    let st = sb.json(&["status"]);
    let live = &st["instances"][1];
    assert_eq!((&live["opacity"], &live["allow_opaque_presets"]), (&0.5.into(), &true.into()), "{live}");
    assert!(sb.ok(&["instance", "list"]).contains("by hand"));

    // The layer and the parameters can be kept.
    sb.ok(&["layer", "desktop", "--save", "-i", "side"]);
    assert_eq!(side(&sb)["config"]["layer"], "bottom");
    sb.ok(&["set", "alpha", "-i", "desktop"]);
    sb.ok(&["param", "speed", "2.5", "--save", "-i", "desktop"]);
    assert_eq!(sb.json(&["config", "get", "presets.alpha.speed"]), 2.5);
    sb.ok(&["param", "--reset", "speed", "-i", "desktop"]);
    let speed = |sb: &Sandbox| sb.json(&["param", "--list", "-i", "desktop"])[0]["values"][0][1].clone();
    assert_eq!(speed(&sb), 1.0);
    assert_eq!(sb.json(&["config", "get", "presets.alpha.speed"]), 2.5, "saved until saved again");
    sb.ok(&["param", "--reset", "--save", "-i", "desktop"]);
    assert_eq!(sb.json(&["config", "get", "presets.alpha"]), serde_json::Value::Null);

    // Remove both: nothing is left, and nothing comes back.
    sb.ok(&["instance", "remove", "side"]);
    assert_eq!(names(&sb), ["desktop"]);
    assert!(sb.ok(&["instance", "remove", "desktop"]).contains("Nothing starts with Sonolux now"));
    assert!(names(&sb).is_empty());
    sb.ok(&["reload"]);
    assert!(names(&sb).is_empty());
    assert!(file().contains("# keep me") && file().contains("default_instance = false"), "{}", file());
    refused(&["instance", "remove", "desktop"], "no instance named");
    sb.ok(&["quit"]);
    assert!(wait_exit(&mut daemon).success());
}
