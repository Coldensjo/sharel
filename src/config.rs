//! User settings, stored as TOML in `~/.config/sharel/config.toml`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub hotkeys: Hotkeys,
    pub capture: Capture,
    pub output: Output,
    pub gif: Gif,
    pub video: Video,
    pub general: General,
}

pub const DEFAULT_CAPTURE_HOTKEY: &str = "ctrl+print";
pub const DEFAULT_GIF_HOTKEY: &str = "ctrl+shift+print";
pub const DEFAULT_VIDEO_HOTKEY: &str = "ctrl+alt+print";

/// Global shortcuts, written like `ctrl+shift+print`. Empty disables one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub capture_region: String,
    pub record_gif: String,
    pub record_video: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            capture_region: DEFAULT_CAPTURE_HOTKEY.into(),
            record_gif: DEFAULT_GIF_HOTKEY.into(),
            record_video: DEFAULT_VIDEO_HOTKEY.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capture {
    /// Highlight windows and on-screen boxes under the cursor.
    pub snap_to_regions: bool,
    pub magnifier: bool,
    /// Screen pixels shown across the magnifier (odd, so one is centered).
    pub magnifier_pixels: u32,
    /// Size each magnified pixel is drawn at.
    pub magnifier_zoom: u32,
    /// Full-screen guide lines through the cursor.
    pub crosshair: bool,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            snap_to_regions: true,
            magnifier: true,
            magnifier_pixels: 15,
            magnifier_zoom: 9,
            crosshair: true,
        }
    }
}

impl Capture {
    pub const MAGNIFIER_PIXELS: std::ops::RangeInclusive<u32> = 7..=31;
    pub const MAGNIFIER_ZOOM: std::ops::RangeInclusive<u32> = 4..=20;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    pub folder: PathBuf,
    /// `strftime`-style name, without extension.
    pub filename: String,
    /// File captures under a `YYYY-MM` folder inside `folder`.
    pub monthly_folders: bool,
    pub copy_to_clipboard: bool,
    pub play_sound: bool,
    pub notify: bool,
}

/// Filename patterns offered in the settings window.
pub const FILENAME_PRESETS: &[&str] = &[
    "ShareL_%Y-%m-%d_%H-%M-%S",
    "Screenshot %Y-%m-%d %H.%M.%S",
    "%Y%m%d_%H%M%S",
];

impl Default for Output {
    fn default() -> Self {
        Self {
            folder: paths::default_save_dir(),
            filename: FILENAME_PRESETS[0].into(),
            monthly_folders: false,
            copy_to_clipboard: true,
            play_sound: true,
            notify: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gif {
    pub fps: u32,
    pub include_cursor: bool,
    /// Recording stops by itself after this long.
    pub max_seconds: u32,
}

impl Default for Gif {
    fn default() -> Self {
        Self {
            fps: 15,
            include_cursor: true,
            max_seconds: 60,
        }
    }
}

impl Gif {
    pub const FPS: std::ops::RangeInclusive<u32> = 5..=30;
    pub const MAX_SECONDS: std::ops::RangeInclusive<u32> = 5..=300;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    pub fps: u32,
    pub include_cursor: bool,
    /// Recording stops by itself after this long.
    pub max_minutes: u32,
}

impl Default for Video {
    fn default() -> Self {
        Self {
            fps: 30,
            include_cursor: true,
            max_minutes: 10,
        }
    }
}

impl Video {
    pub const FPS: std::ops::RangeInclusive<u32> = 10..=60;
    pub const MAX_MINUTES: std::ops::RangeInclusive<u32> = 1..=120;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct General {
    pub start_at_login: bool,
}

impl Config {
    /// Loads the settings file. A missing file yields the defaults; a broken
    /// one is reported and also yields the defaults, leaving the file alone.
    pub fn load() -> Config {
        Self::load_from(&paths::config_file())
    }

    pub fn load_from(path: &Path) -> Config {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Config::default();
            }
            Err(error) => {
                log::warn!("could not read {}: {error}; using defaults", path.display());
                return Config::default();
            }
        };
        match toml::from_str::<Config>(&text) {
            Ok(config) => config.sanitized(),
            Err(error) => {
                log::warn!("{} is invalid: {error}; using defaults", path.display());
                Config::default()
            }
        }
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&paths::config_file())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self)?;
        // Write-then-rename so a crash never leaves half a settings file.
        let temporary = path.with_extension("toml.tmp");
        std::fs::write(&temporary, text)
            .with_context(|| format!("writing {}", temporary.display()))?;
        std::fs::rename(&temporary, path)
            .with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }

