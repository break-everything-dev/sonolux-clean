//! Keeping OpenGL off the GPU on request (`render.gpu = "software"`).
//!
//! Sonolux never chooses a graphics card. On screen it draws through the
//! compositor's (or X server's) connection, so the driver renders on the GPU
//! the desktop runs on. Software rendering instead points the OpenGL
//! libraries at Mesa's CPU renderer (llvmpipe) through the variables they
//! read when they load:
//!
//! | Variable                         | Value               | Effect                                              |
//! |----------------------------------|---------------------|-----------------------------------------------------|
//! | `LIBGL_ALWAYS_SOFTWARE`          | `1`                 | Mesa renders on the CPU (EGL and GLX)               |
//! | `GALLIUM_DRIVER`                 | `llvmpipe`          | a GPU driver the user named (zink) is not tried first; Mesa falls back to softpipe without LLVM |
//! | `__GLX_VENDOR_LIBRARY_NAME`      | `mesa`              | libglvnd loads Mesa's GLX, not a GPU vendor's       |
//! | `__EGL_VENDOR_LIBRARY_FILENAMES` | Mesa's vendor file  | libglvnd loads only Mesa's EGL (when the file is found) |
//!
//! Their earlier values are kept in [`SAVED_ENV_VAR`], so a process that
//! inherited the software setup (a restart back to the GPU) can put the
//! user's own settings back with [`use_default_rendering`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Whether Sonolux can draw without the graphics card here: Mesa's CPU
/// renderer is part of Linux systems, and Windows has nothing like it.
pub const SOFTWARE_AVAILABLE: bool = cfg!(unix);

/// Holds, as JSON, what the software variables were before
/// [`use_software_rendering`] changed them (`null` = unset).
pub const SAVED_ENV_VAR: &str = "SONOLUX_SAVED_GL_ENV";

/// A change to one environment variable: `None` removes it.
pub type EnvChange = (String, Option<String>);

/// The software-rendering variables and their values (the EGL vendor file is
/// added when found).
fn software_values(mesa_egl: Option<&Path>) -> Vec<(&'static str, String)> {
    let mut values = vec![
        ("LIBGL_ALWAYS_SOFTWARE", "1".to_owned()),
        ("GALLIUM_DRIVER", "llvmpipe".to_owned()),
        ("__GLX_VENDOR_LIBRARY_NAME", "mesa".to_owned()),
    ];
    if let Some(file) = mesa_egl {
        values.push(("__EGL_VENDOR_LIBRARY_FILENAMES", file.display().to_string()));
    }
    values
}

/// The changes that switch an environment (read through `get`) to software
/// rendering. The first switch records the previous values in
/// [`SAVED_ENV_VAR`]; a process that already inherited a switch keeps that
/// record, so the user's values are never lost.
pub fn software_env_changes(get: impl Fn(&str) -> Option<String>, mesa_egl: Option<&Path>) -> Vec<EnvChange> {
    let values = software_values(mesa_egl);
    let mut changes = Vec::new();
    if get(SAVED_ENV_VAR).is_none() {
        let saved: BTreeMap<&str, Option<String>> = values.iter().map(|(k, _)| (*k, get(k))).collect();
        let json = serde_json::to_string(&saved).unwrap_or_else(|_| "{}".to_owned());
        changes.push((SAVED_ENV_VAR.to_owned(), Some(json)));
    }
    for (key, value) in values {
        if get(key).as_deref() != Some(value.as_str()) {
            changes.push((key.to_owned(), Some(value)));
        }
    }
    changes
}

/// The changes that undo [`software_env_changes`] (nothing when the
/// environment was never switched, so the user's own settings stay).
pub fn default_env_changes(get: impl Fn(&str) -> Option<String>) -> Vec<EnvChange> {
    let Some(json) = get(SAVED_ENV_VAR) else { return Vec::new() };
    let saved: BTreeMap<String, Option<String>> = serde_json::from_str(&json).unwrap_or_default();
    let mut changes: Vec<EnvChange> = saved.into_iter().collect();
    changes.push((SAVED_ENV_VAR.to_owned(), None));
    changes
}

fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

