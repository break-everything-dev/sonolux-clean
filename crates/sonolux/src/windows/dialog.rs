//! The Windows file chooser, for `sonolux pick-image`.

use std::path::PathBuf;

use anyhow::{bail, Result};
use sonolux_core::windows::{from_wide, wide};
use windows_sys::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
    OFN_NOCHANGEDIR, OPENFILENAMEW,
};

/// Ask for a picture; `Ok(None)` when cancelled.
pub fn pick_image(title: &str) -> Result<Option<PathBuf>> {
    let title = wide(title);
    // Pairs of name and patterns, each ended by a zero, then one more.
    let filter = wide("Pictures\0*.png;*.jpg;*.jpeg;*.webp;*.jxl\0");
    let mut path = [0u16; 4096];
    // SAFETY: plain data that may be all zeros; the texts and the buffer it
    // points to outlive the call, and `nMaxFile` is the buffer's length.
    let picked = unsafe {
        let mut ask: OPENFILENAMEW = std::mem::zeroed();
        ask.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ask.lpstrTitle = title.as_ptr();
        ask.lpstrFilter = filter.as_ptr();
        ask.lpstrFile = path.as_mut_ptr();
        ask.nMaxFile = path.len() as u32;
        ask.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
        GetOpenFileNameW(&mut ask) != 0
    };
    if picked {
        return Ok(Some(PathBuf::from(from_wide(&path))));
    }
    // SAFETY: no preconditions. 0 means that the user cancelled.
    match unsafe { CommDlgExtendedError() } {
        0 => Ok(None),
        code => bail!("the file chooser failed (error {code:#x})"),
    }
}
