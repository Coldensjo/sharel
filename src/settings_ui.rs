//! The settings window, opened from the tray icon.

use std::{path::Path, sync::Arc};

use anyhow::Result;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, PathPromptOptions,
    Render, RenderImage, Rgba, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    TitlebarOptions, Window, WindowBounds, WindowDecorations, WindowHandle, WindowOptions, div,
    img, prelude::FluentBuilder as _, px, rgb, size,
};
use jiff::Zoned;

use crate::{
    app::ShareL,
    clipboard,
    command::Command,
    config::{self, Config},
    hotkeys::{self, Action, Hotkey, Status},
    icon, output,
    sound::Sound,
    theme::{self, Palette},
    video,
};

const FPS_CHOICES: &[u32] = &[5, 10, 12, 15, 20, 24, 30];
const LENGTH_CHOICES: &[u32] = &[5, 10, 15, 30, 60, 120, 180, 300];
const VIDEO_FPS_CHOICES: &[u32] = &[10, 15, 20, 24, 30, 48, 60];
const VIDEO_MINUTES_CHOICES: &[u32] = &[1, 2, 5, 10, 15, 30, 60, 120];

/// Opens the settings window.
pub fn open(app: Entity<ShareL>, cx: &mut App) -> Task<Result<WindowHandle<SettingsView>>> {
    let extent = size(px(580.0), px(780.0));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, extent, cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("ShareL Settings".into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        app_id: Some(crate::paths::APP_ID.into()),
        window_min_size: Some(size(px(460.0), px(420.0))),
        window_decorations: Some(WindowDecorations::Server),
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        cx.new(|cx| SettingsView::new(app, window, cx))
    })
}

pub struct SettingsView {
    app: Entity<ShareL>,
    focus: FocusHandle,
    /// The shortcut waiting for the user to press its new keys.
    listening: Option<Action>,
    /// Why the last key press was not accepted as a shortcut.
    rejected: Option<&'static str>,
    icon: Arc<RenderImage>,
}

