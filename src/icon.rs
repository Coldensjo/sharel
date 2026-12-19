//! ShareL's icon, rasterized from the bundled SVG at whatever size is asked.

/// The icon as it is installed for the desktop.
pub const SVG: &str = include_str!("../assets/icon.svg");

/// Teal in the SVG source; swapped out for the recording variant.
const BRAND_FILL: &str = "#0d9488";
const RECORDING_FILL: &str = "#dc2626";

/// Renders the icon as straight (non-premultiplied) RGBA, `size` pixels
/// square. `recording` gives the red variant shown while a GIF is recording.
pub fn rgba(size: u32, recording: bool) -> Vec<u8> {
    let source = if recording {
        SVG.replace(BRAND_FILL, RECORDING_FILL)
    } else {
        SVG.to_owned()
    };
    let tree = resvg::usvg::Tree::from_str(&source, &resvg::usvg::Options::default())
        .expect("the bundled icon is valid SVG");
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(size.max(1), size.max(1)).expect("icon size is non-zero");
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(data: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * size + x) * 4) as usize;
        data[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn renders_at_any_size() {
        for size in [16, 22, 48, 128] {
            assert_eq!(rgba(size, false).len(), (size * size * 4) as usize);
        }
    }

    #[test]
    fn has_rounded_corners_a_teal_body_and_a_white_center() {
        let size = 64;
        let data = rgba(size, false);
        assert_eq!(pixel(&data, size, 0, 0)[3], 0, "corner is transparent");
        assert_eq!(pixel(&data, size, 32, 4), [0x0d, 0x94, 0x88, 255]);
        assert_eq!(pixel(&data, size, 32, 32), [255, 255, 255, 255]);
    }

    #[test]
    fn recording_variant_is_red() {
        let size = 64;
        let data = rgba(size, true);
        assert_eq!(pixel(&data, size, 32, 4), [0xdc, 0x26, 0x26, 255]);
    }
}
