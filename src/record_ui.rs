//! What is on screen while a GIF records: a thin frame just outside the
//! recorded area, and a small pill with the elapsed time and a stop button.
//! Both sit outside the area so they never end up in the recording.

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, PlatformDisplay, Render, Styled as _, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, layer_shell, point,
    px, rgb, rgba, size,
};

use crate::{bitmap::Rect, theme};

/// Thickness of the frame around the recorded area.
const FRAME: i32 = 2;
/// Space left between the area and the frame, so rounding at fractional
/// display scales can never pull the frame into the picture.
const FRAME_GAP: i32 = 1;

const PILL_WIDTH: i32 = 148;
const PILL_HEIGHT: i32 = 32;
/// Distance between the area and the pill.
const PILL_GAP: i32 = 8;
/// The pill keeps this far from the screen's edges.
const SCREEN_MARGIN: i32 = 4;

/// The frame and pill of one recording. Closing it removes them.
pub struct RecordUi {
    windows: Vec<gpui::Task<Option<AnyWindowHandle>>>,
    has_stop_button: bool,
}

impl RecordUi {
    /// Shows the frame around `area` (compositor coordinates) and, where
    /// there is room beside it, the pill. `on_stop` runs when the user
    /// presses the pill's stop button.
    pub fn open(area: Rect, on_stop: impl Fn(&mut App) + 'static, cx: &mut App) -> RecordUi {
        let displays = cx.displays();
        let center = (area.x + area.w / 2, area.y + area.h / 2);
        let Some(display) = displays
            .iter()
            .find(|display| display_rect(display.as_ref()).contains(center.0, center.1))
            .or(displays.first())
            .cloned()
        else {
            return RecordUi {
                windows: Vec::new(),
                has_stop_button: false,
            };
        };
        let screen = display_rect(display.as_ref());
        let wayland = cx.compositor_name() == "Wayland";

        let mut windows = Vec::new();
        for strip in frame_strips(area, screen) {
            let opening = cx.open_window(
                window_options(strip, screen, display.as_ref(), wayland, false),
                |_, cx| cx.new(|_| Strip),
            );
            windows.push(cx.spawn(async move |_| opening.await.ok().map(AnyWindowHandle::from)));
        }

        let pill = pill_rect(area, screen);
        if let Some(pill) = pill {
            let on_stop: Rc<dyn Fn(&mut App)> = Rc::new(on_stop);
            let opening = cx.open_window(
                window_options(pill, screen, display.as_ref(), wayland, true),
                move |_, cx| cx.new(|cx| Pill::new(on_stop, cx)),
            );
            windows.push(cx.spawn(async move |_| opening.await.ok().map(AnyWindowHandle::from)));
        }

        RecordUi {
            windows,
            has_stop_button: pill.is_some(),
        }
    }

    /// Whether the pill fit on screen. Without it the user has to stop from
    /// the shortcut or the tray, and should be told so.
    pub fn has_stop_button(&self) -> bool {
        self.has_stop_button
    }

    pub fn close(self, cx: &mut App) {
        for opening in self.windows {
            // A window may still be opening; close it once it exists.
            cx.spawn(async move |cx| {
                if let Some(handle) = opening.await {
                    cx.update(|cx| {
                        handle
                            .update(cx, |_, window, _| window.remove_window())
                            .ok();
                    });
                }
            })
            .detach();
        }
    }
}

fn display_rect(display: &dyn PlatformDisplay) -> Rect {
    let bounds = display.bounds();
    Rect::new(
        f32::from(bounds.origin.x).round() as i32,
        f32::from(bounds.origin.y).round() as i32,
        f32::from(bounds.size.width).round() as i32,
        f32::from(bounds.size.height).round() as i32,
    )
}

