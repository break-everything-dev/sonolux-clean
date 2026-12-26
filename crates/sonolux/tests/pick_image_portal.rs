//! `sonolux pick-image` asks the desktop portal's file chooser: a private
//! session bus with this test playing the portal (needs `dbus-daemon`;
//! skipped without it).

#![cfg(unix)]
#![allow(clippy::unwrap_used)] // test helpers: a panic is the right failure

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use zbus::message::Type;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn private_bus() -> Option<(Bus, String)> {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
    Some((Bus(child), line.trim().to_owned()))
}

/// Run `sonolux pick-image` against a portal that answers `code` with `uris`.
fn pick(code: u32, uris: &[&str]) -> Option<(String, bool)> {
    let Some((_bus, address)) = private_bus() else {
        eprintln!("skipped: no dbus-daemon");
        return None;
    };
    let conn = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name("org.freedesktop.portal.Desktop")
        .unwrap()
        .build()
        .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_sonolux"))
        .args(["pick-image", "--title", "Pick one"])
        .env("DBUS_SESSION_BUS_ADDRESS", &address)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("PATH", "/nonexistent") // no zenity/kdialog fallback
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for msg in zbus::blocking::MessageIterator::from(&conn) {
        let msg = msg.unwrap();
        let header = msg.header();
        if header.message_type() != Type::MethodCall
            || header.member().map(|m| m.as_str()) != Some("OpenFile")
        {
            continue;
        }
        assert_eq!(header.interface().map(|i| i.as_str()), Some("org.freedesktop.portal.FileChooser"));
        let (_parent, title, options): (String, String, HashMap<String, OwnedValue>) =
            msg.body().deserialize().unwrap();
        assert_eq!(title, "Pick one");
        assert!(options.contains_key("filters"), "offers an image filter");
        let token: String = options["handle_token"].try_clone().unwrap().try_into().unwrap();
        let sender = header.sender().unwrap().to_owned();
        let path = format!(
            "/org/freedesktop/portal/desktop/request/{}/{token}",
            sender.as_str().trim_start_matches(':').replace('.', "_")
        );
        let path = ObjectPath::try_from(path.as_str()).unwrap();
        conn.reply(&header, &(path.clone(),)).unwrap();
        let mut results: HashMap<&str, Value<'_>> = HashMap::new();
        results.insert("uris", Value::from(uris.to_vec()));
        conn.emit_signal(Some(sender), path, "org.freedesktop.portal.Request", "Response", &(code, results))
            .unwrap();
        break;
    }
    let out = child.wait_with_output().unwrap();
    Some((String::from_utf8_lossy(&out.stdout).into_owned(), out.status.success()))
}

#[test]
fn the_chosen_file_is_printed() {
    let Some((stdout, ok)) = pick(0, &["file:///home/me/My%20Pictures/sky.webp"]) else { return };
    assert!(ok);
    assert_eq!(stdout, "/home/me/My Pictures/sky.webp\n");
}

#[test]
fn cancelling_prints_nothing() {
    let Some((stdout, ok)) = pick(1, &[]) else { return };
    assert!(ok);
    assert_eq!(stdout, "");
}
