//! The running application: owns the settings, shortcuts, tray and capture
//! machinery, and turns commands into screenshots and recordings.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use async_channel::Sender;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, Image, ImageFormat, QuitMode,
    SystemNotification, SystemNotificationAction, SystemNotificationResponse, WindowHandle,
};
use jiff::Zoned;

use crate::{
    bitmap::Rect,
    capture::{self, Area, Backend, Shot},
    clipboard,
    command::Command,
    config::Config,
    desktop,
    hotkeys::{self, Hotkeys},
    ipc, output,
    overlay::{Mode, Outcome, Overlay},
    paths,
    record_ui::RecordUi,
    recorder::{self, Finished, Recording},
    settings_ui::{self, SettingsView},
    sound::{Player, Sound},
    tray::{Tray, TrayState},
    video,
};

/// Pause between the picker closing and the first recorded frame, so the
/// picker is really off the screen by then.
const RECORD_START_DELAY: Duration = Duration::from_millis(150);

const TAG_CAPTURE: &str = "capture";
const TAG_NOTICE: &str = "notice";
const TAG_ERROR: &str = "error";
const TAG_SHORTCUTS: &str = "shortcuts";
const ACTION_OPEN: &str = "open";
const ACTION_FOLDER: &str = "folder";

/// Things that happen off the main thread and are handled on it.
pub enum Event {
    Command(Command),
    Recorded(Result<Finished>),
}

pub struct Options {
    /// No settings file existed: greet the user with the settings window.
    pub first_run: bool,
    /// Something to do as soon as the app is up.
    pub command: Option<Command>,
}

enum Activity {
    Idle,
    /// Grabbing the screen for the picker.
    Capturing,
    /// The picker is open. Held so quitting can close it.
    Picking(Entity<Overlay>),
    /// A region to record was picked; recording starts in a moment.
    Preparing(RecordUi),
    Recording {
        recording: Recording,
        ui: RecordUi,
    },
}

/// How a capture got onto the clipboard, or didn't.
enum Clip {
    /// Copying is switched off.
    Off,
    Copied,
    /// No helper on this session; copy through the toolkit instead.
    Toolkit(ClipboardItem),
    Failed(String),
}

struct Saved {
    path: PathBuf,
    detail: String,
    clip: Clip,
}

pub struct ShareL {
    config: Config,
    backend: Result<Arc<dyn Backend>, String>,
    hotkeys: Hotkeys,
    hotkeys_suspended: bool,
    sounds: Player,
    tray: Option<Tray>,
    activity: Activity,
    settings: Option<WindowHandle<SettingsView>>,
    settings_opening: bool,
    last_capture: Option<PathBuf>,
    quit_when_idle: bool,
    events: Sender<Event>,
}

/// Starts ShareL and runs until the user quits it.
pub fn run(options: Options) -> Result<()> {
    let (events, incoming) = async_channel::unbounded::<Event>();
    let socket = paths::socket_path();
    {
        let events = events.clone();
        ipc::serve(&socket, move |command| {
            events.send_blocking(Event::Command(command)).ok();
        })?;
    }

    gpui_platform::application().run(move |cx: &mut App| {
        // ShareL lives in the tray; closing its windows must not end it.
        cx.set_quit_mode(QuitMode::Explicit);
        cx.set_app_identity(paths::APP_ID, "ShareL");

        let app = cx.new(|cx| ShareL::new(events, cx));
        {
            let app = app.clone();
            cx.spawn(async move |cx| {
                while let Ok(event) = incoming.recv().await {
                    app.update(cx, |app, cx| app.handle(event, cx));
                }
            })
            .detach();
        }
        app.update(cx, |app, cx| {
            if options.first_run {
                // Writing the file is what makes the next start not a first.
                if let Err(error) = app.config.save() {
                    log::warn!("could not write the settings file: {error:#}");
                }
                app.open_settings(cx);
            } else {
                // On a first run the settings window shows the same.
                app.warn_about_shortcuts(cx);
            }
            if let Some(command) = options.command {
                app.run_command(command, cx);
            }
        });
    });

    std::fs::remove_file(&socket).ok();
    Ok(())
}

