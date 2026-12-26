//! `sonolux gui`, `sonolux completions`, `sonolux man`.

#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Context, Result};
use clap::CommandFactory;

use crate::cli::{Cli, GlobalArgs};

#[cfg(windows)]
#[path = "../windows/dialog.rs"]
mod dialog;

/// Become `sonolux-gui` (looked up next to this binary first).
/// `--gpu` is passed on as `SONOLUX_GPU`, which the control panel honours.
pub fn gui(global: &GlobalArgs, args: &[String]) -> Result<()> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(format!("sonolux-gui{}", std::env::consts::EXE_SUFFIX))));
    let program = sibling
        .filter(|p| p.is_file())
        .or_else(|| super::find_in_path("sonolux-gui"))
        .ok_or_else(|| anyhow!("sonolux-gui is not installed (it is built from the sonolux-gui crate)"))?;
    let mut cmd = Command::new(&program);
    if let Some(gpu) = global.gpu {
        cmd.env("SONOLUX_GPU", gpu.as_str());
    }
    cmd.args(args);
    #[cfg(unix)]
    return Err(anyhow!(cmd.exec()).context(format!("cannot start {}", program.display())));
    // A window of its own: the console is free again at once.
    #[cfg(windows)]
    cmd.spawn().map(|_| ()).with_context(|| format!("cannot start {}", program.display()))
}

/// Print a completion script for `shell` to stdout.
pub fn completions(shell: clap_complete::Shell) {
    clap_complete::generate(shell, &mut Cli::command(), "sonolux", &mut std::io::stdout());
}

/// Write `sonolux.1` and one page per subcommand (`sonolux-run.1`...) into `dir`.
pub fn man(dir: &Path) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let cmd = Cli::command();
    let mut written = Vec::new();
    write_page(&cmd, "sonolux", dir, &mut written)?;
    for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
        let name = format!("sonolux-{}", sub.get_name());
        let sub = sub.clone().name(name.clone()).version(cmd.get_version().unwrap_or_default().to_owned());
        write_page(&sub, &name, dir, &mut written)?;
        for nested in sub.get_subcommands() {
            let nested_name = format!("{name}-{}", nested.get_name());
            let nested = nested.clone().name(nested_name.clone());
            write_page(&nested, &nested_name, dir, &mut written)?;
        }
    }
    Ok(written)
}

fn write_page(cmd: &clap::Command, name: &str, dir: &Path, written: &mut Vec<PathBuf>) -> Result<()> {
    let mut buf = Vec::new();
    clap_mangen::Man::new(cmd.clone())
        .render(&mut buf)
        .with_context(|| format!("cannot render {name}(1)"))?;
    let path = dir.join(format!("{name}.1"));
    std::fs::write(&path, buf).with_context(|| format!("cannot write {}", path.display()))?;
    written.push(path);
    Ok(())
}

/// `sonolux pick-image`: ask the user for a picture with the desktop's own
/// file chooser (the XDG desktop portal, else zenity or kdialog; the Windows
/// one). Prints its
/// path; prints nothing when the user cancels.
pub fn pick_image(title: &str) -> Result<()> {
    #[cfg(windows)]
    let picked = dialog::pick_image(title)?;
    #[cfg(unix)]
    let picked = match portal_pick_image(title) {
        Ok(picked) => picked,
        Err(portal_error) => {
            tracing::debug!("file chooser portal: {portal_error}");
            dialog_pick_image(title)
                .map_err(|e| anyhow!("no file chooser is available ({portal_error}; {e})"))?
        }
    };
    if let Some(path) = picked {
        println!("{}", path.display());
    }
    Ok(())
}

/// MIME types offered by the file chooser's "Images" filter.
#[cfg(unix)]
const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/jxl"];

