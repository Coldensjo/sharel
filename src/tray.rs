//! The system tray icon (StatusNotifierItem) and its menu.

use anyhow::{Context as _, Result};
use ksni::{Icon, MenuItem, ToolTip, blocking::TrayMethods as _, menu::StandardItem};

use crate::{command::Command, icon};

/// Sizes offered to the panel, which picks the closest to what it needs.
const ICON_SIZES: [u32; 5] = [16, 22, 32, 48, 64];

type Send = Box<dyn Fn(Command) + std::marker::Send + Sync>;

/// What the tray needs to know to label itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    pub recording: bool,
    /// Whether this desktop can record at all.
    pub can_record: bool,
    /// Shortcut labels shown beside the menu items, e.g. `Ctrl + Print`.
    pub capture_shortcut: Option<String>,
    pub gif_shortcut: Option<String>,
    pub video_shortcut: Option<String>,
}

struct ShareLTray {
    state: TrayState,
    send: Send,
    idle_icons: Vec<Icon>,
    recording_icons: Vec<Icon>,
}

fn icons(recording: bool) -> Vec<Icon> {
    ICON_SIZES
        .iter()
        .map(|&size| {
            let mut data = icon::rgba(size, recording);
            // StatusNotifierItem wants ARGB in network byte order.
            for pixel in data.chunks_exact_mut(4) {
                pixel.rotate_right(1);
            }
            Icon {
                width: size as i32,
                height: size as i32,
                data,
            }
        })
        .collect()
}

fn with_shortcut(label: &str, shortcut: &Option<String>) -> String {
    match shortcut {
        Some(shortcut) => format!("{label}    ({shortcut})"),
        None => label.to_owned(),
    }
}

impl ksni::Tray for ShareLTray {
    fn id(&self) -> String {
        "sharel".into()
    }

    fn title(&self) -> String {
        "ShareL".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        if self.state.recording {
            self.recording_icons.clone()
        } else {
            self.idle_icons.clone()
        }
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "ShareL".into(),
            description: if self.state.recording {
                "Recording — click to stop".into()
            } else {
                match &self.state.capture_shortcut {
                    Some(shortcut) => format!("Press {shortcut} to capture a region"),
                    None => "Click for settings".into(),
                }
            },
            ..Default::default()
        }
    }

    /// Left click: the settings window, or stop while recording.
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.send)(if self.state.recording {
            Command::StopRecording
        } else {
            Command::OpenSettings
        });
    }

    /// Middle click: capture straight away.
    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        (self.send)(Command::CaptureRegion);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: String, icon: &str, enabled: bool, command: Command| -> MenuItem<Self> {
            StandardItem {
                label,
                icon_name: icon.into(),
                enabled,
                activate: Box::new(move |tray: &mut Self| (tray.send)(command)),
                ..Default::default()
            }
            .into()
        };
        // While recording, the two record items give way to one that stops.
        let recording: Vec<MenuItem<Self>> = if self.state.recording {
            vec![item(
                "Stop recording".into(),
                "media-playback-stop",
                true,
                Command::StopRecording,
            )]
        } else {
            vec![
                item(
                    with_shortcut("Record GIF", &self.state.gif_shortcut),
                    "media-record",
                    self.state.can_record,
                    Command::RecordGif,
                ),
                item(
                    with_shortcut("Record video", &self.state.video_shortcut),
                    "camera-video",
                    self.state.can_record,
                    Command::RecordVideo,
                ),
            ]
        };
        let mut items = vec![item(
            with_shortcut("Capture region", &self.state.capture_shortcut),
            "transform-crop",
            true,
            Command::CaptureRegion,
        )];
        items.extend(recording);
        items.extend([
            MenuItem::Separator,
            item(
                "Open captures folder".into(),
                "folder-pictures",
                true,
                Command::OpenFolder,
            ),
            item("Settings…".into(), "configure", true, Command::OpenSettings),
            MenuItem::Separator,
            item(
                "Quit ShareL".into(),
                "application-exit",
                true,
                Command::Quit,
            ),
        ]);
        items
    }
}
pub struct Tray {
    handle: ksni::blocking::Handle<ShareLTray>,
}

impl Tray {
    /// Shows the tray icon. `send` runs on the tray's own thread whenever
    /// the user picks something.
    pub fn spawn(
        state: TrayState,
        send: impl Fn(Command) + std::marker::Send + Sync + 'static,
    ) -> Result<Tray> {
        let tray = ShareLTray {
            state,
            send: Box::new(send),
            idle_icons: icons(false),
            recording_icons: icons(true),
        };
        // At login ShareL may start before the panel does; with this the
        // icon appears as soon as a tray host comes up instead of never.
        let handle = tray
            .assume_sni_available(true)
            .spawn()
            .context("could not set up the system tray icon")?;
        Ok(Tray { handle })
    }

    /// Updates the icon and menu if anything changed.
    pub fn set_state(&self, state: TrayState) {
        self.handle.update(move |tray| {
            if tray.state != state {
                tray.state = state;
            }
        });
    }
}
