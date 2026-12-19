//! Desktop integration files: the launcher entry, its icon, and autostart.
//!
//! The launcher entry is more than a menu item. KWin only lets an app take
//! screenshots if an installed `.desktop` file names that app's executable
//! and lists `org.kde.KWin.ScreenShot2` as a permitted interface.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use crate::{icon, paths::APP_ID};

fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn entry_path() -> PathBuf {
    data_dir()
        .join("applications")
        .join(format!("{APP_ID}.desktop"))
}

fn icon_path() -> PathBuf {
    data_dir()
        .join("icons/hicolor/scalable/apps")
        .join(format!("{APP_ID}.svg"))
}

fn autostart_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("autostart")
        .join(format!("{APP_ID}.desktop"))
}

/// Quotes a path for a desktop entry's `Exec` key.
fn exec_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    // Plain paths stay bare: KWin matches `Exec` against the executable's
    // path, and older releases compare the two strings verbatim.
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+@,:=".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        return text.into_owned();
    }
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        // Inside double quotes these must be escaped; `%` is a field code.
        match c {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

fn entry(executable: &Path) -> String {
    let exec = exec_quote(executable);
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=ShareL\n\
         GenericName=Screenshot Tool\n\
         Comment=Instant region screenshots, GIF and video recordings\n\
         Exec={exec}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=Utility;Graphics;\n\
         Keywords=screenshot;capture;gif;video;record;region;\n\
         StartupNotify=false\n\
         X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n\
         Actions=Capture;Gif;Video;Settings;\n\
         \n\
         [Desktop Action Capture]\n\
         Name=Capture Region\n\
         Exec={exec} capture\n\
         \n\
         [Desktop Action Gif]\n\
         Name=Record GIF\n\
         Exec={exec} gif\n\
         \n\
         [Desktop Action Video]\n\
         Name=Record Video\n\
         Exec={exec} video\n\
         \n\
         [Desktop Action Settings]\n\
         Name=Settings\n\
         Exec={exec} settings\n"
    )
}

fn autostart_entry(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=ShareL\n\
         Comment=Instant region screenshots, GIF and video recordings\n\
         Exec={}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_quote(executable)
    )
}

/// Writes `contents` unless the file already holds exactly that. Returns
/// whether anything was written.
fn write_if_changed(path: &Path, contents: &str) -> Result<bool> {
    if std::fs::read_to_string(path).is_ok_and(|existing| existing == contents) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(path, contents).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

/// Installs or refreshes the launcher entry and icon for the running
/// executable. Returns whether anything changed on disk.
pub fn install() -> Result<bool> {
    let executable = std::env::current_exe().context("finding the ShareL executable")?;
    let mut changed = write_if_changed(&entry_path(), &entry(&executable))?;
    changed |= write_if_changed(&icon_path(), icon::SVG)?;
    if changed {
        // KDE reads launcher entries from a cache; nudge it to rebuild now
        // rather than whenever it next notices.
        let _ = std::process::Command::new("kbuildsycoca6")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|mut child| {
                std::thread::spawn(move || {
                    let _ = child.wait();
                })
            });
    }
    Ok(changed)
}

/// Removes everything [`install`] and [`set_autostart`] wrote.
pub fn uninstall() -> Result<()> {
    for path in [entry_path(), icon_path(), autostart_path()] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", path.display()));
            }
        }
    }
    Ok(())
}

pub fn is_autostart_enabled() -> bool {
    autostart_path().exists()
}

/// Makes ShareL start (or stop starting) when the user logs in.
pub fn set_autostart(enabled: bool) -> Result<()> {
    let path = autostart_path();
    if enabled {
        let executable = std::env::current_exe().context("finding the ShareL executable")?;
        write_if_changed(&path, &autostart_entry(&executable))?;
    } else {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", path.display()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_names_the_executable_and_the_kwin_permission() {
        let text = entry(Path::new("/opt/sharel/bin/sharel"));
        assert!(text.contains("Exec=/opt/sharel/bin/sharel\n"));
        assert!(text.contains("Exec=/opt/sharel/bin/sharel capture\n"));
        assert!(text.contains("X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n"));
        assert!(text.contains("Icon=org.sharel.ShareL\n"));
    }

    #[test]
    fn exec_paths_are_quoted_safely() {
        assert_eq!(exec_quote(Path::new("/usr/bin/sharel")), "/usr/bin/sharel");
        assert_eq!(exec_quote(Path::new("/a b/sharel")), "\"/a b/sharel\"");
        assert_eq!(exec_quote(Path::new("/a$b/100%")), "\"/a\\$b/100%%\"");
    }

    #[test]
    fn unchanged_files_are_not_rewritten() {
        let dir = std::env::temp_dir().join(format!("sharel-desktop-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let file = dir.join("nested/entry.desktop");
        assert!(write_if_changed(&file, "one").unwrap());
        assert!(!write_if_changed(&file, "one").unwrap());
        assert!(write_if_changed(&file, "two").unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        std::fs::remove_dir_all(&dir).ok();
    }
}
