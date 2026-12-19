//! Global shortcuts, registered with KDE Plasma's KGlobalAccel service
//! (the same on Wayland and X11 sessions).
//!
//! Where that is unavailable, `sharel capture`, `sharel gif` and
//! `sharel video` can be bound in the desktop's own shortcut settings; they
//! talk to the running instance.

pub mod keys;
mod kglobalaccel;

use std::{collections::HashMap, sync::Arc};

pub use keys::Hotkey;

use crate::config;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    CaptureRegion,
    RecordGif,
    RecordVideo,
}

impl Action {
    pub const ALL: [Action; 3] = [
        Action::CaptureRegion,
        Action::RecordGif,
        Action::RecordVideo,
    ];

    /// Stable identifier used when registering with the desktop.
    pub fn id(self) -> &'static str {
        match self {
            Action::CaptureRegion => "capture-region",
            Action::RecordGif => "record-gif",
            Action::RecordVideo => "record-video",
        }
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|action| action.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Action::CaptureRegion => "Capture region",
            Action::RecordGif => "Record GIF",
            Action::RecordVideo => "Record video",
        }
    }

    pub fn default_hotkey(self) -> &'static str {
        match self {
            Action::CaptureRegion => config::DEFAULT_CAPTURE_HOTKEY,
            Action::RecordGif => config::DEFAULT_GIF_HOTKEY,
            Action::RecordVideo => config::DEFAULT_VIDEO_HOTKEY,
        }
    }

    /// This action's shortcut as written in the settings.
    pub fn configured(self, hotkeys: &config::Hotkeys) -> &String {
        match self {
            Action::CaptureRegion => &hotkeys.capture_region,
            Action::RecordGif => &hotkeys.record_gif,
            Action::RecordVideo => &hotkeys.record_video,
        }
    }

    pub fn configured_mut(self, hotkeys: &mut config::Hotkeys) -> &mut String {
        match self {
            Action::CaptureRegion => &mut hotkeys.capture_region,
            Action::RecordGif => &mut hotkeys.record_gif,
            Action::RecordVideo => &mut hotkeys.record_video,
        }
    }
}

/// What became of one action's shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The shortcut is live.
    Bound,
    /// No shortcut is configured.
    Unset,
    /// Something else already owns the combination; the text names it.
    Conflict(String),
    /// The shortcut could not be set up; the text says why.
    Failed(String),
}

pub type Trigger = Arc<dyn Fn(Action) + Send + Sync>;

pub struct Hotkeys {
    service: Option<kglobalaccel::KGlobalAccel>,
    statuses: HashMap<Action, Status>,
    unavailable: Option<String>,
}

impl Hotkeys {
    /// Connects to the desktop's shortcut service. `trigger` runs on a
    /// background thread whenever a shortcut is pressed.
    pub fn start(trigger: Trigger) -> Hotkeys {
        match kglobalaccel::KGlobalAccel::connect(trigger) {
            Ok(service) => Hotkeys {
                service: Some(service),
                statuses: HashMap::new(),
                unavailable: None,
            },
            Err(error) => {
                log::warn!("global shortcuts are unavailable: {error:#}");
                Hotkeys {
                    service: None,
                    statuses: HashMap::new(),
                    unavailable: Some(
                        "Global shortcuts need KDE Plasma. On this desktop, bind the commands \
                         “sharel capture”, “sharel gif” and “sharel video” in its own shortcut \
                         settings instead."
                            .to_owned(),
                    ),
                }
            }
        }
    }

    /// Registers the configured shortcuts, replacing any earlier ones.
    pub fn apply(&mut self, config: &config::Hotkeys) {
        let (bindings, invalid) = plan(config);
        self.statuses = match &mut self.service {
            Some(service) => service.bind(&bindings),
            None => HashMap::new(),
        };
        self.statuses.extend(invalid);
        for (action, status) in &self.statuses {
            match status {
                Status::Conflict(owner) => {
                    log::warn!("shortcut for “{}” is taken by {owner}", action.label())
                }
                Status::Failed(reason) => {
                    log::warn!("shortcut for “{}” failed: {reason}", action.label())
                }
                Status::Bound | Status::Unset => {}
            }
        }
    }

    /// One line for each shortcut that is set but does not work.
    pub fn problems(&self) -> Vec<String> {
        Action::ALL
            .iter()
            .filter_map(|action| match self.statuses.get(action)? {
                Status::Conflict(owner) => {
                    Some(format!("{}: already used by {owner}", action.label()))
                }
                Status::Failed(reason) => Some(format!("{}: {reason}", action.label())),
                Status::Bound | Status::Unset => None,
            })
            .collect()
    }

