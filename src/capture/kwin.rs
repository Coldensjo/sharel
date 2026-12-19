//! KDE Plasma (Wayland and X11): KWin's `ScreenShot2` D-Bus interface.

use std::{sync::Arc, time::Duration};

use anyhow::Result;

use super::{Area, Backend, Shot};
use crate::{
    bitmap::{Bitmap, Rect},
    kde::Kde,
};

/// The layout arrives in a millisecond or two; never hold a capture for it.
const LAYOUT_TIMEOUT: Duration = Duration::from_millis(250);

pub struct KwinBackend {
    kde: Arc<Kde>,
}

impl KwinBackend {
    pub fn connect() -> Result<Self> {
        Ok(Self {
            kde: Arc::new(Kde::connect()?),
        })
    }
}

impl Backend for KwinBackend {
    fn name(&self) -> &'static str {
        "KWin"
    }

    fn capture(&self) -> Result<Shot> {
        // Ask for the layout while the pixels are in flight.
        let (image, layout) = std::thread::scope(|scope| {
            let layout = scope.spawn(|| self.kde.layout(LAYOUT_TIMEOUT));
            let image = self.kde.capture_workspace(false);
            (image, layout.join().expect("layout thread panicked"))
        });
        let image = image?;
        let layout = match layout {
            Ok(layout) => layout,
            Err(error) => {
                log::warn!("no window layout from KWin, snapping uses pixels only: {error:#}");
                return Ok(Shot::plain(image));
            }
        };

        // The image spans the bounding box of all screens.
        let Some(workspace) = layout
            .screens
            .iter()
            .map(|screen| screen.rect())
            .reduce(|a, b| union(&a, &b))
            .filter(|workspace| !workspace.is_empty())
        else {
            return Ok(Shot::plain(image));
        };
        let scale = image.width as f32 / workspace.w as f32;
        let to_pixels = |rect: Rect| -> Rect {
            rect.translate(-workspace.x, -workspace.y)
                .scale(scale)
                .intersect(&image.bounds())
        };

        Ok(Shot {
            screens: layout.screens.iter().map(|s| to_pixels(s.rect())).collect(),
            windows: layout
                .windows
                .iter()
                .map(|window| to_pixels(window.rect()))
                .filter(|rect| !rect.is_empty())
                .collect(),
            cursor: layout.cursor.map(|(x, y)| {
                (
                    ((x - workspace.x) as f32 * scale) as i32,
                    ((y - workspace.y) as f32 * scale) as i32,
                )
            }),
            logical_origin: (workspace.x, workspace.y),
            scale,
            image: Arc::new(image),
        })
    }

    fn can_record(&self) -> bool {
        true
    }

    fn capture_area(&self, area: &Area, include_cursor: bool) -> Result<Bitmap> {
        self.kde.capture_area(area.logical, include_cursor)
    }
}

fn union(a: &Rect, b: &Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(
        x,
        y,
        a.right().max(b.right()) - x,
        a.bottom().max(b.bottom()) - y,
    )
}
