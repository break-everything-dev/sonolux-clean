//! End-to-end with real surfaces: `sonolux run --mode window` on a private
//! Xvfb display (software GL), controlled over IPC. Skipped when Xvfb is not
//! installed.

#![cfg(unix)]
#![allow(clippy::unwrap_used)] // test helpers: a panic is the right failure

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use sonolux_core::ipc::{Client, Request, Response, StatusInfo};

const BIN: &str = env!("CARGO_BIN_EXE_sonolux");

/// Kills the process when dropped.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn has_xvfb() -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("Xvfb").is_file()))
}

fn status(socket: &Path) -> Option<StatusInfo> {
    match Client::connect(socket).ok()?.request(Request::Status).ok()? {
        Response::Status(st) => Some(st),
        _ => None,
    }
}

fn wait_until<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn window_renders_and_obeys_ipc() {
    if !has_xvfb() {
        eprintln!("Xvfb not installed: skipping");
        return;
    }
    let root: PathBuf = std::env::temp_dir().join(format!("sonolux-xvfb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config/config.toml"), "[audio]\nbackend = \"synthetic\"\n[render]\nfps = 30\n")
        .unwrap();
    // A user preset whose shader does not compile.
    let broken = root.join("data/sonolux/presets/broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(
        broken.join("preset.toml"),
        "id = \"broken\"\nname = \"Broken\"\ndescription = \"test\"\n[[pass]]\nfragment = \"main.frag\"\n",
    )
    .unwrap();
    std::fs::write(broken.join("main.frag"), "void main() { fragColor = vec4(1.0) garbage !!! }\n").unwrap();
    // `-displayfd 1`: Xvfb picks a free display and prints its number once
    // it accepts connections, so there is no clash and no readiness race.
    let mut xvfb = Proc(
        Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "800x600x24", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let stdout = xvfb.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let number = rx.recv_timeout(Duration::from_secs(30)).expect("Xvfb did not start");
    let display = format!(":{}", number.trim());
    assert!(display.len() > 1, "Xvfb printed no display number");

    let socket = root.join("sonolux.sock");
    let log = std::fs::File::create(root.join("run.log")).unwrap();
    let mut run = Proc(
        Command::new(BIN)
            .args(["run", "--mode", "window", "--size", "320x180", "--preset", "bars"])
            .env("DISPLAY", &display)
            .env_remove("WAYLAND_DISPLAY")
            .env("SONOLUX_SOCKET", &socket)
            .env("SONOLUX_CONFIG", root.join("config/config.toml"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("RUST_LOG", "sonolux=debug")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap(),
    );

    // It draws frames (fps > 0) with the requested preset.
    let st = wait_until("frames", 60, || {
        status(&socket).filter(|s| s.instances.first().is_some_and(|i| i.fps > 0.0))
    });
    assert_eq!(st.instances[0].name, "window");
    assert_eq!(st.instances[0].preset, "bars");
    assert_eq!(st.audio_backend, "synthetic");
    assert_ne!(st.platform, "headless");

    // IPC changes what the window shows.
    let mut client = Client::connect(&socket).unwrap();
    client.request(Request::SetPreset { instance: None, preset: "wave".into() }).unwrap();
    wait_until("preset switch", 20, || status(&socket).filter(|s| s.instances[0].preset == "wave"));

    // A preset that fails to compile is reported to whoever asked, and the
    // window keeps showing what it showed (QA M1).
    match client.request(Request::SetPreset { instance: None, preset: "broken".into() }) {
        Err(sonolux_core::ipc::IpcError::Remote { message, .. }) => {
            assert!(message.contains("could not be loaded") && message.contains("keeps wave"), "{message}");
        }
        other => panic!("expected an error, got {other:?}"),
    }
    assert_eq!(status(&socket).unwrap().instances[0].preset, "wave");
    let out = Command::new(BIN).args(["set", "broken"]).env("SONOLUX_SOCKET", &socket).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("could not be loaded"));
    assert_eq!(status(&socket).unwrap().instances[0].preset, "wave");

    // Quit: the process exits and removes its socket.
    client.request(Request::Quit).unwrap();
    let code = wait_until("exit", 20, || run.0.try_wait().unwrap());
    assert!(code.success(), "{}", std::fs::read_to_string(root.join("run.log")).unwrap_or_default());
    assert!(!socket.exists());
    let _ = std::fs::remove_dir_all(&root);
}