fn apply(changes: &[EnvChange]) {
    for (key, value) in changes {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}

/// Make this process (and its children) render on the CPU.
///
/// Call it at start-up, **before any thread exists** (changing the
/// environment is not thread-safe) and before any OpenGL library is loaded.
/// Returns Mesa's EGL vendor file when one was found.
pub fn use_software_rendering() -> Option<PathBuf> {
    let mesa = mesa_egl_vendor_file();
    apply(&software_env_changes(process_env, mesa.as_deref()));
    mesa
}

/// Undo [`use_software_rendering`] in a process that inherited it. Same
/// rules: before any thread exists.
pub fn use_default_rendering() {
    apply(&default_env_changes(process_env));
}

/// Whether this process was set up for software rendering.
pub fn software_rendering_requested() -> bool {
    std::env::var_os(SAVED_ENV_VAR).is_some()
}

/// Whether an OpenGL renderer name (`GL_RENDERER`) is a CPU renderer.
pub fn is_software_renderer(renderer: &str) -> bool {
    let r = renderer.to_ascii_lowercase();
    ["llvmpipe", "softpipe", "swrast", "software rasterizer", "lavapipe", "basic render driver"]
        .iter()
        .any(|s| r.contains(s))
}

/// Directories libglvnd searches for EGL vendor files.
pub fn egl_vendor_dirs() -> Vec<PathBuf> {
    if let Some(dirs) = std::env::var_os("__EGL_VENDOR_LIBRARY_DIRS").filter(|d| !d.is_empty()) {
        return std::env::split_paths(&dirs).collect();
    }
    let data = std::env::var_os("XDG_DATA_DIRS")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut dirs = vec![PathBuf::from("/etc/glvnd/egl_vendor.d")];
    for dir in std::env::split_paths(&data) {
        let candidate = dir.join("glvnd/egl_vendor.d");
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    let usr = PathBuf::from("/usr/share/glvnd/egl_vendor.d");
    if !dirs.contains(&usr) {
        dirs.push(usr);
    }
    dirs
}

/// Mesa's libglvnd EGL vendor file (`50_mesa.json` on most systems), if
/// installed. Systems without libglvnd have none and need none.
pub fn mesa_egl_vendor_file() -> Option<PathBuf> {
    egl_vendor_files().into_iter().find(|(_, library)| library.contains("libEGL_mesa")).map(|(path, _)| path)
}

/// Every EGL vendor file libglvnd would see, with the library it names.
pub fn egl_vendor_files() -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for dir in egl_vendor_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths.into_iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
            if let Some(library) = std::fs::read_to_string(&path).ok().and_then(|t| vendor_library(&t)) {
                found.push((path, library));
            }
        }
    }
    found
}

/// `ICD.library_path` of an EGL vendor file.
fn vendor_library(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value.get("ICD")?.get("library_path")?.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    fn applied(mut env: HashMap<String, String>, changes: &[EnvChange]) -> HashMap<String, String> {
        for (k, v) in changes {
            match v {
                Some(v) => env.insert(k.clone(), v.clone()),
                None => env.remove(k),
            };
        }
        env
    }

    #[test]
    fn software_and_back_restores_the_users_values() {
        let user = env(&[("GALLIUM_DRIVER", "zink"), ("PATH", "/bin")]);
        let mesa = Path::new("/usr/share/glvnd/egl_vendor.d/50_mesa.json");
        let sw = applied(user.clone(), &software_env_changes(|k| user.get(k).cloned(), Some(mesa)));
        assert_eq!(sw["LIBGL_ALWAYS_SOFTWARE"], "1");
        assert_eq!(sw["GALLIUM_DRIVER"], "llvmpipe");
        assert_eq!(sw["__GLX_VENDOR_LIBRARY_NAME"], "mesa");
        assert_eq!(sw["__EGL_VENDOR_LIBRARY_FILENAMES"], mesa.display().to_string());

        // A restarted process inherits the switch: applying it again keeps
        // the original record.
        let again = software_env_changes(|k| sw.get(k).cloned(), Some(mesa));
        assert!(again.is_empty(), "{again:?}");

        let back = applied(sw.clone(), &default_env_changes(|k| sw.get(k).cloned()));
        assert_eq!(back, user);
    }

    #[test]
    fn default_rendering_leaves_an_untouched_environment_alone() {
        let user = env(&[("LIBGL_ALWAYS_SOFTWARE", "1")]);
        assert!(default_env_changes(|k| user.get(k).cloned()).is_empty());
    }

    #[test]
    fn no_vendor_file_no_vendor_variable() {
        let changes = software_env_changes(|_| None, None);
        assert!(!changes.iter().any(|(k, _)| k == "__EGL_VENDOR_LIBRARY_FILENAMES"));
    }

    #[test]
    fn software_renderers_are_recognised() {
        for r in [
            "llvmpipe (LLVM 19.1.7, 256 bits)",
            "softpipe",
            "Software Rasterizer",
            "D3D12 (Microsoft Basic Render Driver)",
        ] {
            assert!(is_software_renderer(r), "{r}");
        }
        for r in [
            "AMD Radeon RX 6600 (radeonsi, navi23, LLVM 19.1.7, DRM 3.61)",
            "NVIDIA GeForce RTX 3070/PCIe/SSE2",
            "Mesa Intel(R) Graphics (ADL GT2)",
        ] {
            assert!(!is_software_renderer(r), "{r}");
        }
    }

    #[test]
    fn vendor_files_are_read() {
        assert_eq!(
            vendor_library(r#"{"file_format_version":"1.0.0","ICD":{"library_path":"libEGL_mesa.so.0"}}"#),
            Some("libEGL_mesa.so.0".into())
        );
        assert_eq!(vendor_library("not json"), None);
    }
}
