//! The region picker: a frozen copy of the screen covering every monitor,
//! on which the user clicks a detected region or drags a rectangle.

use std::sync::Arc;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Corners, CursorStyle, Entity,
    FocusHandle, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render,
    RenderImage, Rgba, ScrollDelta, ScrollEvent, Styled as _, Window, WindowBounds, WindowKind,
    WindowOptions, canvas, div, fill, layer_shell, point, px, rgb, rgba, size,
};

use crate::{bitmap::Rect, capture::Shot, config, detect::EdgeMap, theme};

/// What the selection will be used for; only changes the picker's colors and
/// hint text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Screenshot,
    Gif,
    Video,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A region of the shot, in image pixels.
    Selected(Rect),
    Cancelled,
}

/// The mouse must travel this far (in image pixels) with the button down
/// before a press counts as a drag rather than a click.
const DRAG_THRESHOLD: i32 = 4;

/// Regions smaller than this are skipped when choosing what to highlight
/// first; they stay reachable by scrolling.
const MIN_DEFAULT_SIDE: i32 = 24;

/// Gap between the cursor and the magnifier.
const MAGNIFIER_OFFSET: f32 = 22.0;

/// Touchpad scroll distance that counts as one step through the regions.
const SCROLL_STEP: f32 = 40.0;

/// Lines GPUI reports for one notch of a mouse wheel.
const LINES_PER_NOTCH: f32 = 3.0;

struct Drag {
    start: (i32, i32),
    moved: bool,
}

/// State shared by the picker's windows (one per monitor).
pub struct Overlay {
    shot: Shot,
    texture: Arc<RenderImage>,
    edges: Option<Arc<EdgeMap>>,
    options: config::Capture,
    mode: Mode,
    cursor: Option<(i32, i32)>,
    drag: Option<Drag>,
    /// Regions under the cursor, smallest first.
    candidates: Vec<Rect>,
    picked: Option<Rect>,
    /// Whether `picked` was chosen by scrolling rather than by default.
    picked_by_user: bool,
    scroll: f32,
    windows: Vec<AnyWindowHandle>,
    closed: bool,
    on_finish: Option<Box<dyn FnOnce(Outcome, &mut App)>>,
}

impl Overlay {
    /// Shows the picker on every monitor. `on_finish` runs once, after the
    /// user picks a region or cancels; the picker closes itself first.
    pub fn open(
        shot: Shot,
        mode: Mode,
        options: config::Capture,
        on_finish: impl FnOnce(Outcome, &mut App) + 'static,
        cx: &mut App,
    ) -> Entity<Overlay> {
        let texture = render_image(&shot);
        let cursor = shot.cursor;
        let overlay = cx.new(|_| Overlay {
            shot,
            texture,
            edges: None,
            options,
            mode,
            cursor: None,
            drag: None,
            candidates: Vec::new(),
            picked: None,
            picked_by_user: false,
            scroll: 0.0,
            windows: Vec::new(),
            closed: false,
            on_finish: Some(Box::new(on_finish)),
        });
        if let Some((x, y)) = cursor {
            overlay.update(cx, |overlay, cx| overlay.set_cursor(x, y, cx));
        }

        // Finding edges takes a moment on big screens; the picker is usable
        // (windows and free drags) before it lands.
        if overlay.read(cx).options.snap_to_regions {
            let image = overlay.read(cx).shot.image.clone();
            let edges = cx
                .background_executor()
                .spawn(async move { Arc::new(EdgeMap::build(&image)) });
            let weak = overlay.downgrade();
            cx.spawn(async move |cx| {
                let edges = edges.await;
                weak.update(cx, |overlay, cx| {
                    overlay.edges = Some(edges);
                    overlay.refresh_candidates();
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }

        let (logical_origin, scale) = {
            let shot = &overlay.read(cx).shot;
            (shot.logical_origin, shot.scale)
        };
        let wayland = cx.compositor_name() == "Wayland";
        for display in cx.displays() {
            let bounds = display.bounds();
            // This monitor's top-left corner within the shot.
            let origin = (
                ((f32::from(bounds.origin.x) - logical_origin.0 as f32) * scale).round() as i32,
                ((f32::from(bounds.origin.y) - logical_origin.1 as f32) * scale).round() as i32,
            );
            let kind = if wayland {
                WindowKind::LayerShell(layer_shell::LayerShellOptions {
                    namespace: "sharel-picker".into(),
                    layer: layer_shell::Layer::Overlay,
                    anchor: layer_shell::Anchor::TOP
                        | layer_shell::Anchor::BOTTOM
                        | layer_shell::Anchor::LEFT
                        | layer_shell::Anchor::RIGHT,
                    // Cover panels and docks too instead of fitting between them.
                    exclusive_zone: Some(px(-1.0)),
                    keyboard_interactivity: layer_shell::KeyboardInteractivity::Exclusive,
                    ..Default::default()
                })
            } else {
                WindowKind::PopUp
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: true,
                show: true,
                kind,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                display_id: Some(display.id()),
                app_id: Some(crate::paths::APP_ID.into()),
                window_decorations: None,
                ..Default::default()
            };
            let state = overlay.clone();
            let opening = cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| OverlayView::new(state, origin, cx));
                let focus_handle = view.read(cx).focus_handle.clone();
                window.focus(&focus_handle, cx);
                view
            });
            let weak = overlay.downgrade();
            cx.spawn(async move |cx| {
                let handle = match opening.await {
                    Ok(handle) => AnyWindowHandle::from(handle),
                    Err(error) => {
                        log::error!("could not open the region picker: {error:#}");
                        return;
                    }
                };
                let keep = weak
                    .update(cx, |overlay, _| {
                        if overlay.closed {
                            false
                        } else {
                            overlay.windows.push(handle);
                            true
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    // Finished before this window existed.
                    cx.update(|cx| close_window(handle, cx));
                }
            })
            .detach();
        }

        overlay
    }

    pub fn shot(&self) -> &Shot {
        &self.shot
    }

    /// Closes every picker window without reporting an outcome.
    pub fn close(&mut self, cx: &mut App) {
        self.closed = true;
        self.on_finish = None;
        let texture = self.texture.clone();
        for handle in self.windows.drain(..) {
            let texture = texture.clone();
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, _| {
                        // Free the full-screen texture right away.
                        window.drop_image(texture).ok();
                        window.remove_window();
                    })
                    .ok();
            });
        }
    }