    /// Clamps hand-edited values into the ranges the app supports.
    pub fn sanitized(mut self) -> Config {
        let clamp = |value: u32, range: &std::ops::RangeInclusive<u32>| {
            value.clamp(*range.start(), *range.end())
        };
        self.capture.magnifier_pixels =
            clamp(self.capture.magnifier_pixels, &Capture::MAGNIFIER_PIXELS) | 1;
        self.capture.magnifier_zoom = clamp(self.capture.magnifier_zoom, &Capture::MAGNIFIER_ZOOM);
        self.gif.fps = clamp(self.gif.fps, &Gif::FPS);
        self.gif.max_seconds = clamp(self.gif.max_seconds, &Gif::MAX_SECONDS);
        self.video.fps = clamp(self.video.fps, &Video::FPS);
        self.video.max_minutes = clamp(self.video.max_minutes, &Video::MAX_MINUTES);
        if self.output.filename.trim().is_empty() {
            self.output.filename = FILENAME_PRESETS[0].into();
        }
        if self.output.folder.as_os_str().is_empty() {
            self.output.folder = paths::default_save_dir();
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sharel-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.toml")
    }

    #[test]
    fn missing_file_gives_defaults() {
        let config = Config::load_from(Path::new("/nonexistent/sharel/config.toml"));
        assert_eq!(config, Config::default());
        assert_eq!(config.hotkeys.capture_region, "ctrl+print");
    }

    #[test]
    fn round_trips_through_disk() {
        let path = temp_file("roundtrip");
        let mut config = Config::default();
        config.hotkeys.record_gif = "alt+g".into();
        config.capture.magnifier_zoom = 12;
        config.output.folder = PathBuf::from("/tmp/shots");
        config.gif.fps = 24;
        config.hotkeys.record_video = "meta+shift+v".into();
        config.video.max_minutes = 45;
        config.save_to(&path).unwrap();
        assert_eq!(Config::load_from(&path), config);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn partial_files_keep_other_defaults() {
        let path = temp_file("partial");
        std::fs::write(&path, "[gif]\nfps = 10\n").unwrap();
        let config = Config::load_from(&path);
        assert_eq!(config.gif.fps, 10);
        assert_eq!(config.gif.max_seconds, Gif::default().max_seconds);
        assert_eq!(config.capture, Capture::default());
        // Settings files from before video recording existed still load.
        assert_eq!(config.video, Video::default());
        assert_eq!(config.hotkeys.record_video, DEFAULT_VIDEO_HOTKEY);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let path = temp_file("clamp");
        std::fs::write(
            &path,
            "[capture]\nmagnifier_pixels = 400\nmagnifier_zoom = 0\n[gif]\nfps = 1000\n\
             [video]\nfps = 2\nmax_minutes = 9999\n[output]\nfilename = \"\"\n",
        )
        .unwrap();
        let config = Config::load_from(&path);
        assert_eq!(config.capture.magnifier_pixels, 31);
        assert_eq!(config.capture.magnifier_zoom, 4);
        assert_eq!(config.gif.fps, 30);
        assert_eq!(config.video.fps, 10);
        assert_eq!(config.video.max_minutes, 120);
        assert_eq!(config.output.filename, FILENAME_PRESETS[0]);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn even_magnifier_sizes_become_odd() {
        let mut config = Config::default();
        config.capture.magnifier_pixels = 16;
        assert_eq!(config.sanitized().capture.magnifier_pixels, 17);
    }

    #[test]
    fn broken_file_gives_defaults() {
        let path = temp_file("broken");
        std::fs::write(&path, "this is = = not toml").unwrap();
        assert_eq!(Config::load_from(&path), Config::default());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}
