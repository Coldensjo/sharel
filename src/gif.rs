//! Streaming GIF encoder tuned for screen recordings.
//!
//! Screens mostly stand still, so each frame stores only the rectangle that
//! changed, with the unchanged pixels inside it left transparent. That keeps
//! files small, and keeps still areas perfectly steady: they are never
//! re-quantized, so they cannot shimmer between frames.

use std::{io::Write, time::Duration};

use anyhow::{Context as _, Result, bail};
use color_quant::NeuQuant;

use crate::bitmap::{Bitmap, Rect};

/// Palette slot reserved for "same as the previous frame".
const TRANSPARENT: u8 = 255;
/// Colors available to a frame's own pixels.
const MAX_COLORS: usize = 255;

/// The fewest pixels NeuQuant trains well on; smaller samples are repeated.
const MIN_TRAINING_PIXELS: usize = 2048;
/// Training cost is linear in the sample; beyond this more adds little.
const MAX_TRAINING_PIXELS: usize = 60_000;

/// Summed per-channel distance up to which a color counts as matched. Flat
/// areas of a user interface make even small shifts visible, so this is tight.
const CLOSE: u32 = 6;
/// When a frame has too many colors for all to be stored exactly, a color
/// covering at least one pixel in this many still is.
const COMMON_SHARE: usize = 1000;
/// Slots always left to the quantizer for the uncommon colors.
const MIN_BLENDED: usize = 64;
/// A palette is reused for the next frame while the share of pixels it
/// matches badly stays within this many per mille of how it did on the
/// frame it was built for.
const REUSE_SLACK: usize = 10;

/// Browsers treat delays under 20ms as 100ms, so never go below it.
const MIN_DELAY_CS: u16 = 2;

type Rgb = [u8; 3];

/// How often each color occurs among a frame's changed pixels.
type Histogram = std::collections::HashMap<Rgb, usize>;

/// Up to 255 colors for one frame, with lookups from any color to the
/// nearest of them.
struct Palette {
    colors: Vec<Rgb>,
    /// Colors that are in the palette, to their slots.
    exact: std::collections::HashMap<Rgb, u8>,
    /// Other colors asked about so far: nearest slot and its distance.
    nearest: std::collections::HashMap<Rgb, (u8, u32)>,
    /// Per mille of pixels matched worse than [`CLOSE`] on the frame this
    /// palette was built for. Zero for palettes that hold every color.
    baseline: usize,
}

impl Palette {
    fn from_colors(colors: Vec<Rgb>) -> Palette {
        debug_assert!(colors.len() <= MAX_COLORS);
        let mut exact = std::collections::HashMap::with_capacity(colors.len());
        for (slot, color) in colors.iter().enumerate() {
            // The quantizer can produce a color twice; the first slot wins.
            exact.entry(*color).or_insert(slot as u8);
        }
        Palette {
            colors,
            exact,
            nearest: Default::default(),
            baseline: 0,
        }
    }

    /// Builds a palette for a frame's changed pixels. Every color gets its
    /// own slot when they fit. Otherwise the common colors do, since those
    /// are the flat areas where an off shade would show, and the rest
    /// share what remains through NeuQuant.
    fn build(histogram: &Histogram, total: usize) -> Palette {
        let mut by_count: Vec<(Rgb, usize)> = histogram
            .iter()
            .map(|(color, count)| (*color, *count))
            .collect();
        // Ties broken by color so the same frame always gives the same file.
        by_count.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        if by_count.len() <= MAX_COLORS {
            return Palette::from_colors(by_count.into_iter().map(|(color, _)| color).collect());
        }

        let common = by_count
            .iter()
            .take(MAX_COLORS - MIN_BLENDED)
            .take_while(|(_, count)| count * COMMON_SHARE >= total)
            .count();
        let (kept, blended) = by_count.split_at(common);
        let mut colors: Vec<Rgb> = kept.iter().map(|(color, _)| *color).collect();

        // Train on the uncommon colors in proportion to how often they occur.
        let blended_total: usize = blended.iter().map(|(_, count)| count).sum();
        let mut sample: Vec<u8> = Vec::new();
        for (color, count) in blended {
            let copies =
                (count * MAX_TRAINING_PIXELS).div_ceil(blended_total.max(MAX_TRAINING_PIXELS));
            for _ in 0..copies.max(1) {
                sample.extend_from_slice(&[color[0], color[1], color[2], 255]);
            }
        }
        while sample.len() < MIN_TRAINING_PIXELS * 4 {
            sample.extend_from_within(..);
        }
        let quantizer = NeuQuant::new(1, MAX_COLORS - colors.len(), &sample);
        colors.extend(
            quantizer
                .color_map_rgb()
                .chunks_exact(3)
                .map(|rgb| [rgb[0], rgb[1], rgb[2]]),
        );

        let mut palette = Palette::from_colors(colors);
        palette.baseline = palette.badly_matched(histogram) * 1000 / total.max(1);
        palette
    }

