//! Grabbing screen pixels. Each desktop needs its own method, so the work
//! is behind [`Backend`] and [`detect`] picks one that works here.

mod kwin;

use std::sync::Arc;

use anyhow::Result;

use crate::bitmap::{Bitmap, Rect};

/// A frozen picture of the whole desktop plus what is known about its layout.
/// Rectangles are in image pixels.
#[derive(Clone)]
pub struct Shot {
    pub image: Arc<Bitmap>,
    /// Where the image sits in the compositor's coordinate space. Images are
    /// captured at native resolution, so one logical unit is `scale` pixels.
    pub logical_origin: (i32, i32),
    pub scale: f32,
    /// One rectangle per monitor.
    pub screens: Vec<Rect>,
    /// Visible windows, topmost first. Empty when the desktop does not say.
    pub windows: Vec<Rect>,
    pub cursor: Option<(i32, i32)>,
}

impl Shot {
    /// A shot with no layout information: one screen, no windows.
    pub fn plain(image: Bitmap) -> Shot {
        let bounds = image.bounds();
        Shot {
            image: Arc::new(image),
            logical_origin: (0, 0),
            scale: 1.0,
            screens: vec![bounds],
            windows: Vec::new(),
            cursor: None,
        }
    }

    /// The monitor containing an image pixel (the whole image if unknown).
    pub fn screen_at(&self, x: i32, y: i32) -> Rect {
        self.screens
            .iter()
            .find(|screen| screen.contains(x, y))
            .copied()
            .unwrap_or_else(|| self.image.bounds())
    }

    /// Converts an image-pixel rectangle to compositor coordinates.
    pub fn to_logical(&self, rect: Rect) -> Rect {
        let scaled = rect.scale(1.0 / self.scale);
        scaled.translate(self.logical_origin.0, self.logical_origin.1)
    }
}

/// A fixed part of the desktop to grab repeatedly while recording.
#[derive(Clone, Copy, Debug)]
pub struct Area {
    /// In the pixel space of the [`Shot`] it was selected on.
    pub pixels: Rect,
    /// The same area in compositor coordinates.
    pub logical: Rect,
}

pub trait Backend: Send + Sync {
    fn name(&self) -> &'static str;

    /// Captures every monitor, without the mouse cursor.
    fn capture(&self) -> Result<Shot>;

    /// Whether [`Backend::capture_area`] works, i.e. recording is possible.
    fn can_record(&self) -> bool;

    /// Captures one area as it looks right now.
    fn capture_area(&self, area: &Area, include_cursor: bool) -> Result<Bitmap>;
}

/// Picks the capture method for the running desktop session.
pub fn detect() -> Result<Arc<dyn Backend>> {
    let mut problems = Vec::new();
    match kwin::KwinBackend::connect() {
        Ok(backend) => return Ok(Arc::new(backend)),
        Err(error) => problems.push(format!("KWin: {error:#}")),
    }
    anyhow::bail!(
        "no way to capture the screen on this desktop:\n  {}",
        problems.join("\n  ")
    )
}