    fn finish(&mut self, outcome: Outcome, cx: &mut Context<Self>) {
        let Some(on_finish) = self.on_finish.take() else {
            return;
        };
        self.close(cx);
        cx.defer(move |cx| on_finish(outcome, cx));
    }

    fn accent(&self) -> Rgba {
        match self.mode {
            Mode::Screenshot => theme::ACCENT,
            Mode::Gif | Mode::Video => theme::RECORD,
        }
    }

    fn set_cursor(&mut self, x: i32, y: i32, cx: &mut Context<Self>) {
        let bounds = self.shot.image.bounds();
        let position = (x.clamp(0, bounds.w - 1), y.clamp(0, bounds.h - 1));
        if self.cursor == Some(position) {
            return;
        }
        self.cursor = Some(position);
        if let Some(drag) = &mut self.drag {
            let (dx, dy) = (position.0 - drag.start.0, position.1 - drag.start.1);
            if dx.abs() >= DRAG_THRESHOLD || dy.abs() >= DRAG_THRESHOLD {
                drag.moved = true;
            }
        } else {
            self.refresh_candidates();
        }
        cx.notify();
    }

    /// Recomputes which regions lie under the cursor and which is highlighted.
    fn refresh_candidates(&mut self) {
        self.candidates.clear();
        let Some((x, y)) = self.cursor else {
            self.picked = None;
            return;
        };
        let screen = self.shot.screen_at(x, y);
        if !self.options.snap_to_regions {
            self.picked = None;
            return;
        }

        let window = self
            .shot
            .windows
            .iter()
            .find(|window| window.contains(x, y))
            .map(|window| window.intersect(&screen));
        let limit = window.unwrap_or(screen);
        if let Some(edges) = &self.edges {
            self.candidates = edges.regions_at(x, y, limit);
        }
        for outer in [window, Some(screen)].into_iter().flatten() {
            // Detected regions that reach past the window, or all but fill
            // it, give way to the window itself.
            self.candidates
                .retain(|rect| outer.contains_rect(rect) && !nearly_equal(rect, &outer));
            if !outer.is_empty() {
                self.candidates.push(outer);
            }
        }

        // A region chosen by scrolling stays while the cursor is inside it;
        // otherwise start again from the smallest region of a useful size.
        let keep = self.picked.filter(|picked| {
            self.picked_by_user && picked.contains(x, y) && self.candidates.contains(picked)
        });
        self.picked_by_user = keep.is_some();
        self.picked = keep.or_else(|| {
            self.candidates
                .iter()
                .find(|rect| rect.w >= MIN_DEFAULT_SIDE && rect.h >= MIN_DEFAULT_SIDE)
                .or(self.candidates.last())
                .copied()
        });
    }

