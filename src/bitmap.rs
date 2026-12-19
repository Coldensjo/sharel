//! Raw screen pixels and integer rectangles.

use std::{fs::File, io::BufWriter, path::Path};

use anyhow::{Context as _, Result};

/// An axis-aligned rectangle in whole pixels. `w`/`h` are extents, so the
/// rectangle covers `x..x + w` and `y..y + h`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    /// The rectangle spanned by two corner points, in any order. Both points
    /// are included, so a zero-length drag still covers one pixel.
    pub fn from_corners(a: (i32, i32), b: (i32, i32)) -> Self {
        let x = a.0.min(b.0);
        let y = a.1.min(b.1);
        Self::new(x, y, (a.0 - b.0).abs() + 1, (a.1 - b.1).abs() + 1)
    }

    pub const fn right(&self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub const fn area(&self) -> i64 {
        self.w as i64 * self.h as i64
    }

    pub const fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub const fn contains_rect(&self, other: &Rect) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    pub fn intersect(&self, other: &Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Rect::new(x, y, (right - x).max(0), (bottom - y).max(0))
    }

    pub fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    /// Scales every edge by `factor`, rounding outwards-neutral (to nearest).
    pub fn scale(&self, factor: f32) -> Rect {
        let x = (self.x as f32 * factor).round() as i32;
        let y = (self.y as f32 * factor).round() as i32;
        let right = (self.right() as f32 * factor).round() as i32;
        let bottom = (self.bottom() as f32 * factor).round() as i32;
        Rect::new(x, y, right - x, bottom - y)
    }
}

/// An opaque image stored as tightly packed BGRA8 rows (the byte order both
/// compositors and GPUI's renderer use natively).
#[derive(Clone)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Bitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitmap({}x{})", self.width, self.height)
    }
}

impl Bitmap {
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Self {
        assert_eq!(data.len(), width as usize * height as usize * 4);
        Self {
            width,
            height,
            data,
        }
    }

    pub fn filled(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..width as usize * height as usize {
            data.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
        Self::new(width, height, data)
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    /// The `[r, g, b]` color at a pixel, or `None` outside the image.
    pub fn rgb(&self, x: i32, y: i32) -> Option<[u8; 3]> {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        Some([self.data[i + 2], self.data[i + 1], self.data[i]])
    }

    pub fn set_rgb(&mut self, x: i32, y: i32, rgb: [u8; 3]) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.data[i..i + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
    }

    pub fn fill_rect(&mut self, rect: Rect, rgb: [u8; 3]) {
        let rect = rect.intersect(&self.bounds());
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                self.set_rgb(x, y, rgb);
            }
        }
    }

    pub fn row(&self, y: u32) -> &[u8] {
        let stride = self.width as usize * 4;
        &self.data[y as usize * stride..(y as usize + 1) * stride]
    }

    /// Copies out the part of the image inside `rect` (clamped to the image).
    pub fn crop(&self, rect: Rect) -> Bitmap {
        let rect = rect.intersect(&self.bounds());
        let mut data = Vec::with_capacity(rect.w as usize * rect.h as usize * 4);
        for y in rect.y..rect.bottom() {
            let row = self.row(y as u32);
            data.extend_from_slice(&row[rect.x as usize * 4..rect.right() as usize * 4]);
        }
        Bitmap::new(rect.w as u32, rect.h as u32, data)
    }

    /// Tightly packed RGBA8 with every pixel forced opaque.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = self.data.clone();
        for px in out.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        out
    }

    /// Tightly packed RGB8.
    pub fn to_rgb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.width as usize * self.height as usize * 3);
        for px in self.data.chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        out
    }

    pub fn from_rgba(width: u32, height: u32, mut rgba: Vec<u8>) -> Self {
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        Self::new(width, height, rgba)
    }

    pub fn encode_png(&self, out: impl std::io::Write) -> Result<()> {
        let mut encoder = png::Encoder::new(out, self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        // Screenshots are saved on the capture path; favor speed over the
        // last few percent of file size.
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.to_rgb())?;
        writer.finish()?;
        Ok(())
    }

    pub fn save_png(&self, path: &Path) -> Result<()> {
        let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
        self.encode_png(BufWriter::new(file))
            .with_context(|| format!("writing {}", path.display()))
    }

    pub fn decode_png(bytes: &[u8]) -> Result<Bitmap> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let size = reader
            .output_buffer_size()
            .context("PNG is too large to decode")?;
        let mut buf = vec![0; size];
        let info = reader.next_frame(&mut buf)?;
        buf.truncate(info.buffer_size());
        let pixels = info.width as usize * info.height as usize;
        let mut data = Vec::with_capacity(pixels * 4);
        match info.color_type {
            png::ColorType::Rgb => {
                for px in buf.chunks_exact(3) {
                    data.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
            }
            png::ColorType::Rgba => {
                for px in buf.chunks_exact(4) {
                    data.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
            }
            png::ColorType::Grayscale => {
                for px in buf.iter() {
                    data.extend_from_slice(&[*px, *px, *px, 255]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for px in buf.chunks_exact(2) {
                    data.extend_from_slice(&[px[0], px[0], px[0], 255]);
                }
            }
            png::ColorType::Indexed => anyhow::bail!("unexpected indexed PNG after expansion"),
        }
        Ok(Bitmap::new(info.width, info.height, data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_from_corners_is_order_independent() {
        let a = Rect::from_corners((10, 20), (4, 8));
        let b = Rect::from_corners((4, 8), (10, 20));
        assert_eq!(a, b);
        assert_eq!(a, Rect::new(4, 8, 7, 13));
    }

    #[test]
    fn rect_intersect_and_contains() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
        assert!(a.intersect(&Rect::new(20, 20, 5, 5)).is_empty());
        assert!(a.contains(9, 9));
        assert!(!a.contains(10, 9));
        assert!(a.contains_rect(&Rect::new(2, 2, 8, 8)));
        assert!(!a.contains_rect(&b));
    }

    #[test]
    fn crop_and_png_round_trip() {
        let mut bitmap = Bitmap::filled(8, 6, [10, 20, 30]);
        bitmap.fill_rect(Rect::new(2, 1, 3, 2), [200, 100, 50]);
        let crop = bitmap.crop(Rect::new(2, 1, 3, 2));
        assert_eq!((crop.width, crop.height), (3, 2));
        assert_eq!(crop.rgb(0, 0), Some([200, 100, 50]));

        let mut png = Vec::new();
        bitmap.encode_png(&mut png).unwrap();
        let decoded = Bitmap::decode_png(&png).unwrap();
        assert_eq!(decoded.data, bitmap.data);
    }

    #[test]
    fn crop_clamps_to_image() {
        let bitmap = Bitmap::filled(4, 4, [1, 2, 3]);
        let crop = bitmap.crop(Rect::new(2, 2, 10, 10));
        assert_eq!((crop.width, crop.height), (2, 2));
    }
}