    /// Tries to make this palette, built for an earlier frame, serve a new
    /// frame's pixels as well as a fresh one would. New colors take free
    /// slots while there are any. Returns whether the palette can be used.
    fn adopt(&mut self, histogram: &Histogram, total: usize) -> bool {
        let mut missing: Vec<(Rgb, usize)> = histogram
            .iter()
            .filter(|(color, _)| !self.exact.contains_key(*color))
            .map(|(color, count)| (*color, *count))
            .collect();
        if missing.is_empty() {
            return true;
        }
        missing.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let free = MAX_COLORS - self.colors.len();
        if free > 0 {
            for (color, _) in missing.iter().take(free) {
                self.exact.insert(*color, self.colors.len() as u8);
                self.colors.push(*color);
            }
            // New slots may now be the nearest for colors asked about before.
            self.nearest.clear();
            if missing.len() <= free {
                return true;
            }
        }
        self.badly_matched(histogram) * 1000 / total.max(1) <= self.baseline + REUSE_SLACK
    }

    /// How many of the histogram's pixels land further than [`CLOSE`] from
    /// their color.
    fn badly_matched(&mut self, histogram: &Histogram) -> usize {
        histogram
            .iter()
            .filter(|(color, _)| self.lookup(**color).1 > CLOSE)
            .map(|(_, count)| *count)
            .sum()
    }

    /// The slot nearest to a color, and how far off it is.
    fn lookup(&mut self, color: Rgb) -> (u8, u32) {
        if let Some(slot) = self.exact.get(&color) {
            return (*slot, 0);
        }
        if let Some(found) = self.nearest.get(&color) {
            return *found;
        }
        let found = self
            .colors
            .iter()
            .enumerate()
            .map(|(slot, candidate)| (slot as u8, distance(*candidate, color)))
            .min_by_key(|(_, distance)| *distance)
            .unwrap_or((0, u32::MAX));
        self.nearest.insert(color, found);
        found
    }

    /// The color table as GIF wants it: 256 RGB entries.
    fn table(&self) -> Vec<u8> {
        let mut table = Vec::with_capacity(256 * 3);
        for color in &self.colors {
            table.extend_from_slice(color);
        }
        table.resize(256 * 3, 0);
        table
    }
}

/// `Option<Palette>` narrowed to palettes that can serve a frame.
trait Adopt {
    fn filter_map_adopted(self, histogram: &Histogram, total: usize) -> Option<Palette>;
}

impl Adopt for Option<Palette> {
    fn filter_map_adopted(self, histogram: &Histogram, total: usize) -> Option<Palette> {
        let mut palette = self?;
        palette.adopt(histogram, total).then_some(palette)
    }
}

fn distance(a: Rgb, b: Rgb) -> u32 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (*a as i32 - b as i32).unsigned_abs())
        .sum()
}

struct Pending {
    frame: gif::Frame<'static>,
    at: Duration,
}

pub struct GifWriter<W: Write> {
    encoder: gif::Encoder<W>,
    width: u32,
    height: u32,
    /// The last frame's source pixels, to find what changed.
    shown: Option<Vec<u8>>,
    /// The newest frame, held back until the next one tells how long it lasts.
    pending: Option<Pending>,
    palette: Option<Palette>,
    /// Rounding error carried between frame delays, in centiseconds.
    carry: f64,
    frames: u32,
}