    /// Moves the highlight to the next larger (`steps > 0`) or smaller region.
    fn step_region(&mut self, steps: i32, cx: &mut Context<Self>) {
        if self.drag.is_some() || self.candidates.is_empty() {
            return;
        }
        let current = self
            .picked
            .and_then(|picked| self.candidates.iter().position(|rect| *rect == picked))
            .unwrap_or(0) as i32;
        let next = (current + steps).clamp(0, self.candidates.len() as i32 - 1);
        self.picked = Some(self.candidates[next as usize]);
        self.picked_by_user = true;
        cx.notify();
    }

    /// The rectangle a release or click would capture right now.
    fn selection(&self) -> Option<Rect> {
        match (&self.drag, self.cursor) {
            (Some(drag), Some(cursor)) if drag.moved => {
                Some(Rect::from_corners(drag.start, cursor))
            }
            _ => self.picked,
        }
    }

    fn press(&mut self, cx: &mut Context<Self>) {
        if let Some(cursor) = self.cursor {
            self.drag = Some(Drag {
                start: cursor,
                moved: false,
            });
            cx.notify();
        }
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.as_ref() else {
            return;
        };
        let selection = if drag.moved {
            self.selection()
        } else {
            // A plain click takes the highlighted region, or failing that the
            // monitor under the cursor.
            self.picked
                .or_else(|| self.cursor.map(|(x, y)| self.shot.screen_at(x, y)))
        };
        self.drag = None;
        match selection.filter(|rect| !rect.is_empty()) {
            Some(rect) => self.finish(Outcome::Selected(rect), cx),
            None => cx.notify(),
        }
    }

    /// Escape and right-click: abandon a drag in progress, else leave.
    fn back_out(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            self.refresh_candidates();
            cx.notify();
        } else {
            self.finish(Outcome::Cancelled, cx);
        }
    }
}

/// Whether two rectangles differ by no more than a border's width.
fn nearly_equal(a: &Rect, b: &Rect) -> bool {
    const SLACK: i32 = 4;
    (a.x - b.x).abs() <= SLACK
        && (a.y - b.y).abs() <= SLACK
        && (a.right() - b.right()).abs() <= SLACK
        && (a.bottom() - b.bottom()).abs() <= SLACK
}

fn close_window(handle: AnyWindowHandle, cx: &mut App) {
    handle
        .update(cx, |_, window, _| window.remove_window())
        .ok();
}

fn render_image(shot: &Shot) -> Arc<RenderImage> {
    let image = &shot.image;
    let buffer = image::RgbaImage::from_raw(image.width, image.height, image.data.clone())
        .expect("bitmap dimensions match its data");
    Arc::new(RenderImage::new(smallvec::SmallVec::from_elem(
        image::Frame::new(buffer),
        1,
    )))
}

/// One monitor's view of the picker.
pub struct OverlayView {
    overlay: Entity<Overlay>,
    /// This monitor's top-left corner in image pixels.
    origin: (i32, i32),
    focus_handle: FocusHandle,
}

impl OverlayView {
    fn new(overlay: Entity<Overlay>, origin: (i32, i32), cx: &mut Context<Self>) -> Self {
        cx.observe(&overlay, |_, _, cx| cx.notify()).detach();
        Self {
            overlay,
            origin,
            focus_handle: cx.focus_handle(),
        }
    }

    fn image_point(&self, position: Point<Pixels>, scale: f32) -> (i32, i32) {
        (
            self.origin.0 + (f32::from(position.x) * scale).floor() as i32,
            self.origin.1 + (f32::from(position.y) * scale).floor() as i32,
        )
    }

    fn track(&self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let scale = self.overlay.read(cx).shot.scale;
        let (x, y) = self.image_point(position, scale);
        self.overlay
            .update(cx, |overlay, cx| overlay.set_cursor(x, y, cx));
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.track(event.position, cx);
    }