impl SettingsView {
    fn new(app: Entity<ShareL>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&app, |_, _, cx| cx.notify()).detach();
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        // Closing the window mid-recording must give the shortcuts back.
        let owner = app.clone();
        cx.on_release(move |_, cx| {
            owner.update(cx, |app, cx| app.resume_hotkeys(cx));
        })
        .detach();
        Self {
            app,
            focus: cx.focus_handle(),
            listening: None,
            rejected: None,
            icon: icon_image(),
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Config)) {
        self.app.update(cx, |app, cx| app.update_config(change, cx));
    }

    fn listen(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.listening == Some(action) {
            self.stop_listening(cx);
            return;
        }
        self.listening = Some(action);
        self.rejected = None;
        window.focus(&self.focus, cx);
        // While registered, the desktop swallows the current shortcuts
        // before this window could see them.
        self.app.update(cx, |app, _| app.suspend_hotkeys());
        cx.notify();
    }

    fn stop_listening(&mut self, cx: &mut Context<Self>) {
        self.listening = None;
        self.rejected = None;
        self.app.update(cx, |app, cx| app.resume_hotkeys(cx));
        cx.notify();
    }

    fn set_hotkey(&mut self, action: Action, text: String, cx: &mut Context<Self>) {
        self.change(cx, |config| {
            *action.configured_mut(&mut config.hotkeys) = text
        });
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.listening else {
            return;
        };
        cx.stop_propagation();
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let bare = !(modifiers.control || modifiers.alt || modifiers.shift || modifiers.platform);
        match keystroke.key.as_str() {
            "escape" if bare => self.stop_listening(cx),
            "backspace" | "delete" if bare => {
                self.set_hotkey(action, String::new(), cx);
                self.stop_listening(cx);
            }
            key => match Hotkey::from_press(
                modifiers.control,
                modifiers.alt,
                modifiers.shift,
                modifiers.platform,
                key,
            ) {
                Some(hotkey) => {
                    self.set_hotkey(action, hotkey.to_string(), cx);
                    self.stop_listening(cx);
                }
                None => {
                    self.rejected = Some("Add Ctrl, Alt or Meta — or use a function key or Print.");
                    cx.notify();
                }
            },
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save captures here".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            if let Some(folder) = paths.into_iter().next() {
                this.update(cx, |this, cx| {
                    this.change(cx, |config| config.output.folder = folder)
                })
                .ok();
            }
        })
        .detach();
    }

    // ----- Controls -----

    fn toggle(
        &self,
        id: &'static str,
        on: bool,
        set: fn(&mut Config, bool),
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex_shrink_0()
            .w(px(38.0))
            .h(px(22.0))
            .p(px(3.0))
            .rounded_full()
            .flex()
            .items_center()
            .cursor_pointer()
            .bg(if on { theme::ACCENT } else { palette.track })
            .when(on, |track| track.justify_end())
            .child(div().size(px(16.0)).rounded_full().bg(rgb(0xffffff)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.change(cx, |config| set(config, !on));
            }))
            .into_any_element()
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        palette: &Palette,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hover = palette.control_hover;
        div()
            .id(gpui::ElementId::Name(id.into()))
            .flex_shrink_0()
            .h(px(28.0))
            .px_3()
            .flex()
            .items_center()
            .rounded(px(6.0))
            .bg(palette.control)
            .border_1()
            .border_color(palette.border)
            .hover(move |style| style.bg(hover))
            .cursor_pointer()
            .text_size(px(12.5))
            .child(label.into())
            .on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| on_click(this, window, cx)),
            )
            .into_any_element()
    }

    /// `[−] value [+]`. `lower`/`higher` are the neighboring values, absent
    /// at the ends of the range.
    fn stepper(
        &self,
        id: &'static str,
        text: String,
        lower: Option<u32>,
        higher: Option<u32>,
        set: fn(&mut Config, u32),
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step = |suffix: &'static str,
                    glyph: &'static str,
                    target: Option<u32>,
                    cx: &mut Context<Self>| {
            let hover = palette.control_hover;
            div()
                .id(gpui::ElementId::Name(format!("{id}-{suffix}").into()))
                .size(px(26.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .bg(palette.control)
                .text_size(px(15.0))
                .child(glyph)
                .map(|button| match target {
                    Some(value) => button
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.change(cx, |config| set(config, value));
                        })),
                    None => button.opacity(0.35),
                })
        };
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .child(step("less", "−", lower, cx))
            .child(
                div()
                    .w(px(84.0))
                    .flex()
                    .justify_center()
                    .text_size(px(12.5))
                    .child(text),
            )
            .child(step("more", "+", higher, cx))
            .into_any_element()
    }

    fn hotkey_row(&self, action: Action, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let app = self.app.read(cx);
        let text = action.configured(&app.config().hotkeys).clone();
        let parsed = hotkeys::keys::parse_optional(&text).ok().flatten();
        let listening = self.listening == Some(action);
        let is_default = text == action.default_hotkey();

        // A problem with the shortcut as it stands, shown under the row.
        let problem: Option<String> = if listening {
            self.rejected.map(str::to_owned)
        } else {
            match app.hotkeys().status(action) {
                Some(Status::Conflict(owner)) => Some(format!(
                    "Already used by {owner}. Pick a different shortcut."
                )),
                Some(Status::Failed(reason)) => Some(reason.clone()),
                _ => None,
            }
        };

        let keycap_text: SharedString = if listening {
            "Press the new shortcut…".into()
        } else {
            match &parsed {
                Some(hotkey) => hotkey.label().into(),
                None if text.trim().is_empty() => "Not set".into(),
                None => text.clone().into(),
            }
        };
        let hover = palette.control_hover;
        let keycap = div()
            .id(gpui::ElementId::Name(
                format!("hotkey-{}", action.id()).into(),
            ))
            .flex_shrink_0()
            .h(px(30.0))
            .min_w(px(150.0))
            .px_3()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .border_1()
            .cursor_pointer()
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .map(|keycap| {
                if listening {
                    keycap.border_color(theme::ACCENT).bg(Rgba {
                        a: 0.14,
                        ..theme::ACCENT
                    })
                } else {
                    keycap
                        .border_color(palette.border)
                        .bg(palette.control)
                        .hover(move |style| style.bg(hover))
                }
            })
            .when(parsed.is_none() && !listening, |keycap| {
                keycap.text_color(palette.muted)
            })
            .child(keycap_text)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.listen(action, window, cx);
            }));

        let description = if listening {
            "Esc to cancel · Backspace to remove the shortcut"
        } else {
            match action {
                Action::CaptureRegion => "Opens the region picker for a screenshot",
                Action::RecordGif => "Opens the region picker for a GIF; press again to stop",
                Action::RecordVideo => "Opens the region picker for a video; press again to stop",
            }
        };
        let reset = (!is_default && !listening).then(|| {
            self.button(
                format!("reset-{}", action.id()),
                "Reset",
                palette,
                move |this, _, cx| this.set_hotkey(action, action.default_hotkey().to_owned(), cx),
                cx,
            )
        });

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                row_layout(action.label(), Some(description.into()), palette)
                    .children(reset)
                    .child(keycap),
            )
            .children(problem.map(|problem| {
                div()
                    .text_size(px(12.0))
                    .text_color(palette.warning)
                    .child(problem)
            }))
            .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(window.appearance());
        let p = &palette;
        let app = self.app.read(cx);
        let config = app.config().clone();
        let unavailable = app.hotkeys().unavailable().map(str::to_owned);
        let footer = footer_text(app);
        let capture_problem = app.capture_backend().err().map(str::to_owned);

        let shortcuts = card("Shortcuts", p)
            .children(unavailable.map(|reason| note(reason, p.warning)))
            .child(self.hotkey_row(Action::CaptureRegion, p, cx))
            .child(divider(p))
            .child(self.hotkey_row(Action::RecordGif, p, cx))
            .child(divider(p))
            .child(self.hotkey_row(Action::RecordVideo, p, cx));

        let pixels = config.capture.magnifier_pixels;
        let zoom = config.capture.magnifier_zoom;
        let picker = card("Region picker", p)
            .child(
                row_layout(
                    "Snap to windows and regions",
                    Some("Highlights the window or box under the cursor; scroll to grow or shrink it".into()),
                    p,
                )
                .child(self.toggle(
                    "snap",
                    config.capture.snap_to_regions,
                    |config, on| config.capture.snap_to_regions = on,
                    p,
                    cx,
                )),
            )
            .child(divider(p))
            .child(
                row_layout("Magnifier", Some("Zoomed pixels beside the cursor".into()), p).child(
                    self.toggle(
                        "magnifier",
                        config.capture.magnifier,
                        |config, on| config.capture.magnifier = on,
                        p,
                        cx,
                    ),
                ),
            )
            .when(config.capture.magnifier, |card| {
                card.child(
                    row_layout("Magnifier area", None, p).child(self.stepper(
                        "pixels",
                        format!("{pixels} × {pixels} px"),
                        pixels
                            .checked_sub(2)
                            .filter(|value| config::Capture::MAGNIFIER_PIXELS.contains(value)),
                        Some(pixels + 2)
                            .filter(|value| config::Capture::MAGNIFIER_PIXELS.contains(value)),
                        |config, value| config.capture.magnifier_pixels = value,
                        p,
                        cx,
                    )),
                )
                .child(
                    row_layout("Magnifier zoom", None, p).child(self.stepper(
                        "zoom",
                        format!("{zoom}×"),
                        zoom.checked_sub(1)
                            .filter(|value| config::Capture::MAGNIFIER_ZOOM.contains(value)),
                        Some(zoom + 1).filter(|value| config::Capture::MAGNIFIER_ZOOM.contains(value)),
                        |config, value| config.capture.magnifier_zoom = value,
                        p,
                        cx,
                    )),
                )
            })
            .child(divider(p))
            .child(
                row_layout("Crosshair", Some("Guide lines through the cursor".into()), p).child(
                    self.toggle(
                        "crosshair",
                        config.capture.crosshair,
                        |config, on| config.capture.crosshair = on,
                        p,
                        cx,
                    ),
                ),
            );

        let example = format!(
            "{}.png",
            output::file_stem(&config.output.filename, &Zoned::now())
        );
        let preset = config::FILENAME_PRESETS
            .iter()
            .position(|preset| *preset == config.output.filename);
        let next_preset = match preset {
            Some(index) => (index + 1) % config::FILENAME_PRESETS.len(),
            None => 0,
        };
        let saving = card("After capture", p)
            .child(
                row_layout(
                    "Save to",
                    Some(display_path(&config.output.folder).into()),
                    p,
                )
                .child(self.button(
                    "open-folder",
                    "Open",
                    p,
                    |this, _, cx| {
                        this.app
                            .update(cx, |app, cx| app.run_command(Command::OpenFolder, cx));
                    },
                    cx,
                ))
                .child(self.button(
                    "choose-folder",
                    "Change…",
                    p,
                    |this, _, cx| this.choose_folder(cx),
                    cx,
                )),
            )
            .child(divider(p))
            .child(
                row_layout("File name", Some(example.into()), p).child(self.button(
                    "filename",
                    "Next style",
                    p,
                    move |this, _, cx| {
                        this.change(cx, |config| {
                            config.output.filename = config::FILENAME_PRESETS[next_preset].into()
                        })
                    },
                    cx,
                )),
            )
            .child(
                row_layout(
                    "Monthly folders",
                    Some("File captures under a folder per month, like 2026-12".into()),
                    p,
                )
                .child(self.toggle(
                    "monthly",
                    config.output.monthly_folders,
                    |config, on| config.output.monthly_folders = on,
                    p,
                    cx,
                )),
            )
            .child(divider(p))
            .child(
                row_layout(
                    "Copy to clipboard",
                    Some("Screenshots as an image, GIFs and videos as a file".into()),
                    p,
                )
                .child(self.toggle(
                    "clipboard",
                    config.output.copy_to_clipboard,
                    |config, on| config.output.copy_to_clipboard = on,
                    p,
                    cx,
                )),
            )
            .child(
                row_layout("Play sound", None, p)
                    .child(self.button(
                        "test-sound",
                        "Test",
                        p,
                        |this, _, cx| this.app.read(cx).play(Sound::Shutter),
                        cx,
                    ))
                    .child(self.toggle(
                        "sound",
                        config.output.play_sound,
                        |config, on| config.output.play_sound = on,
                        p,
                        cx,
                    )),
            )
            .child(
                row_layout(
                    "Show notification",
                    Some("With buttons to open the capture or its folder".into()),
                    p,
                )
                .child(self.toggle(
                    "notify",
                    config.output.notify,
                    |config, on| config.output.notify = on,
                    p,
                    cx,
                )),
            );

        let (slower, faster) = neighbors(FPS_CHOICES, config.gif.fps);
        let (shorter, longer) = neighbors(LENGTH_CHOICES, config.gif.max_seconds);
        let gif = card("GIF recording", p)
            .child(
                row_layout(
                    "Frame rate",
                    Some("Higher is smoother and makes larger files".into()),
                    p,
                )
                .child(self.stepper(
                    "fps",
                    format!("{} fps", config.gif.fps),
                    slower,
                    faster,
                    |config, value| config.gif.fps = value,
                    p,
                    cx,
                )),
            )
            .child(
                row_layout(
                    "Longest recording",
                    Some("Recording stops by itself after this long".into()),
                    p,
                )
                .child(self.stepper(
                    "length",
                    duration_label(config.gif.max_seconds),
                    shorter,
                    longer,
                    |config, value| config.gif.max_seconds = value,
                    p,
                    cx,
                )),
            )
            .child(
                row_layout("Show the mouse cursor", None, p).child(self.toggle(
                    "gif-cursor",
                    config.gif.include_cursor,
                    |config, on| config.gif.include_cursor = on,
                    p,
                    cx,
                )),
            );

        let (video_slower, video_faster) = neighbors(VIDEO_FPS_CHOICES, config.video.fps);
        let (video_shorter, video_longer) =
            neighbors(VIDEO_MINUTES_CHOICES, config.video.max_minutes);
        let video_format: SharedString = match video::encoder() {
            Ok(encoder) => format!("Saved as {}, without sound", encoder.codec.label()).into(),
            Err(problem) => problem.into(),
        };
        let video_card = card("Video recording", p)
            .children(
                video::encoder()
                    .is_err()
                    .then(|| note(video_format.to_string(), p.warning)),
            )
            .child(
                row_layout(
                    "Frame rate",
                    video::encoder().is_ok().then(|| video_format.clone()),
                    p,
                )
                .child(self.stepper(
                    "video-fps",
                    format!("{} fps", config.video.fps),
                    video_slower,
                    video_faster,
                    |config, value| config.video.fps = value,
                    p,
                    cx,
                )),
            )
            .child(
                row_layout(
                    "Longest recording",
                    Some("Recording stops by itself after this long".into()),
                    p,
                )
                .child(self.stepper(
                    "video-length",
                    duration_label(config.video.max_minutes * 60),
                    video_shorter,
                    video_longer,
                    |config, value| config.video.max_minutes = value,
                    p,
                    cx,
                )),
            )
            .child(
                row_layout("Show the mouse cursor", None, p).child(self.toggle(
                    "video-cursor",
                    config.video.include_cursor,
                    |config, on| config.video.include_cursor = on,
                    p,
                    cx,
                )),
            );

        let general = card("General", p)
            .child(
                row_layout("Start ShareL when I log in", None, p).child(self.toggle(
                    "autostart",
                    config.general.start_at_login,
                    |config, on| config.general.start_at_login = on,
                    p,
                    cx,
                )),
            )
            .child(divider(p))
            .child(
                row_layout("Try it", None, p)
                    .child(self.button(
                        "try-capture",
                        "Capture region",
                        p,
                        |this, _, cx| {
                            this.app
                                .update(cx, |app, cx| app.run_command(Command::CaptureRegion, cx));
                        },
                        cx,
                    ))
                    .child(self.button(
                        "try-gif",
                        "Record GIF",
                        p,
                        |this, _, cx| {
                            this.app
                                .update(cx, |app, cx| app.run_command(Command::RecordGif, cx));
                        },
                        cx,
                    ))
                    .child(self.button(
                        "try-video",
                        "Record video",
                        p,
                        |this, _, cx| {
                            this.app
                                .update(cx, |app, cx| app.run_command(Command::RecordVideo, cx));
                        },
                        cx,
                    )),
            );

        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .child(img(self.icon.clone()).size(px(40.0)).flex_shrink_0())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("ShareL"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(p.muted)
                            .child("Instant region screenshots, GIF and video recordings"),
                    ),
            );

        div()
            .id("settings")
            .size_full()
            .overflow_y_scroll()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .bg(p.background)
            .text_color(p.text)
            .font_family(theme::ui_font())
            .text_size(px(13.5))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_5()
                    // Keep rows readable when the window is made wide.
                    .w_full()
                    .max_w(px(720.0))
                    .mx_auto()
                    .child(header)
                    .children(capture_problem.map(|problem| {
                        note(
                            format!("ShareL cannot capture the screen: {problem}"),
                            p.warning,
                        )
                    }))
                    .child(shortcuts)
                    .child(picker)
                    .child(saving)
                    .child(gif)
                    .child(video_card)
                    .child(general)
                    .child(div().text_size(px(11.5)).text_color(p.muted).child(footer)),
            )
    }
}