fn window_options(
    rect: Rect,
    screen: Rect,
    display: &dyn PlatformDisplay,
    wayland: bool,
    transparent: bool,
) -> WindowOptions {
    let extent = size(px(rect.w as f32), px(rect.h as f32));
    let (kind, origin) = if wayland {
        // Pinned to the monitor's top-left corner and pushed into place
        // with margins; the zone of -1 measures from the screen's real
        // edges rather than from the space panels leave free.
        let kind = WindowKind::LayerShell(layer_shell::LayerShellOptions {
            namespace: "sharel-recording".into(),
            layer: layer_shell::Layer::Overlay,
            anchor: layer_shell::Anchor::TOP | layer_shell::Anchor::LEFT,
            exclusive_zone: Some(px(-1.0)),
            margin: Some((
                px((rect.y - screen.y) as f32),
                px(0.0),
                px(0.0),
                px((rect.x - screen.x) as f32),
            )),
            keyboard_interactivity: layer_shell::KeyboardInteractivity::None,
            ..Default::default()
        });
        (kind, point(px(0.0), px(0.0)))
    } else {
        (
            WindowKind::PopUp,
            point(px(rect.x as f32), px(rect.y as f32)),
        )
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, extent))),
        titlebar: None,
        focus: false,
        show: true,
        kind,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        window_background: if transparent {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        },
        app_id: Some(crate::paths::APP_ID.into()),
        window_decorations: None,
        ..Default::default()
    }
}

/// The frame's sides: top, bottom, left, right. Sides that would fall off
/// the screen (the area touches that edge) are left out.
fn frame_strips(area: Rect, screen: Rect) -> Vec<Rect> {
    let reach = FRAME + FRAME_GAP;
    let outer = Rect::new(
        area.x - reach,
        area.y - reach,
        area.w + 2 * reach,
        area.h + 2 * reach,
    );
    [
        Rect::new(outer.x, outer.y, outer.w, FRAME),
        Rect::new(outer.x, outer.bottom() - FRAME, outer.w, FRAME),
        Rect::new(outer.x, outer.y + FRAME, FRAME, outer.h - 2 * FRAME),
        Rect::new(
            outer.right() - FRAME,
            outer.y + FRAME,
            FRAME,
            outer.h - 2 * FRAME,
        ),
    ]
    .into_iter()
    .map(|side| side.intersect(&screen))
    .filter(|side| !side.is_empty())
    .collect()
}

/// Where the pill goes: under the area's right corner if it fits, else
/// above it, else beside it. `None` when the area leaves no room at all.
fn pill_rect(area: Rect, screen: Rect) -> Option<Rect> {
    let reach = FRAME + FRAME_GAP;
    let keep_clear = Rect::new(
        area.x - reach,
        area.y - reach,
        area.w + 2 * reach,
        area.h + 2 * reach,
    );
    let usable = Rect::new(
        screen.x + SCREEN_MARGIN,
        screen.y + SCREEN_MARGIN,
        screen.w - 2 * SCREEN_MARGIN,
        screen.h - 2 * SCREEN_MARGIN,
    );
    if usable.w < PILL_WIDTH || usable.h < PILL_HEIGHT {
        return None;
    }
    let slide_x = |x: i32| x.clamp(usable.x, usable.right() - PILL_WIDTH);
    let slide_y = |y: i32| y.clamp(usable.y, usable.bottom() - PILL_HEIGHT);
    let right_aligned = slide_x(area.right() - PILL_WIDTH);
    let candidates = [
        (right_aligned, keep_clear.bottom() + PILL_GAP),
        (right_aligned, keep_clear.y - PILL_GAP - PILL_HEIGHT),
        (keep_clear.right() + PILL_GAP, slide_y(area.y)),
        (keep_clear.x - PILL_GAP - PILL_WIDTH, slide_y(area.y)),
    ];
    candidates
        .into_iter()
        .map(|(x, y)| Rect::new(x, y, PILL_WIDTH, PILL_HEIGHT))
        .find(|pill| usable.contains_rect(pill) && pill.intersect(&keep_clear).is_empty())
}

/// One side of the frame.
struct Strip;

impl Render for Strip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(theme::RECORD)
    }
}

struct Pill {
    started: Instant,
    on_stop: Rc<dyn Fn(&mut App)>,
}

impl Pill {
    fn new(on_stop: Rc<dyn Fn(&mut App)>, cx: &mut Context<Self>) -> Self {
        // Redraw a few times a second so the clock ticks.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            started: Instant::now(),
            on_stop,
        }
    }
}

