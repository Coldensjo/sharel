//! Colors shared by the picker and the settings window.

use gpui::Rgba;

const fn color(hex: u32) -> Rgba {
    Rgba {
        r: ((hex >> 24) & 0xff) as f32 / 255.0,
        g: ((hex >> 16) & 0xff) as f32 / 255.0,
        b: ((hex >> 8) & 0xff) as f32 / 255.0,
        a: (hex & 0xff) as f32 / 255.0,
    }
}

/// ShareL's teal, used for the screenshot picker and active controls.
pub const ACCENT: Rgba = color(0x14b8a6ff);
/// Recording red, used wherever a GIF is being picked or recorded.
pub const RECORD: Rgba = color(0xef4444ff);

/// Darkening over everything outside the selection.
pub const SHADE: Rgba = color(0x00000080);
/// Lighter darkening while nothing is selected.
pub const SHADE_IDLE: Rgba = color(0x00000040);
/// Background of floating labels.
pub const PILL: Rgba = color(0x111827eb);

/// The font family for ShareL's own text: the desktop's default sans-serif.
pub fn ui_font() -> gpui::SharedString {
    static FONT: std::sync::OnceLock<gpui::SharedString> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        // GPUI's built-in default is a font most systems do not have.
        let family = std::process::Command::new("fc-match")
            .args(["--format", "%{family}", "sans-serif"])
            .stdin(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            // A font can carry several names: "Noto Sans,Noto Sans Display".
            .and_then(|families| {
                families
                    .split(',')
                    .next()
                    .map(|name| name.trim().to_owned())
            })
            .filter(|family| !family.is_empty())
            .unwrap_or_else(|| "DejaVu Sans".to_owned());
        family.into()
    })
    .clone()
}

/// Colors of the settings window, light or dark to match the desktop.
#[derive(Clone, Copy)]
pub struct Palette {
    pub background: Rgba,
    pub card: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub control: Rgba,
    pub control_hover: Rgba,
    pub track: Rgba,
    pub warning: Rgba,
}

pub fn palette(appearance: gpui::WindowAppearance) -> Palette {
    use gpui::WindowAppearance::*;
    match appearance {
        Dark | VibrantDark => Palette {
            background: color(0x15181dff),
            card: color(0x1e2229ff),
            border: color(0xffffff1a),
            text: color(0xf1f5f9ff),
            muted: color(0x9aa4b2ff),
            control: color(0xffffff14),
            control_hover: color(0xffffff26),
            track: color(0xffffff2e),
            warning: color(0xfbbf24ff),
        },
        Light | VibrantLight => Palette {
            background: color(0xf3f4f6ff),
            card: color(0xffffffff),
            border: color(0x0000001f),
            text: color(0x111827ff),
            muted: color(0x5b6472ff),
            control: color(0x0000000f),
            control_hover: color(0x0000001f),
            track: color(0x00000033),
            warning: color(0xb45309ff),
        },
    }
}