// ----- Layout pieces -----

/// A titled group of settings.
fn card(title: &'static str, palette: &Palette) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(10.0))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.muted)
                .child(title.to_uppercase()),
        )
}

/// A setting's name and explanation on the left; controls are appended on
/// the right by the caller.
fn row_layout(
    label: &'static str,
    description: Option<SharedString>,
    palette: &Palette,
) -> gpui::Div {
    div().flex().items_center().gap_2().min_h(px(30.0)).child(
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(label)
            .children(description.map(|description| {
                div()
                    .text_size(px(12.0))
                    .text_color(palette.muted)
                    .child(description)
            })),
    )
}

fn divider(palette: &Palette) -> gpui::Div {
    div().h(px(1.0)).bg(palette.border)
}

fn note(text: String, color: Rgba) -> gpui::Div {
    div().text_size(px(12.5)).text_color(color).child(text)
}

// ----- Small pure helpers -----

/// The choices just below and just above `value`.
fn neighbors(choices: &[u32], value: u32) -> (Option<u32>, Option<u32>) {
    (
        choices
            .iter()
            .copied()
            .filter(|choice| *choice < value)
            .max(),
        choices
            .iter()
            .copied()
            .filter(|choice| *choice > value)
            .min(),
    )
}

fn duration_label(seconds: u32) -> String {
    match (seconds / 60, seconds % 60) {
        (0, seconds) => format!("{seconds} s"),
        (60, 0) => "1 hour".to_owned(),
        (minutes, 0) if minutes > 60 && minutes % 60 == 0 => format!("{} hours", minutes / 60),
        (minutes, 0) => format!("{minutes} min"),
        (minutes, seconds) => format!("{minutes} min {seconds} s"),
    }
}

