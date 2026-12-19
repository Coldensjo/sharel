//! Putting captures on the clipboard.
//!
//! On Wayland an app may only set the clipboard while one of its windows
//! has focus, and by the time a capture is saved the picker is gone. So
//! there the job goes to `wl-copy`, which also keeps serving the data
//! after ShareL moves on. Elsewhere (X11) the toolkit's clipboard works.

use std::{
    io::Write as _,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail};

use crate::paths;

/// The helper used on this session, if any.
pub fn helper() -> Option<&'static str> {
    (std::env::var_os("WAYLAND_DISPLAY").is_some() && paths::find_program("wl-copy").is_some())
        .then_some("wl-copy")
}

/// Copies a PNG as an image. `Ok(false)` means there is no helper here and
/// the caller should use the toolkit's clipboard instead.
pub fn copy_png(png: &[u8]) -> Result<bool> {
    if helper().is_none() {
        return Ok(false);
    }
    wl_copy("image/png", png)?;
    Ok(true)
}

/// Copies a file reference, which file managers and chat apps paste as the
/// file itself. `Ok(false)` as for [`copy_png`].
pub fn copy_file(path: &Path) -> Result<bool> {
    if helper().is_none() {
        return Ok(false);
    }
    wl_copy(
        "text/uri-list",
        format!("{}\r\n", file_uri(path)).as_bytes(),
    )?;
    Ok(true)
}

fn wl_copy(mime: &str, data: &[u8]) -> Result<()> {
    let mut child = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("starting wl-copy")?;
    child
        .stdin
        .take()
        .expect("stdin was piped")
        .write_all(data)
        .context("sending data to wl-copy")?;
    // wl-copy hands the data to a background copy of itself and returns.
    let status = child.wait().context("waiting for wl-copy")?;
    if !status.success() {
        bail!("wl-copy failed ({status})");
    }
    Ok(())
}

/// `file://` URI for a path, percent-encoding what must be.
pub fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                uri.push(byte as char)
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_are_percent_encoded() {
        assert_eq!(
            file_uri(Path::new("/home/me/Pictures/ShareL/a.png")),
            "file:///home/me/Pictures/ShareL/a.png"
        );
        assert_eq!(
            file_uri(Path::new("/tmp/Screenshot 2026-01-02 10.00.00 #1.gif")),
            "file:///tmp/Screenshot%202026-01-02%2010.00.00%20%231.gif"
        );
        assert_eq!(file_uri(Path::new("/tmp/é")), "file:///tmp/%C3%A9");
    }
}