    fn on_left_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.track(event.position, cx);
        self.overlay.update(cx, |overlay, cx| overlay.press(cx));
    }

    fn on_left_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.track(event.position, cx);
        self.overlay.update(cx, |overlay, cx| overlay.release(cx));
    }

    fn on_right_down(&mut self, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.overlay.update(cx, |overlay, cx| overlay.back_out(cx));
    }

    fn on_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.overlay.update(cx, |overlay, cx| {
            let steps = match event.delta {
                ScrollDelta::Lines(lines) => lines.y / LINES_PER_NOTCH,
                ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / SCROLL_STEP,
            };
            overlay.scroll += steps;
            let whole = overlay.scroll.trunc();
            if whole != 0.0 {
                overlay.scroll -= whole;
                // Scrolling up widens the selection.
                overlay.step_region(whole as i32, cx);
            }
        });
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.overlay
            .update(cx, |overlay, cx| match event.keystroke.key.as_str() {
                "escape" => overlay.back_out(cx),
                "enter" | "space" => {
                    if let Some(rect) = overlay.selection() {
                        overlay.finish(Outcome::Selected(rect), cx);
                    }
                }
                "up" | "right" => overlay.step_region(1, cx),
                "down" | "left" => overlay.step_region(-1, cx),
                _ => {}
            });
    }
}

/// Everything the paint pass needs, in window coordinates.
struct Scene {
    texture: Arc<RenderImage>,
    image_bounds: Bounds<Pixels>,
    selection: Option<Bounds<Pixels>>,
    dragging: bool,
    accent: Rgba,
    crosshair: Option<Point<Pixels>>,
    magnifier: Option<Magnifier>,
}

struct Magnifier {
    bounds: Bounds<Pixels>,
    cells: u32,
    cell_size: f32,
    /// Row-major colors; `None` is beyond the edge of the screen.
    colors: Vec<Option<[u8; 3]>>,
}