/// `org.freedesktop.portal.FileChooser.OpenFile`; `Ok(None)` when cancelled.
#[cfg(unix)]
fn portal_pick_image(title: &str) -> Result<Option<PathBuf>> {
    use std::collections::HashMap;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    let conn = zbus::blocking::Connection::session()?;
    let sender =
        conn.unique_name().ok_or_else(|| anyhow!("no D-Bus name"))?.trim_start_matches(':').replace('.', "_");
    let token = format!("sonolux_{}", std::process::id());
    // Listen for the answer before asking (the portal may answer at once).
    let request_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let listen = |path: &str| -> Result<zbus::blocking::proxy::SignalIterator<'static>> {
        let proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            path.to_owned(),
            "org.freedesktop.portal.Request",
        )?;
        Ok(proxy.receive_signal("Response")?)
    };
    let mut responses = listen(&request_path)?;
    let chooser = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )?;
    let filter: Vec<(u32, &str)> = IMAGE_TYPES.iter().map(|t| (1u32, *t)).collect();
    let filters = vec![("Images", filter)];
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("modal", Value::from(true));
    options.insert("filters", Value::from(filters.clone()));
    options.insert("current_filter", Value::from(filters[0].clone()));
    let handle: OwnedObjectPath = chooser.call("OpenFile", &("", title, options))?;
    if handle.as_str() != request_path {
        // An old portal that ignores handle_token.
        responses = listen(handle.as_str())?;
    }
    let message = responses.next().ok_or_else(|| anyhow!("the file chooser went away"))?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = message.body().deserialize()?;
    match code {
        0 => {}
        1 => return Ok(None),
        _ => return Err(anyhow!("the file chooser failed")),
    }
    let uris: Vec<String> = results
        .get("uris")
        .and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok())
        .unwrap_or_default();
    let Some(uri) = uris.first() else { return Ok(None) };
    crate::background::expand(uri).map(Some).map_err(|e| anyhow!(e))
}

/// zenity or kdialog; `Ok(None)` when cancelled.
#[cfg(unix)]
fn dialog_pick_image(title: &str) -> Result<Option<PathBuf>> {
    let home = std::env::var("HOME").unwrap_or_default();
    let tries: [(&str, Vec<String>); 2] = [
        (
            "zenity",
            vec![
                "--file-selection".into(),
                format!("--title={title}"),
                "--file-filter=Images | *.png *.jpg *.jpeg *.webp *.jxl".into(),
            ],
        ),
        (
            "kdialog",
            vec![
                "--title".into(),
                title.into(),
                "--getopenfilename".into(),
                home,
                "image/png image/jpeg image/webp image/jxl".into(),
            ],
        ),
    ];
    for (program, args) in tries {
        let Some(bin) = super::find_in_path(program) else { continue };
        let out = Command::new(bin).args(&args).stdin(std::process::Stdio::null()).output()?;
        let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && !path.is_empty() {
            return Ok(Some(PathBuf::from(path)));
        }
        // Both exit with 1 when cancelled, and also when they cannot show
        // a window at all: then the next one may.
        let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
        if stderr.contains("display") || stderr.contains("could not connect") || out.status.code() != Some(1)
        {
            tracing::debug!("{program}: {}", stderr.trim());
            continue;
        }
        return Ok(None);
    }
    Err(anyhow!("neither zenity nor kdialog can show a window"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn man_pages_are_written() {
        let dir = std::env::temp_dir().join(format!("sonolux-man-{}", std::process::id()));
        let pages = man(&dir).unwrap();
        assert!(pages.iter().any(|p| p.ends_with("sonolux.1")));
        assert!(pages.iter().any(|p| p.ends_with("sonolux-render.1")));
        assert!(pages.iter().any(|p| p.ends_with("sonolux-config-check.1")));
        let main = std::fs::read_to_string(dir.join("sonolux.1")).unwrap();
        assert!(main.contains("sound made light"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn completions_generate() {
        let mut out = Vec::new();
        clap_complete::generate(clap_complete::Shell::Bash, &mut Cli::command(), "sonolux", &mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("fullscreen") && text.contains("subscribe"));
    }
}