impl ShareL {
    fn new(events: Sender<Event>, cx: &mut Context<Self>) -> Self {
        let config = Config::load();
        // Looking up the desktop's font takes a moment; have it ready
        // before the first picker opens.
        std::thread::spawn(crate::theme::ui_font);
        // Likewise asking ffmpeg what it can encode.
        std::thread::spawn(video::encoder);

        // KWin only hands screenshots to apps with an installed launcher
        // entry, so this comes before anything tries to capture.
        match desktop::install() {
            Ok(true) => log::info!("installed {}", desktop::entry_path().display()),
            Ok(false) => {}
            Err(error) => log::warn!("could not install the launcher entry: {error:#}"),
        }
        if let Err(error) = desktop::set_autostart(config.general.start_at_login) {
            log::warn!("could not update autostart: {error:#}");
        }

        let backend = capture::detect().map_err(|error| format!("{error:#}"));
        match &backend {
            Ok(backend) => log::info!("capturing via {}", backend.name()),
            Err(error) => log::error!("{error}"),
        }

        let trigger: hotkeys::Trigger = Arc::new({
            let events = events.clone();
            move |action| {
                let command = match action {
                    hotkeys::Action::CaptureRegion => Command::CaptureRegion,
                    hotkeys::Action::RecordGif => Command::RecordGif,
                    hotkeys::Action::RecordVideo => Command::RecordVideo,
                };
                events.send_blocking(Event::Command(command)).ok();
            }
        });
        let mut hotkeys = Hotkeys::start(trigger);
        hotkeys.apply(&config.hotkeys);

        let weak = cx.weak_entity();
        cx.on_system_notification_response(move |response, cx| {
            weak.update(cx, |app, cx| app.notification_clicked(response, cx))
                .ok();
        });

        let mut app = ShareL {
            config,
            backend,
            hotkeys,
            hotkeys_suspended: false,
            sounds: Player::new(),
            tray: None,
            activity: Activity::Idle,
            settings: None,
            settings_opening: false,
            last_capture: None,
            quit_when_idle: false,
            events,
        };
        let tray_events = app.events.clone();
        match Tray::spawn(app.tray_state(), move |command| {
            tray_events.send_blocking(Event::Command(command)).ok();
        }) {
            Ok(tray) => app.tray = Some(tray),
            Err(error) => log::warn!("{error:#}"),
        }
        app
    }

    // ----- What the settings window reads and changes -----

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn hotkeys(&self) -> &Hotkeys {
        &self.hotkeys
    }

    /// The capture method in use, or why there is none.
    pub fn capture_backend(&self) -> Result<&'static str, &str> {
        match &self.backend {
            Ok(backend) => Ok(backend.name()),
            Err(error) => Err(error),
        }
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    /// Applies a change to the settings: saves it and updates whatever
    /// depends on it (shortcuts, autostart, the tray menu).
    pub fn update_config(&mut self, change: impl FnOnce(&mut Config), cx: &mut Context<Self>) {
        let before = self.config.clone();
        change(&mut self.config);
        self.config = std::mem::take(&mut self.config).sanitized();
        if self.config == before {
            return;
        }
        if let Err(error) = self.config.save() {
            self.report_error("Could not save settings", &format!("{error:#}"), cx);
        }
        if self.config.hotkeys != before.hotkeys && !self.hotkeys_suspended {
            self.hotkeys.apply(&self.config.hotkeys);
        }
        if self.config.general.start_at_login != before.general.start_at_login
            && let Err(error) = desktop::set_autostart(self.config.general.start_at_login)
        {
            self.report_error("Could not change autostart", &format!("{error:#}"), cx);
        }
        self.sync_tray();
        cx.notify();
    }

    /// Lets every key through to the settings window while it records a
    /// new shortcut.
    pub fn suspend_hotkeys(&mut self) {
        if !self.hotkeys_suspended {
            self.hotkeys_suspended = true;
            self.hotkeys.suspend();
        }
    }