impl Render for OverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay.read(cx);
        let scale = overlay.shot.scale;
        let origin = self.origin;
        let viewport = window.viewport_size();
        let to_window = |rect: Rect| -> Bounds<Pixels> {
            Bounds::new(
                point(
                    px((rect.x - origin.0) as f32 / scale),
                    px((rect.y - origin.1) as f32 / scale),
                ),
                size(px(rect.w as f32 / scale), px(rect.h as f32 / scale)),
            )
        };

        let image_rect = overlay.shot.image.bounds();
        let view_rect = Rect::new(
            origin.0,
            origin.1,
            (f32::from(viewport.width) * scale).ceil() as i32,
            (f32::from(viewport.height) * scale).ceil() as i32,
        );
        // The cursor only matters to the monitor it is on.
        let cursor = overlay.cursor.filter(|(x, y)| view_rect.contains(*x, *y));
        let cursor_point = cursor.map(|(x, y)| {
            point(
                px((x - origin.0) as f32 / scale),
                px((y - origin.1) as f32 / scale),
            )
        });
        let selection = overlay.selection();
        let dragging = overlay.drag.as_ref().is_some_and(|drag| drag.moved);
        let accent = overlay.accent();

        let magnifier = cursor
            .zip(cursor_point)
            .filter(|_| overlay.options.magnifier)
            .map(|((x, y), at)| {
                let cells = overlay.options.magnifier_pixels;
                let cell_size = overlay.options.magnifier_zoom as f32;
                let side = px(cells as f32 * cell_size);
                let half = cells as i32 / 2;
                let mut colors = Vec::with_capacity((cells * cells) as usize);
                for row in -half..=half {
                    for column in -half..=half {
                        colors.push(overlay.shot.image.rgb(x + column, y + row));
                    }
                }
                // Below-right of the cursor, flipping to stay on screen. The
                // label under the magnifier needs room as well.
                let offset = px(MAGNIFIER_OFFSET);
                let label_room = px(34.0);
                let mut left = at.x + offset;
                if left + side > viewport.width - px(4.0) {
                    left = at.x - offset - side;
                }
                let mut top = at.y + offset;
                if top + side + label_room > viewport.height - px(4.0) {
                    top = at.y - offset - side - label_room;
                }
                Magnifier {
                    bounds: Bounds::new(
                        point(left.max(px(4.0)), top.max(px(4.0))),
                        size(side, side),
                    ),
                    cells,
                    cell_size,
                    colors,
                }
            });

        // Labels are ordinary elements placed over the canvas.
        let mut labels = Vec::new();
        if let Some(rect) = selection {
            let bounds = to_window(rect);
            let height = px(22.0);
            let top = if bounds.origin.y >= height + px(6.0) {
                bounds.origin.y - height - px(6.0)
            } else {
                bounds.origin.y + px(6.0)
            };
            let left = bounds.origin.x.max(px(6.0)).min(viewport.width - px(110.0));
            labels.push(
                pill()
                    .left(left)
                    .top(top)
                    .h(height)
                    .child(format!("{} × {}", rect.w, rect.h)),
            );
        }
        if let (Some(magnifier), Some((x, y))) = (&magnifier, cursor) {
            let color = overlay.shot.image.rgb(x, y).unwrap_or([0, 0, 0]);
            labels.push(
                pill()
                    .left(magnifier.bounds.origin.x)
                    .top(magnifier.bounds.origin.y + magnifier.bounds.size.height + px(8.0))
                    .h(px(24.0))
                    .gap_2()
                    .child(
                        div()
                            .size(px(12.0))
                            .rounded(px(3.0))
                            .border_1()
                            .border_color(rgba(0xffffff66))
                            .bg(rgb(u32::from_be_bytes([0, color[0], color[1], color[2]]))),
                    )
                    .child(format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2]))
                    .child(
                        div()
                            .text_color(rgba(0xffffff99))
                            .child(format!("{x}, {y}")),
                    ),
            );
        }
        // The hint sits at the top of the monitor under the cursor and gets
        // out of the way once the user is busy near it.
        let show_hint = !dragging
            && cursor_point.is_some_and(|at| at.y > px(90.0))
            && view_rect.intersect(&image_rect).w > 0;
        let hint = show_hint.then(|| {
            let (badge, action) = match overlay.mode {
                Mode::Screenshot => ("Screenshot", "capture"),
                Mode::Gif => ("GIF", "record"),
                Mode::Video => ("Video", "record"),
            };
            let snap = overlay.options.snap_to_regions;
            let text = if snap {
                format!("Click to {action} the highlighted region, or drag a rectangle  ·  Scroll to grow or shrink  ·  Esc to cancel")
            } else {
                format!("Drag a rectangle to {action}, or click for the whole screen  ·  Esc to cancel")
            };
            div()
                .absolute()
                .top(px(18.0))
                .left_0()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(30.0))
                        .px_3()
                        .rounded(px(15.0))
                        .bg(theme::PILL)
                        .border_1()
                        .border_color(rgba(0xffffff1f))
                        .text_size(px(12.5))
                        .text_color(rgba(0xffffffd9))
                        .child(
                            div()
                                .px_2()
                                .h(px(18.0))
                                .flex()
                                .items_center()
                                .rounded(px(9.0))
                                .bg(accent)
                                .text_color(rgb(0xffffff))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(badge),
                        )
                        .child(text),
                )
        });

        let scene = Scene {
            texture: overlay.texture.clone(),
            image_bounds: to_window(image_rect),
            selection: selection.map(to_window),
            dragging,
            accent,
            crosshair: cursor_point.filter(|_| overlay.options.crosshair),
            magnifier,
        };

        div()
            .size_full()
            .relative()
            .bg(rgb(0x000000))
            .font_family(theme::ui_font())
            .cursor(CursorStyle::Crosshair)
            .track_focus(&self.focus_handle)
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_left_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_left_up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_down))
            .on_scroll(cx.listener(Self::on_wheel))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| paint_scene(&scene, bounds, window),
                )
                .absolute()
                .size_full(),
            )
            .children(labels)
            .children(hint)
    }
}

/// A small dark label.
fn pill() -> gpui::Div {
    div()
        .absolute()
        .flex()
        .items_center()
        .px_2()
        .rounded(px(6.0))
        .bg(theme::PILL)
        .border_1()
        .border_color(rgba(0xffffff1f))
        .text_size(px(12.0))
        .text_color(rgb(0xffffff))
        .whitespace_nowrap()
}