/// A path with the home directory shortened to `~`.
fn display_path(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn footer_text(app: &ShareL) -> String {
    let mut parts = vec![format!("ShareL {}", env!("CARGO_PKG_VERSION"))];
    if let Ok(backend) = app.capture_backend() {
        parts.push(format!("Capture: {backend}"));
    }
    parts.push(format!(
        "Shortcuts: {}",
        app.hotkeys().backend_name().unwrap_or("unavailable")
    ));
    if let Some(helper) = clipboard::helper() {
        parts.push(format!("Clipboard: {helper}"));
    }
    if !app.has_tray() {
        parts.push("No system tray".to_owned());
    }
    parts.join("  ·  ")
}

fn icon_image() -> Arc<RenderImage> {
    const SIZE: u32 = 96;
    let mut pixels = icon::rgba(SIZE, false);
    // GPUI wants BGRA.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer =
        image::RgbaImage::from_raw(SIZE, SIZE, pixels).expect("icon dimensions match its data");
    Arc::new(RenderImage::new(smallvec::SmallVec::from_elem(
        image::Frame::new(buffer),
        1,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steppers_move_between_listed_choices() {
        assert_eq!(neighbors(FPS_CHOICES, 15), (Some(12), Some(20)));
        assert_eq!(neighbors(FPS_CHOICES, 5), (None, Some(10)));
        assert_eq!(neighbors(FPS_CHOICES, 30), (Some(24), None));
        // A hand-edited value between choices still steps sensibly.
        assert_eq!(neighbors(FPS_CHOICES, 17), (Some(15), Some(20)));
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration_label(30), "30 s");
        assert_eq!(duration_label(60), "1 min");
        assert_eq!(duration_label(90), "1 min 30 s");
        assert_eq!(duration_label(300), "5 min");
        assert_eq!(duration_label(3600), "1 hour");
        assert_eq!(duration_label(7200), "2 hours");
        assert_eq!(neighbors(VIDEO_MINUTES_CHOICES, 10), (Some(5), Some(15)));
    }

    #[test]
    fn home_is_abbreviated() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(
            display_path(&home.join("Pictures/ShareL")),
            "~/Pictures/ShareL"
        );
        assert_eq!(display_path(Path::new("/mnt/shots")), "/mnt/shots");
    }
}