    /// Releases every shortcut until the next [`Hotkeys::apply`], so the
    /// settings window can see the keys while recording a new shortcut.
    pub fn suspend(&mut self) {
        if let Some(service) = &mut self.service {
            service.suspend();
        }
    }

    pub fn status(&self, action: Action) -> Option<&Status> {
        self.statuses.get(&action)
    }

    /// The name of the shortcut service in use.
    pub fn backend_name(&self) -> Option<&'static str> {
        self.service.as_ref().map(|_| "KDE global shortcuts")
    }

    /// Why shortcuts cannot work at all on this desktop, if so.
    pub fn unavailable(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }
}

/// Works out what to register for each action, and which settings cannot
/// be registered at all (with the reason).
fn plan(config: &config::Hotkeys) -> (Vec<(Action, Option<Hotkey>)>, HashMap<Action, Status>) {
    let mut bindings: Vec<(Action, Option<Hotkey>)> = Vec::new();
    let mut invalid = HashMap::new();
    for action in Action::ALL {
        let hotkey = match keys::parse_optional(action.configured(config)) {
            Ok(hotkey) => hotkey,
            Err(error) => {
                invalid.insert(action, Status::Failed(error.to_string()));
                None
            }
        };
        // Two actions on one combination: the earlier one keeps it.
        let taken_by = hotkey.as_ref().and_then(|hotkey| {
            bindings
                .iter()
                .find(|(_, other)| other.as_ref() == Some(hotkey))
                .map(|(other, _)| *other)
        });
        match taken_by {
            Some(other) => {
                invalid.insert(
                    action,
                    Status::Failed(format!("Already used for “{}”", other.label())),
                );
                bindings.push((action, None));
            }
            None => bindings.push((action, hotkey)),
        }
    }
    (bindings, invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotkeys(capture: &str, gif: &str, video: &str) -> config::Hotkeys {
        config::Hotkeys {
            capture_region: capture.into(),
            record_gif: gif.into(),
            record_video: video.into(),
        }
    }

    #[test]
    fn problems_name_the_shortcuts_that_do_not_work() {
        let hotkeys = Hotkeys {
            service: None,
            statuses: HashMap::from([
                (Action::CaptureRegion, Status::Bound),
                (
                    Action::RecordGif,
                    Status::Conflict("Spectacle (Capture Entire Desktop)".into()),
                ),
                (Action::RecordVideo, Status::Unset),
            ]),
            unavailable: None,
        };
        assert_eq!(
            hotkeys.problems(),
            ["Record GIF: already used by Spectacle (Capture Entire Desktop)"]
        );
    }

    #[test]
    fn defaults_are_valid_and_distinct() {
        let (bindings, invalid) = plan(&config::Hotkeys::default());
        assert!(invalid.is_empty(), "{invalid:?}");
        assert_eq!(bindings.len(), Action::ALL.len());
        for (index, (_, hotkey)) in bindings.iter().enumerate() {
            let hotkey = hotkey
                .as_ref()
                .expect("every action has a default shortcut");
            assert!(hotkey.qt_code().is_some());
            assert!(
                bindings[..index]
                    .iter()
                    .all(|(_, other)| other.as_ref() != Some(hotkey)),
                "{hotkey} is used twice"
            );
        }
        for action in Action::ALL {
            assert_eq!(
                action.configured(&config::Hotkeys::default()),
                action.default_hotkey()
            );
            assert_eq!(Action::from_id(action.id()), Some(action));
        }
    }

    #[test]
    fn a_shortcut_used_twice_goes_to_the_first_action() {
        let (bindings, invalid) = plan(&hotkeys("ctrl+f5", "ctrl+f6", "Ctrl + F5"));
        assert!(bindings[0].1.is_some() && bindings[1].1.is_some());
        assert_eq!(bindings[2], (Action::RecordVideo, None));
        assert_eq!(
            invalid.get(&Action::RecordVideo),
            Some(&Status::Failed(
                "Already used for “Capture region”".to_owned()
            ))
        );
    }

    #[test]
    fn empty_and_broken_settings() {
        let (bindings, invalid) = plan(&hotkeys("", "ctrl+nonsense", "f9"));
        assert_eq!(bindings[0], (Action::CaptureRegion, None));
        assert!(
            !invalid.contains_key(&Action::CaptureRegion),
            "empty just means unset"
        );
        assert_eq!(bindings[1], (Action::RecordGif, None));
        assert!(matches!(
            invalid.get(&Action::RecordGif),
            Some(Status::Failed(_))
        ));
        assert!(bindings[2].1.is_some());
    }
}