/// `m:ss`, as shown on the pill.
fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl Render for Pill {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let on_stop = self.on_stop.clone();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_between()
            .pl_3()
            .pr_1()
            .rounded(px(8.0))
            .bg(rgb(0x111827))
            .border_1()
            .border_color(rgba(0xffffff26))
            .font_family(theme::ui_font())
            .text_size(px(12.5))
            .text_color(rgb(0xffffff))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(9.0)).rounded_full().bg(theme::RECORD))
                    .child(clock(self.started.elapsed())),
            )
            .child(
                div()
                    .id("stop")
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(24.0))
                    .px_2()
                    .rounded(px(6.0))
                    .bg(rgba(0xffffff1f))
                    .hover(|style| style.bg(rgba(0xffffff38)))
                    .cursor_pointer()
                    .font_weight(FontWeight::MEDIUM)
                    .child(div().size(px(8.0)).rounded(px(1.5)).bg(rgb(0xffffff)))
                    .child("Stop")
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| on_stop(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };

    #[test]
    fn frame_surrounds_the_area_without_touching_it() {
        let area = Rect::new(400, 300, 640, 360);
        let strips = frame_strips(area, SCREEN);
        assert_eq!(strips.len(), 4);
        for strip in &strips {
            assert!(
                strip.intersect(&area).is_empty(),
                "{strip:?} overlaps the area"
            );
        }
        assert_eq!(strips[0], Rect::new(397, 297, 646, 2));
        assert_eq!(strips[1], Rect::new(397, 661, 646, 2));
        assert_eq!(strips[2], Rect::new(397, 299, 2, 362));
        assert_eq!(strips[3], Rect::new(1041, 299, 2, 362));
    }

    #[test]
    fn frame_sides_off_screen_are_dropped() {
        // Full screen: nowhere to draw any side.
        assert!(frame_strips(SCREEN, SCREEN).is_empty());
        // Touching the top-left corner: only bottom and right remain.
        let strips = frame_strips(Rect::new(0, 0, 500, 400), SCREEN);
        assert_eq!(strips.len(), 2);
        assert_eq!(strips[0], Rect::new(0, 401, 503, 2));
        assert_eq!(strips[1], Rect::new(501, 0, 2, 401));
    }

    #[test]
    fn frame_works_on_a_second_monitor() {
        let second = Rect::new(1920, 0, 2560, 1440);
        let strips = frame_strips(Rect::new(1920, 200, 800, 600), second);
        // The left side would be on the first monitor.
        assert_eq!(strips.len(), 3);
        assert!(strips.iter().all(|strip| second.contains_rect(strip)));
    }

    #[test]
    fn pill_prefers_below_then_above_then_beside() {
        let below = pill_rect(Rect::new(400, 300, 640, 360), SCREEN).unwrap();
        assert_eq!(
            below,
            Rect::new(1040 - PILL_WIDTH, 663 + PILL_GAP, PILL_WIDTH, PILL_HEIGHT)
        );

        // Reaches the bottom edge: goes above.
        let above = pill_rect(Rect::new(400, 600, 640, 480), SCREEN).unwrap();
        assert_eq!(above.bottom(), 597 - PILL_GAP);

        // Full height: goes to the right.
        let beside = pill_rect(Rect::new(400, 0, 640, 1080), SCREEN).unwrap();
        assert_eq!(beside.x, 1043 + PILL_GAP);

        // Full height against the right edge: goes to the left.
        let left = pill_rect(Rect::new(1000, 0, 920, 1080), SCREEN).unwrap();
        assert_eq!(left.right(), 997 - PILL_GAP);
    }

    #[test]
    fn pill_stays_on_screen_and_out_of_the_picture() {
        // A sliver at the left edge: the pill slides right to stay visible.
        let area = Rect::new(0, 100, 40, 40);
        let pill = pill_rect(area, SCREEN).unwrap();
        assert!(SCREEN.contains_rect(&pill));
        assert!(pill.intersect(&area).is_empty());

        // Nowhere to go when the whole screen is recorded.
        assert_eq!(pill_rect(SCREEN, SCREEN), None);
    }

    #[test]
    fn clock_counts_minutes_and_seconds() {
        assert_eq!(clock(Duration::from_millis(900)), "0:00");
        assert_eq!(clock(Duration::from_secs(7)), "0:07");
        assert_eq!(clock(Duration::from_secs(125)), "2:05");
    }
}