fn paint_scene(scene: &Scene, bounds: Bounds<Pixels>, window: &mut Window) {
    if let Err(error) = window.paint_image(
        bounds,
        scene.image_bounds,
        Corners::default(),
        scene.texture.clone(),
        0,
        false,
    ) {
        log::error!("could not draw the screen image: {error:#}");
    }

    let one = px(1.0);
    match scene.selection {
        Some(selection) => {
            // Darken everything but the selection: four bands around it.
            let shade = theme::SHADE;
            let (left, top) = (selection.origin.x, selection.origin.y);
            let (right, bottom) = (left + selection.size.width, top + selection.size.height);
            let (view_right, view_bottom) = (
                bounds.origin.x + bounds.size.width,
                bounds.origin.y + bounds.size.height,
            );
            let bands = [
                Bounds::from_corners(bounds.origin, point(view_right, top)),
                Bounds::from_corners(
                    point(bounds.origin.x, bottom),
                    point(view_right, view_bottom),
                ),
                Bounds::from_corners(point(bounds.origin.x, top), point(left, bottom)),
                Bounds::from_corners(point(right, top), point(view_right, bottom)),
            ];
            for band in bands {
                if band.size.width > px(0.0) && band.size.height > px(0.0) {
                    window.paint_quad(fill(band, shade));
                }
            }
            // A dark hairline outside the accent line keeps the frame
            // visible on any background.
            paint_frame(window, selection.dilate(one), rgba(0x00000066), one);
            let weight = if scene.dragging { one } else { px(2.0) };
            paint_frame(window, selection, scene.accent, weight);
        }
        None => window.paint_quad(fill(bounds, theme::SHADE_IDLE)),
    }

    if let Some(at) = scene.crosshair {
        let line = rgba(0xffffff59);
        window.paint_quad(fill(
            Bounds::new(point(bounds.origin.x, at.y), size(bounds.size.width, one)),
            line,
        ));
        window.paint_quad(fill(
            Bounds::new(point(at.x, bounds.origin.y), size(one, bounds.size.height)),
            line,
        ));
    }

    if let Some(magnifier) = &scene.magnifier {
        paint_magnifier(magnifier, scene.accent, window);
    }
}

/// Draws a rectangular outline `weight` thick, inside `bounds`.
fn paint_frame(window: &mut Window, bounds: Bounds<Pixels>, color: Rgba, weight: Pixels) {
    let (left, top) = (bounds.origin.x, bounds.origin.y);
    let (width, height) = (bounds.size.width, bounds.size.height);
    let sides = [
        Bounds::new(point(left, top), size(width, weight)),
        Bounds::new(point(left, top + height - weight), size(width, weight)),
        Bounds::new(point(left, top), size(weight, height)),
        Bounds::new(point(left + width - weight, top), size(weight, height)),
    ];
    for side in sides {
        window.paint_quad(fill(side, color));
    }
}

fn paint_magnifier(magnifier: &Magnifier, accent: Rgba, window: &mut Window) {
    let bounds = magnifier.bounds;
    let cell = px(magnifier.cell_size);
    let one = px(1.0);

    // Backing plate, slightly larger than the pixels, for a border.
    window.paint_quad(gpui::quad(
        bounds.dilate(px(3.0)),
        px(5.0),
        rgb(0x0b0f14),
        one,
        rgba(0xffffff40),
        gpui::BorderStyle::default(),
    ));

    for (index, color) in magnifier.colors.iter().enumerate() {
        let column = (index as u32 % magnifier.cells) as f32;
        let row = (index as u32 / magnifier.cells) as f32;
        let color = match color {
            Some([r, g, b]) => rgb(u32::from_be_bytes([0, *r, *g, *b])),
            None => rgb(0x1a1f26),
        };
        window.paint_quad(fill(
            Bounds::new(
                point(
                    bounds.origin.x + cell * column,
                    bounds.origin.y + cell * row,
                ),
                size(cell, cell),
            ),
            color,
        ));
    }

    // Faint grid once the pixels are big enough to tell apart.
    if magnifier.cell_size >= 6.0 {
        let line = rgba(0x00000026);
        for index in 1..magnifier.cells {
            let offset = cell * index as f32;
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x + offset, bounds.origin.y),
                    size(one, bounds.size.height),
                ),
                line,
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x, bounds.origin.y + offset),
                    size(bounds.size.width, one),
                ),
                line,
            ));
        }
    }

    // Tint the cursor's row and column, then box the exact pixel.
    let middle = (magnifier.cells / 2) as f32;
    let tint = Rgba { a: 0.22, ..accent };
    window.paint_quad(fill(
        Bounds::new(
            point(bounds.origin.x, bounds.origin.y + cell * middle),
            size(bounds.size.width, cell),
        ),
        tint,
    ));
    window.paint_quad(fill(
        Bounds::new(
            point(bounds.origin.x + cell * middle, bounds.origin.y),
            size(cell, bounds.size.height),
        ),
        tint,
    ));
    let center = Bounds::new(
        point(
            bounds.origin.x + cell * middle,
            bounds.origin.y + cell * middle,
        ),
        size(cell, cell),
    );
    paint_frame(window, center.dilate(one), rgba(0x000000cc), one);
    paint_frame(window, center, rgb(0xffffff), one);
}