impl<W: Write> GifWriter<W> {
    pub fn new(out: W, width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 || width > u16::MAX as u32 || height > u16::MAX as u32 {
            bail!("cannot make a {width}x{height} GIF");
        }
        let mut encoder =
            gif::Encoder::new(out, width as u16, height as u16, &[]).context("starting the GIF")?;
        encoder.set_repeat(gif::Repeat::Infinite)?;
        Ok(Self {
            encoder,
            width,
            height,
            shown: None,
            pending: None,
            palette: None,
            carry: 0.0,
            frames: 0,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Frames written so far (a still screen adds none).
    pub fn frames(&self) -> u32 {
        self.frames + self.pending.is_some() as u32
    }

    /// Adds what the screen looked like `at` this time since the start.
    /// Times must not go backwards.
    pub fn push(&mut self, image: &Bitmap, at: Duration) -> Result<()> {
        if (image.width, image.height) != (self.width, self.height) {
            bail!(
                "frame is {}x{}, the recording is {}x{}",
                image.width,
                image.height,
                self.width,
                self.height
            );
        }
        let Some(area) = changed_area(self.shown.as_deref(), image) else {
            // Nothing moved: the previous frame simply stays up longer.
            return Ok(());
        };
        self.flush_pending(at)?;

        let first = self.shown.is_none();
        let stride = self.width as usize * 4;
        let shown = self.shown.as_deref();

        let is_changed = |offset: usize| {
            shown.is_none_or(|shown| shown[offset..offset + 3] != image.data[offset..offset + 3])
        };
        let rgb_at = |offset: usize| -> Rgb {
            // Bitmaps are BGRA.
            [
                image.data[offset + 2],
                image.data[offset + 1],
                image.data[offset],
            ]
        };

        // Count the colors of the pixels that changed. Screens are made of
        // runs of one color, so remember the last one between pixels.
        let mut histogram = Histogram::new();
        let mut total = 0usize;
        let mut run: Option<(Rgb, usize)> = None;
        for y in area.y..area.bottom() {
            let row = y as usize * stride;
            for x in area.x..area.right() {
                let offset = row + x as usize * 4;
                if !is_changed(offset) {
                    continue;
                }
                total += 1;
                let color = rgb_at(offset);
                match &mut run {
                    Some((last, count)) if *last == color => *count += 1,
                    _ => {
                        if let Some((last, count)) = run.replace((color, 1)) {
                            *histogram.entry(last).or_default() += count;
                        }
                    }
                }
            }
        }
        if let Some((last, count)) = run {
            *histogram.entry(last).or_default() += count;
        }

        // Keep the previous frame's palette only if it serves this frame as
        // well as a new one would; building one is the slow part.
        let mut palette = self
            .palette
            .take()
            .filter_map_adopted(&histogram, total)
            .unwrap_or_else(|| Palette::build(&histogram, total));

        // Lay the indices out over the changed rectangle.
        let mut buffer = Vec::with_capacity(area.w as usize * area.h as usize);
        let mut last: Option<(Rgb, u8)> = None;
        for y in area.y..area.bottom() {
            let row = y as usize * stride;
            for x in area.x..area.right() {
                let offset = row + x as usize * 4;
                if !is_changed(offset) {
                    buffer.push(TRANSPARENT);
                    continue;
                }
                let color = rgb_at(offset);
                let slot = match last {
                    Some((previous, slot)) if previous == color => slot,
                    _ => palette.lookup(color).0,
                };
                last = Some((color, slot));
                buffer.push(slot);
            }
        }
        let table = palette.table();
        self.palette = Some(palette);

        self.pending = Some(Pending {
            frame: gif::Frame {
                delay: 0,
                dispose: gif::DisposalMethod::Keep,
                transparent: (!first).then_some(TRANSPARENT),
                needs_user_input: false,
                top: area.y as u16,
                left: area.x as u16,
                width: area.w as u16,
                height: area.h as u16,
                interlaced: false,
                palette: Some(table),
                buffer: buffer.into(),
            },
            at,
        });
        match &mut self.shown {
            Some(shown) => shown.copy_from_slice(&image.data),
            None => self.shown = Some(image.data.clone()),
        }
        Ok(())
    }

    /// Writes the held-back frame, lasting until `until`.
    fn flush_pending(&mut self, until: Duration) -> Result<()> {
        let Some(mut pending) = self.pending.take() else {
            return Ok(());
        };
        let exact = until.saturating_sub(pending.at).as_secs_f64() * 100.0 + self.carry;
        let delay = exact.round().clamp(MIN_DELAY_CS as f64, u16::MAX as f64);
        self.carry = exact - delay;
        pending.frame.delay = delay as u16;
        self.encoder
            .write_frame(&pending.frame)
            .context("writing a GIF frame")?;
        self.frames += 1;
        Ok(())
    }

    /// Completes the file. `end` is when recording stopped, which sets how
    /// long the final frame stays up.
    pub fn finish(mut self, end: Duration) -> Result<W> {
        if self.pending.is_none() && self.frames == 0 {
            bail!("nothing was recorded");
        }
        self.flush_pending(end)?;
        self.encoder.into_inner().context("finishing the GIF")
    }
}

/// The smallest rectangle covering every pixel that differs from `shown`,
/// the whole image for the first frame, or `None` if nothing differs.
fn changed_area(shown: Option<&[u8]>, image: &Bitmap) -> Option<Rect> {
    let Some(shown) = shown else {
        return Some(image.bounds());
    };
    let (width, height) = (image.width as usize, image.height as usize);
    let stride = width * 4;
    let rows_differ =
        |y: usize| shown[y * stride..(y + 1) * stride] != image.data[y * stride..(y + 1) * stride];
    let top = (0..height).find(|&y| rows_differ(y))?;
    let bottom = (top..height).rev().find(|&y| rows_differ(y))?;

    let mut left = width;
    let mut right = 0;
    for y in top..=bottom {
        let old = &shown[y * stride..(y + 1) * stride];
        let new = &image.data[y * stride..(y + 1) * stride];
        // Alpha is ignored: screens are opaque.
        let differs = |x: usize| old[x * 4..x * 4 + 3] != new[x * 4..x * 4 + 3];
        if let Some(x) = (0..left).find(|&x| differs(x)) {
            left = x;
        }
        if let Some(x) = (right..width).rev().find(|&x| differs(x)) {
            right = right.max(x);
        }
    }
    if left > right {
        // Only alpha differed.
        return None;
    }
    Some(Rect::new(
        left as i32,
        top as i32,
        (right - left + 1) as i32,
        (bottom - top + 1) as i32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes a GIF into fully composited RGBA frames with their delays.
    fn decode(bytes: &[u8]) -> (u16, u16, Vec<(Vec<u8>, u16)>) {
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut decoder = options.read_info(bytes).unwrap();
        let (width, height) = (decoder.width(), decoder.height());
        let mut canvas = vec![0u8; width as usize * height as usize * 4];
        let mut frames = Vec::new();
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            for row in 0..frame.height as usize {
                for column in 0..frame.width as usize {
                    let source = (row * frame.width as usize + column) * 4;
                    let pixel = &frame.buffer[source..source + 4];
                    if pixel[3] == 0 {
                        continue;
                    }
                    let target = ((frame.top as usize + row) * width as usize
                        + frame.left as usize
                        + column)
                        * 4;
                    canvas[target..target + 4].copy_from_slice(pixel);
                }
            }
            frames.push((canvas.clone(), frame.delay));
        }
        (width, height, frames)
    }

    fn rgb_at(canvas: &[u8], width: u16, x: usize, y: usize) -> [u8; 3] {
        let offset = (y * width as usize + x) * 4;
        [canvas[offset], canvas[offset + 1], canvas[offset + 2]]
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn flat_colors_survive_exactly() {
        let mut first = Bitmap::filled(40, 30, [240, 240, 240]);
        first.fill_rect(Rect::new(5, 5, 10, 10), [200, 30, 30]);
        let mut second = first.clone();
        second.fill_rect(Rect::new(20, 12, 8, 6), [30, 60, 200]);

        let mut writer = GifWriter::new(Vec::new(), 40, 30).unwrap();
        writer.push(&first, ms(0)).unwrap();
        writer.push(&second, ms(100)).unwrap();
        let bytes = writer.finish(ms(200)).unwrap();

        let (width, height, frames) = decode(&bytes);
        assert_eq!((width, height), (40, 30));
        assert_eq!(frames.len(), 2);
        assert_eq!(rgb_at(&frames[0].0, width, 7, 7), [200, 30, 30]);
        assert_eq!(rgb_at(&frames[0].0, width, 22, 14), [240, 240, 240]);
        // The second frame adds the blue box and keeps everything else.
        assert_eq!(rgb_at(&frames[1].0, width, 22, 14), [30, 60, 200]);
        assert_eq!(rgb_at(&frames[1].0, width, 7, 7), [200, 30, 30]);
        assert_eq!(rgb_at(&frames[1].0, width, 39, 29), [240, 240, 240]);
    }

    #[test]
    fn later_frames_store_only_what_changed() {
        let first = Bitmap::filled(200, 150, [20, 20, 20]);
        let mut second = first.clone();
        second.fill_rect(Rect::new(50, 40, 4, 3), [255, 255, 255]);

        let mut writer = GifWriter::new(Vec::new(), 200, 150).unwrap();
        writer.push(&first, ms(0)).unwrap();
        writer.push(&second, ms(50)).unwrap();
        let bytes = writer.finish(ms(100)).unwrap();

        let mut decoder = gif::DecodeOptions::new().read_info(&bytes[..]).unwrap();
        let full = decoder.read_next_frame().unwrap().unwrap();
        assert_eq!(
            (full.left, full.top, full.width, full.height),
            (0, 0, 200, 150)
        );
        let patch = decoder.read_next_frame().unwrap().unwrap();
        assert_eq!(
            (patch.left, patch.top, patch.width, patch.height),
            (50, 40, 4, 3)
        );
    }

    #[test]
    fn still_frames_extend_the_previous_one() {
        let first = Bitmap::filled(16, 16, [1, 2, 3]);
        let mut moved = first.clone();
        moved.set_rgb(3, 3, [250, 250, 250]);

        let mut writer = GifWriter::new(Vec::new(), 16, 16).unwrap();
        writer.push(&first, ms(0)).unwrap();
        writer.push(&first, ms(100)).unwrap();
        writer.push(&first, ms(200)).unwrap();
        assert_eq!(writer.frames(), 1);
        writer.push(&moved, ms(300)).unwrap();
        let bytes = writer.finish(ms(400)).unwrap();

        let (_, _, frames) = decode(&bytes);
        assert_eq!(frames.len(), 2);
        // The first frame covered 0-300ms, the second 300-400ms.
        assert_eq!(frames[0].1, 30);
        assert_eq!(frames[1].1, 10);
    }

    #[test]
    fn delays_add_up_to_the_recording_length() {
        // 15 fps is 66.67ms a frame, which centiseconds cannot express; the
        // rounding error must not accumulate.
        let mut writer = GifWriter::new(Vec::new(), 8, 8).unwrap();
        let mut image = Bitmap::filled(8, 8, [0, 0, 0]);
        let frame_count = 45u64;
        for index in 0..frame_count {
            image.set_rgb((index % 8) as i32, 0, [index as u8 * 5 + 5, 0, 0]);
            writer
                .push(&image, Duration::from_micros(index * 66_667))
                .unwrap();
        }
        let bytes = writer
            .finish(Duration::from_micros(frame_count * 66_667))
            .unwrap();
        let (_, _, frames) = decode(&bytes);
        assert_eq!(frames.len(), frame_count as usize);
        let total: u32 = frames.iter().map(|(_, delay)| *delay as u32).sum();
        assert_eq!(total, 300, "45 frames at 15 fps last 3 seconds");
    }

    #[test]
    fn many_colors_are_approximated_closely() {
        // A smooth two-axis gradient has far more than 255 colors.
        let (width, height) = (128u32, 96u32);
        let mut image = Bitmap::filled(width, height, [0, 0, 0]);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                image.set_rgb(x, y, [(x * 2) as u8, (y * 2) as u8, ((x + y) % 256) as u8]);
            }
        }
        let mut writer = GifWriter::new(Vec::new(), width, height).unwrap();
        writer.push(&image, ms(0)).unwrap();
        let bytes = writer.finish(ms(100)).unwrap();
        let (decoded_width, _, frames) = decode(&bytes);

        let mut total_error = 0u64;
        for y in 0..height as usize {
            for x in 0..width as usize {
                let got = rgb_at(&frames[0].0, decoded_width, x, y);
                let want = image.rgb(x as i32, y as i32).unwrap();
                total_error += distance(got, want) as u64;
            }
        }
        let mean = total_error as f64 / (width * height) as f64;
        assert!(mean < 30.0, "mean color error {mean:.1} is too high");
    }

    #[test]
    fn a_new_scene_gets_a_new_palette() {
        // Reds only, then blues only: the first palette cannot serve the second.
        let (width, height) = (64u32, 64u32);
        let mut reds = Bitmap::filled(width, height, [0, 0, 0]);
        let mut blues = Bitmap::filled(width, height, [0, 0, 0]);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                reds.set_rgb(x, y, [(x * 4) as u8, (y / 4) as u8, 0]);
                blues.set_rgb(x, y, [0, (y / 4) as u8, (x * 4) as u8]);
            }
        }
        let mut writer = GifWriter::new(Vec::new(), width, height).unwrap();
        writer.push(&reds, ms(0)).unwrap();
        writer.push(&blues, ms(100)).unwrap();
        let bytes = writer.finish(ms(200)).unwrap();
        let (decoded_width, _, frames) = decode(&bytes);
        let got = rgb_at(&frames[1].0, decoded_width, 60, 10);
        let want = blues.rgb(60, 10).unwrap();
        assert!(distance(got, want) <= 36, "{got:?} is far from {want:?}");
    }

    /// A patch of far more than 255 colors, like a photo or a popup with
    /// shaded text.
    fn busy_patch(image: &mut Bitmap, area: Rect) {
        for y in 0..area.h {
            for x in 0..area.w {
                let color = [
                    (20 + x * 2).min(255) as u8,
                    (25 + y * 3).min(255) as u8,
                    (40 + x + y).min(255) as u8,
                ];
                image.set_rgb(area.x + x, area.y + y, color);
            }
        }
    }

    #[test]
    fn background_is_exact_again_after_a_busy_patch_goes_away() {
        // A popup opens over a flat background and closes again. The spot
        // it covered must return to exactly the background color, not to
        // the popup palette's nearest shade.
        let background = [35, 38, 41];
        let plain = Bitmap::filled(200, 120, background);
        let mut popup = plain.clone();
        busy_patch(&mut popup, Rect::new(20, 30, 100, 70));

        let mut writer = GifWriter::new(Vec::new(), 200, 120).unwrap();
        writer.push(&plain, ms(0)).unwrap();
        writer.push(&popup, ms(100)).unwrap();
        writer.push(&plain, ms(200)).unwrap();
        let bytes = writer.finish(ms(300)).unwrap();

        let (width, _, frames) = decode(&bytes);
        assert_eq!(frames.len(), 3);
        for (x, y) in [(0, 0), (25, 35), (70, 60), (119, 99), (199, 119)] {
            assert_eq!(rgb_at(&frames[2].0, width, x, y), background, "at {x},{y}");
        }
    }

    #[test]
    fn common_colors_stay_exact_beside_many_others() {
        // One frame with a flat panel next to a busy picture: too many
        // colors for all to be exact, but the panel's must be.
        let panel = [49, 54, 59];
        let mut image = Bitmap::filled(240, 120, panel);
        busy_patch(&mut image, Rect::new(120, 0, 120, 120));

        let mut writer = GifWriter::new(Vec::new(), 240, 120).unwrap();
        writer.push(&image, ms(0)).unwrap();
        let bytes = writer.finish(ms(100)).unwrap();

        let (width, _, frames) = decode(&bytes);
        for (x, y) in [(0, 0), (60, 60), (119, 119)] {
            assert_eq!(rgb_at(&frames[0].0, width, x, y), panel, "at {x},{y}");
        }
        // The picture is approximated, but closely.
        let mut total_error = 0u64;
        for y in 0..120 {
            for x in 120..240 {
                let got = rgb_at(&frames[0].0, width, x, y);
                total_error += distance(got, image.rgb(x as i32, y as i32).unwrap()) as u64;
            }
        }
        let mean = total_error as f64 / (120.0 * 120.0);
        assert!(mean < 30.0, "mean color error {mean:.1} is too high");
    }

    #[test]
    fn similar_colors_are_not_merged() {
        // Two shades a hair apart, as in a hovered row: both must survive.
        let mut first = Bitmap::filled(60, 40, [35, 38, 41]);
        first.fill_rect(Rect::new(0, 10, 60, 10), [33, 36, 43]);
        let mut second = first.clone();
        second.fill_rect(Rect::new(0, 20, 60, 10), [36, 39, 42]);

        let mut writer = GifWriter::new(Vec::new(), 60, 40).unwrap();
        writer.push(&first, ms(0)).unwrap();
        writer.push(&second, ms(100)).unwrap();
        let bytes = writer.finish(ms(200)).unwrap();

        let (width, _, frames) = decode(&bytes);
        assert_eq!(rgb_at(&frames[1].0, width, 5, 5), [35, 38, 41]);
        assert_eq!(rgb_at(&frames[1].0, width, 5, 15), [33, 36, 43]);
        assert_eq!(rgb_at(&frames[1].0, width, 5, 25), [36, 39, 42]);
    }

    #[test]
    fn a_growing_set_of_colors_stays_exact() {
        // Each frame adds colors; while they fit in one palette every one
        // of them is reproduced exactly.
        let mut image = Bitmap::filled(64, 64, [10, 10, 10]);
        let mut writer = GifWriter::new(Vec::new(), 64, 64).unwrap();
        writer.push(&image, ms(0)).unwrap();
        for step in 0..40i32 {
            image.fill_rect(
                Rect::new(step, step, 8, 8),
                [(step * 6) as u8, 200, (255 - step * 5) as u8],
            );
            writer.push(&image, ms(50 * (step as u64 + 1))).unwrap();
        }
        let bytes = writer.finish(ms(2100)).unwrap();
        let (width, _, frames) = decode(&bytes);
        let last = &frames.last().unwrap().0;
        for y in 0..64 {
            for x in 0..64 {
                assert_eq!(
                    rgb_at(last, width, x, y),
                    image.rgb(x as i32, y as i32).unwrap()
                );
            }
        }
    }

    #[test]
    fn rejects_bad_input() {
        assert!(GifWriter::new(Vec::new(), 0, 10).is_err());
        assert!(GifWriter::new(Vec::new(), 70_000, 10).is_err());

        let mut writer = GifWriter::new(Vec::new(), 8, 8).unwrap();
        assert!(
            writer
                .push(&Bitmap::filled(9, 8, [0, 0, 0]), ms(0))
                .is_err()
        );
        assert!(
            writer.finish(ms(10)).is_err(),
            "an empty recording is an error"
        );
    }

    #[test]
    fn changed_area_is_tight() {
        let first = Bitmap::filled(20, 20, [0, 0, 0]);
        let mut second = first.clone();
        second.set_rgb(4, 6, [9, 9, 9]);
        second.set_rgb(11, 15, [9, 9, 9]);
        assert_eq!(changed_area(None, &first), Some(first.bounds()));
        assert_eq!(changed_area(Some(&first.data), &first), None);
        assert_eq!(
            changed_area(Some(&first.data), &second),
            Some(Rect::new(4, 6, 8, 10))
        );
    }
}
