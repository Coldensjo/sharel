//! Naming and writing capture files.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use jiff::Zoned;

use crate::{bitmap::Bitmap, config};

/// Characters that cannot appear in a file name on common filesystems.
const FORBIDDEN: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0'];

/// Expands a `strftime`-style pattern into a file name (no extension). A
/// pattern that does not parse falls back to the default one rather than
/// losing the capture.
pub fn file_stem(pattern: &str, now: &Zoned) -> String {
    let name = jiff::fmt::strtime::format(pattern, now)
        .or_else(|error| {
            log::warn!("file name pattern {pattern:?} is invalid ({error}); using the default");
            jiff::fmt::strtime::format(config::FILENAME_PRESETS[0], now)
        })
        .unwrap_or_else(|_| "ShareL".to_owned());
    let cleaned: String = name
        .chars()
        .map(|c| {
            if FORBIDDEN.contains(&c) || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_owned();
    if cleaned.is_empty() {
        "ShareL".to_owned()
    } else {
        cleaned
    }
}

/// The folder a capture taken at `now` belongs in.
pub fn folder(output: &config::Output, now: &Zoned) -> PathBuf {
    if output.monthly_folders {
        output.folder.join(now.strftime("%Y-%m").to_string())
    } else {
        output.folder.clone()
    }
}

/// Picks a path for a new capture, creating its folder. Never returns a path
/// that already exists: a second capture in the same second gets `_2`.
pub fn new_path(output: &config::Output, extension: &str, now: &Zoned) -> Result<PathBuf> {
    let folder = folder(output, now);
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let stem = file_stem(&output.filename, now);
    Ok(unique_path(&folder, &stem, extension))
}

fn unique_path(folder: &Path, stem: &str, extension: &str) -> PathBuf {
    let mut path = folder.join(format!("{stem}.{extension}"));
    let mut counter = 2;
    while path.exists() {
        path = folder.join(format!("{stem}_{counter}.{extension}"));
        counter += 1;
    }
    path
}

/// Writes a screenshot as PNG and returns where it went.
pub fn save_screenshot(image: &Bitmap, output: &config::Output) -> Result<PathBuf> {
    let path = new_path(output, "png", &Zoned::now())?;
    image.save_png(&path)?;
    Ok(path)
}

/// A human-readable size such as `1.4 MB`.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moment() -> Zoned {
        "2026-12-19T14:03:22[UTC]".parse().unwrap()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sharel-out-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    #[test]
    fn expands_every_preset() {
        let now = moment();
        assert_eq!(
            file_stem(config::FILENAME_PRESETS[0], &now),
            "ShareL_2026-12-19_14-03-22"
        );
        assert_eq!(
            file_stem(config::FILENAME_PRESETS[1], &now),
            "Screenshot 2026-12-19 14.03.22"
        );
        assert_eq!(
            file_stem(config::FILENAME_PRESETS[2], &now),
            "20261219_140322"
        );
    }

    #[test]
    fn strips_characters_filesystems_reject() {
        let now = moment();
        assert_eq!(file_stem("a/b:c %H:%M", &now), "a-b-c 14-03");
    }

    #[test]
    fn invalid_or_empty_patterns_fall_back() {
        let now = moment();
        assert_eq!(file_stem("%!", &now), "ShareL_2026-12-19_14-03-22");
        assert_eq!(file_stem("   ", &now), "ShareL");
    }

    #[test]
    fn monthly_folders_are_optional() {
        let now = moment();
        let mut output = config::Output {
            folder: PathBuf::from("/shots"),
            ..Default::default()
        };
        assert_eq!(folder(&output, &now), PathBuf::from("/shots"));
        output.monthly_folders = true;
        assert_eq!(folder(&output, &now), PathBuf::from("/shots/2026-12"));
    }

    #[test]
    fn never_overwrites_an_existing_capture() {
        let dir = temp_dir("unique");
        let output = config::Output {
            folder: dir.clone(),
            ..Default::default()
        };
        let now = moment();
        let first = new_path(&output, "png", &now).unwrap();
        std::fs::write(&first, b"x").unwrap();
        let second = new_path(&output, "png", &now).unwrap();
        std::fs::write(&second, b"x").unwrap();
        let third = new_path(&output, "png", &now).unwrap();
        assert_eq!(first.file_name().unwrap(), "ShareL_2026-12-19_14-03-22.png");
        assert_eq!(
            second.file_name().unwrap(),
            "ShareL_2026-12-19_14-03-22_2.png"
        );
        assert_eq!(
            third.file_name().unwrap(),
            "ShareL_2026-12-19_14-03-22_3.png"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn saves_a_readable_png() {
        let dir = temp_dir("save");
        let output = config::Output {
            folder: dir.join("nested"),
            ..Default::default()
        };
        let image = Bitmap::filled(5, 4, [9, 8, 7]);
        let path = save_screenshot(&image, &output).unwrap();
        let decoded = Bitmap::decode_png(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (5, 4));
        assert_eq!(decoded.rgb(2, 2), Some([9, 8, 7]));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1_400_000), "1.4 MB");
        assert_eq!(format_size(48_000), "48 KB");
    }
}
