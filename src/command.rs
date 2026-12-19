//! Things ShareL can be told to do, from a shortcut, the tray, or another
//! `sharel` process.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Pick a region and save a screenshot of it.
    CaptureRegion,
    /// Pick a region and record it as a GIF; while recording, stop instead.
    RecordGif,
    /// Pick a region and record it as a video; while recording, stop instead.
    RecordVideo,
    StopRecording,
    OpenSettings,
    OpenFolder,
    Quit,
}

impl Command {
    pub const ALL: [Command; 7] = [
        Command::CaptureRegion,
        Command::RecordGif,
        Command::RecordVideo,
        Command::StopRecording,
        Command::OpenSettings,
        Command::OpenFolder,
        Command::Quit,
    ];

    /// The word used on the command line and between processes.
    pub fn name(self) -> &'static str {
        match self {
            Command::CaptureRegion => "capture",
            Command::RecordGif => "gif",
            Command::RecordVideo => "video",
            Command::StopRecording => "stop",
            Command::OpenSettings => "settings",
            Command::OpenFolder => "folder",
            Command::Quit => "quit",
        }
    }

    pub fn from_name(name: &str) -> Option<Command> {
        Command::ALL
            .into_iter()
            .find(|command| command.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for command in Command::ALL {
            assert_eq!(Command::from_name(command.name()), Some(command));
        }
        assert_eq!(Command::from_name("nope"), None);
    }
}