    pub fn resume_hotkeys(&mut self, cx: &mut Context<Self>) {
        if self.hotkeys_suspended {
            self.hotkeys_suspended = false;
            self.hotkeys.apply(&self.config.hotkeys);
            self.sync_tray();
            cx.notify();
        }
    }

    pub fn play(&self, sound: Sound) {
        self.sounds.play(sound);
    }

    // ----- Commands -----

    fn handle(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Command(command) => self.run_command(command, cx),
            Event::Recorded(result) => self.recorded(result, cx),
        }
    }

    pub fn run_command(&mut self, command: Command, cx: &mut Context<Self>) {
        log::debug!("command: {}", command.name());
        match command {
            Command::CaptureRegion => self.start_pick(Mode::Screenshot, cx),
            // The recording shortcuts toggle: pressing either one again
            // ends the recording in progress.
            Command::RecordGif | Command::RecordVideo if self.is_recording() => {
                self.stop_recording(cx)
            }
            Command::RecordGif => self.start_pick(Mode::Gif, cx),
            Command::RecordVideo => self.start_pick(Mode::Video, cx),
            Command::StopRecording => self.stop_recording(cx),
            Command::OpenSettings => self.open_settings(cx),
            Command::OpenFolder => self.open_folder(cx),
            Command::Quit => self.quit(cx),
        }
    }

    fn is_recording(&self) -> bool {
        matches!(
            self.activity,
            Activity::Preparing(_) | Activity::Recording { .. }
        )
    }

    /// The capture method, looked for again if it was missing: at login
    /// ShareL can be up before the compositor's services are.
    fn backend(&mut self) -> Result<Arc<dyn Backend>, String> {
        if self.backend.is_err() {
            self.backend = capture::detect().map_err(|error| format!("{error:#}"));
        }
        self.backend.clone()
    }

    fn start_pick(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if !matches!(self.activity, Activity::Idle) {
            return;
        }
        let backend = match self.backend() {
            Ok(backend) => backend,
            Err(error) => {
                self.report_error("ShareL cannot capture the screen", &error, cx);
                return;
            }
        };
        if mode != Mode::Screenshot && !backend.can_record() {
            self.report_error(
                "Recording is not available",
                &format!("Capturing via {} cannot record.", backend.name()),
                cx,
            );
            return;
        }
        if mode == Mode::Video
            && let Err(problem) = video::encoder()
        {
            self.report_error("Video recording is not available", &problem, cx);
            return;
        }

        self.activity = Activity::Capturing;
        let capture = cx
            .background_executor()
            .spawn(async move { backend.capture() });
        cx.spawn(async move |this, cx| {
            let shot = capture.await;
            this.update(cx, |app, cx| app.captured(mode, shot, cx)).ok();
        })
        .detach();
    }

    fn captured(&mut self, mode: Mode, shot: Result<Shot>, cx: &mut Context<Self>) {
        let shot = match shot {
            Ok(shot) => shot,
            Err(error) => {
                self.activity = Activity::Idle;
                self.report_error("Could not capture the screen", &format!("{error:#}"), cx);
                return;
            }
        };
        let weak = cx.weak_entity();
        let frozen = shot.clone();
        let picker = Overlay::open(
            shot,
            mode,
            self.config.capture.clone(),
            move |outcome, cx| {
                weak.update(cx, |app, cx| app.picked(mode, frozen, outcome, cx))
                    .ok();
            },
            cx,
        );
        self.activity = Activity::Picking(picker);
    }

    fn picked(&mut self, mode: Mode, shot: Shot, outcome: Outcome, cx: &mut Context<Self>) {
        self.activity = Activity::Idle;
        let Outcome::Selected(region) = outcome else {
            return;
        };
        match mode {
            Mode::Screenshot => self.save_screenshot(shot, region, cx),
            Mode::Gif | Mode::Video => self.prepare_recording(&shot, region, mode, cx),
        }
    }

    // ----- Screenshots -----

    fn save_screenshot(&mut self, shot: Shot, region: Rect, cx: &mut Context<Self>) {
        if self.config.output.play_sound {
            self.sounds.play(Sound::Shutter);
        }
        let settings = self.config.output.clone();
        let saving = cx.background_executor().spawn(async move {
            let image = shot.image.crop(region);
            let mut png = Vec::new();
            image.encode_png(&mut png)?;
            let path = output::new_path(&settings, "png", &Zoned::now())?;
            std::fs::write(&path, &png).with_context(|| format!("writing {}", path.display()))?;

            let clip = if !settings.copy_to_clipboard {
                Clip::Off
            } else {
                match clipboard::copy_png(&png) {
                    Ok(true) => Clip::Copied,
                    Ok(false) => Clip::Toolkit(ClipboardItem::new_image(&Image::from_bytes(
                        ImageFormat::Png,
                        png,
                    ))),
                    Err(error) => Clip::Failed(format!("{error:#}")),
                }
            };
            anyhow::Ok(Saved {
                path,
                detail: format!("{} × {}", image.width, image.height),
                clip,
            })
        });
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |app, cx| match saved {
                Ok(saved) => app.announce("Screenshot saved", saved, cx),
                Err(error) => {
                    app.report_error("Could not save the screenshot", &format!("{error:#}"), cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// Finishes a capture on the main thread: clipboard fallback, the
    /// notification, and remembering the file for the notification's buttons.
    fn announce(&mut self, title: &str, saved: Saved, cx: &mut Context<Self>) {
        log::info!("saved {}", saved.path.display());
        let clipboard_note = match saved.clip {
            Clip::Off => None,
            Clip::Copied => Some("Copied to clipboard".to_owned()),
            Clip::Toolkit(item) => {
                cx.write_to_clipboard(item);
                Some("Copied to clipboard".to_owned())
            }
            Clip::Failed(error) => {
                log::warn!("could not copy to the clipboard: {error}");
                Some("Could not copy to clipboard".to_owned())
            }
        };
        self.last_capture = Some(saved.path.clone());

        if self.config.output.notify {
            let name = saved
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut facts = vec![saved.detail];
            facts.extend(clipboard_note);
            cx.show_system_notification(SystemNotification {
                tag: TAG_CAPTURE.into(),
                title: title.to_owned().into(),
                body: format!("{name}\n{}", facts.join(" · ")).into(),
                actions: vec![
                    SystemNotificationAction {
                        id: ACTION_OPEN.into(),
                        label: "Open".into(),
                    },
                    SystemNotificationAction {
                        id: ACTION_FOLDER.into(),
                        label: "Show in folder".into(),
                    },
                ],
            });
        }
    }

    fn notification_clicked(
        &mut self,
        response: SystemNotificationResponse,
        cx: &mut Context<Self>,
    ) {
        if response.tag.as_ref() == TAG_SHORTCUTS {
            self.open_settings(cx);
            return;
        }
        if response.tag.as_ref() != TAG_CAPTURE {
            return;
        }
        let Some(path) = self.last_capture.clone() else {
            return;
        };
        match response.action_id.as_ref().map(|id| id.as_ref()) {
            Some(ACTION_FOLDER) => cx.reveal_path(&path),
            // The Open button, or a click on the notification itself.
            _ => cx.open_with_system(&path),
        }
    }

    // ----- GIF and video recording -----

    fn prepare_recording(&mut self, shot: &Shot, region: Rect, mode: Mode, cx: &mut Context<Self>) {
        let area = Area {
            pixels: region,
            logical: shot.to_logical(region),
        };
        let events = self.events.clone();
        let ui = RecordUi::open(
            area.logical,
            move |_| {
                events
                    .send_blocking(Event::Command(Command::StopRecording))
                    .ok();
            },
            cx,
        );
        self.activity = Activity::Preparing(ui);
        self.sync_tray();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RECORD_START_DELAY).await;
            this.update(cx, |app, cx| app.begin_recording(area, mode, cx))
                .ok();
        })
        .detach();
    }

    /// What to record with, from the settings as they are right now.
    fn recording_settings(&self, mode: Mode) -> Result<recorder::Settings> {
        match mode {
            Mode::Video => Ok(recorder::Settings::video(
                &self.config.video,
                video::encoder().map_err(anyhow::Error::msg)?,
            )),
            Mode::Gif | Mode::Screenshot => Ok(recorder::Settings::gif(&self.config.gif)),
        }
    }

    fn begin_recording(&mut self, area: Area, mode: Mode, cx: &mut Context<Self>) {
        // Stopped before it began?
        let Activity::Preparing(ui) = std::mem::replace(&mut self.activity, Activity::Idle) else {
            return;
        };
        let started = self
            .backend()
            .map_err(anyhow::Error::msg)
            .and_then(|backend| {
                let settings = self.recording_settings(mode)?;
                let path = output::new_path(
                    &self.config.output,
                    settings.format.extension(),
                    &Zoned::now(),
                )?;
                let events = self.events.clone();
                Recording::start(backend, area, settings, path, move |result| {
                    events.send_blocking(Event::Recorded(result)).ok();
                })
            });
        match started {
            Ok(recording) => {
                if self.config.output.play_sound {
                    self.sounds.play(Sound::RecordStart);
                }
                if !ui.has_stop_button() {
                    // Nothing on screen to click: say how to stop.
                    let action = match mode {
                        Mode::Video => hotkeys::Action::RecordVideo,
                        Mode::Gif | Mode::Screenshot => hotkeys::Action::RecordGif,
                    };
                    let how = match self.shortcut_label(action) {
                        Some(shortcut) => {
                            format!("Press {shortcut} or click the tray icon to stop.")
                        }
                        None => "Click the tray icon to stop.".to_owned(),
                    };
                    cx.show_system_notification(SystemNotification {
                        tag: TAG_NOTICE.into(),
                        title: "Recording…".into(),
                        body: how.into(),
                        actions: Vec::new(),
                    });
                }
                self.activity = Activity::Recording { recording, ui };
            }
            Err(error) => {
                ui.close(cx);
                self.report_error("Could not start recording", &format!("{error:#}"), cx);
            }
        }
        self.sync_tray();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        match &self.activity {
            // The recorder answers with `Event::Recorded` once the file is done.
            Activity::Recording { recording, .. } => recording.stop(),
            Activity::Preparing(_) => {
                if let Activity::Preparing(ui) =
                    std::mem::replace(&mut self.activity, Activity::Idle)
                {
                    ui.close(cx);
                }
                self.sync_tray();
            }
            _ => {}
        }
    }

    fn recorded(&mut self, result: Result<Finished>, cx: &mut Context<Self>) {
        if let Activity::Recording { ui, .. } =
            std::mem::replace(&mut self.activity, Activity::Idle)
        {
            ui.close(cx);
        }
        self.sync_tray();

        match result {
            Ok(finished) => {
                if self.config.output.play_sound {
                    self.sounds.play(Sound::RecordStop);
                }
                let copy = self.config.output.copy_to_clipboard;
                let title = format!("{} saved", finished.format.noun());
                let saving = cx.background_executor().spawn(async move {
                    let clip = if !copy {
                        Clip::Off
                    } else {
                        match clipboard::copy_file(&finished.path) {
                            Ok(true) => Clip::Copied,
                            Ok(false) => Clip::Toolkit(ClipboardItem::new_string(
                                finished.path.to_string_lossy().into_owned(),
                            )),
                            Err(error) => Clip::Failed(format!("{error:#}")),
                        }
                    };
                    Saved {
                        detail: format!(
                            "{:.1} s · {}",
                            finished.duration.as_secs_f32(),
                            output::format_size(finished.bytes)
                        ),
                        path: finished.path,
                        clip,
                    }
                });
                cx.spawn(async move |this, cx| {
                    let saved = saving.await;
                    this.update(cx, |app, cx| {
                        app.announce(&title, saved, cx);
                        app.quit_if_asked(cx);
                    })
                    .ok();
                })
                .detach();
            }
            Err(error) => {
                self.report_error("Recording failed", &format!("{error:#}"), cx);
                self.quit_if_asked(cx);
            }
        }
    }

    // ----- Windows, folder, quitting -----

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = &self.settings
            && window
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        if self.settings_opening {
            return;
        }
        self.settings_opening = true;
        let opening = settings_ui::open(cx.entity(), cx);
        cx.spawn(async move |this, cx| {
            let window = opening.await;
            this.update(cx, |app, _| {
                app.settings_opening = false;
                match window {
                    Ok(window) => app.settings = Some(window),
                    Err(error) => log::error!("could not open the settings window: {error:#}"),
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_folder(&mut self, cx: &mut Context<Self>) {
        let folder = self.config.output.folder.clone();
        match std::fs::create_dir_all(&folder) {
            Ok(()) => cx.open_with_system(&folder),
            Err(error) => self.report_error(
                "Could not open the captures folder",
                &format!("{}: {error}", folder.display()),
                cx,
            ),
        }
    }

    fn quit(&mut self, cx: &mut Context<Self>) {
        if let Activity::Recording { recording, .. } = &self.activity {
            // Let the recording reach the disk first.
            self.quit_when_idle = true;
            recording.stop();
        } else {
            self.exit(cx);
        }
    }

    fn quit_if_asked(&mut self, cx: &mut Context<Self>) {
        if self.quit_when_idle {
            self.exit(cx);
        }
    }

    fn exit(&mut self, cx: &mut Context<Self>) {
        match std::mem::replace(&mut self.activity, Activity::Idle) {
            Activity::Picking(picker) => picker.update(cx, |picker, cx| picker.close(cx)),
            Activity::Preparing(ui) => ui.close(cx),
            _ => {}
        }
        self.hotkeys.suspend();
        std::fs::remove_file(paths::socket_path()).ok();
        cx.quit();
    }

    // ----- Helpers -----

    /// The label of an action's shortcut, if it is actually in effect.
    fn shortcut_label(&self, action: hotkeys::Action) -> Option<String> {
        if self.hotkeys.status(action) != Some(&hotkeys::Status::Bound) {
            return None;
        }
        hotkeys::keys::parse_optional(action.configured(&self.config.hotkeys))
            .ok()
            .flatten()
            .map(|hotkey| hotkey.label())
    }

    fn tray_state(&self) -> TrayState {
        TrayState {
            recording: self.is_recording(),
            can_record: self
                .backend
                .as_ref()
                .is_ok_and(|backend| backend.can_record()),
            capture_shortcut: self.shortcut_label(hotkeys::Action::CaptureRegion),
            gif_shortcut: self.shortcut_label(hotkeys::Action::RecordGif),
            video_shortcut: self.shortcut_label(hotkeys::Action::RecordVideo),
        }
    }

    fn sync_tray(&self) {
        if let Some(tray) = &self.tray {
            tray.set_state(self.tray_state());
        }
    }

    /// Says which shortcuts another application holds: without this a
    /// dead shortcut looks like ShareL ignoring the key.
    fn warn_about_shortcuts(&self, cx: &App) {
        let problems = self.hotkeys.problems();
        if problems.is_empty() {
            return;
        }
        cx.show_system_notification(SystemNotification {
            tag: TAG_SHORTCUTS.into(),
            title: "Some ShareL shortcuts do not work".into(),
            body: problems.join("\n").into(),
            actions: vec![SystemNotificationAction {
                id: ACTION_OPEN.into(),
                label: "Open settings".into(),
            }],
        });
    }

    /// Problems are always shown, even with capture notifications off.
    fn report_error(&self, title: &str, detail: &str, cx: &App) {
        log::error!("{title}: {detail}");
        cx.show_system_notification(SystemNotification {
            tag: TAG_ERROR.into(),
            title: title.to_owned().into(),
            body: detail.to_owned().into(),
            actions: Vec::new(),
        });
    }
}

/// Whether ShareL has run before on this account.
pub fn is_first_run() -> bool {
    !Path::new(&paths::config_file()).exists()
}
