//! Phosphor masks, rasterised at authoring time from the bundled
//! source SVGs. No SVG/Node dependency or OS-specific font is needed at runtime.
use std::sync::LazyLock;

use image::{GrayImage, Luma, Rgb, RgbImage, RgbaImage};

const TILE: u32 = 96;
const COLUMNS: u32 = 8;

static ATLAS: LazyLock<RgbaImage> = LazyLock::new(|| {
    let image = image::load_from_memory(include_bytes!("../assets/icons/phosphor-atlas.png"))
        .expect("bundled Phosphor alpha atlas must decode")
        .into_rgba8();
    assert_eq!(
        image.dimensions(),
        (768, 384),
        "bundled icon atlas dimensions"
    );
    image
});

/// Order matches the named tiles in assets/icons/phosphor-atlas.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Icon {
    Previous,
    Play,
    Pause,
    Next,
    Repeat,
    RepeatOne,
    Shuffle,
    Back,
    SeekBack,
    SeekForward,
    Radio,
    Devices,
    NextPage,
    Album,
    Check,
    Unavailable,
    Heart,
    HeartFill,
    Sparkle,
    CoverFrame,
    EnabledFrame,
}

fn blend(im: &mut RgbImage, index: usize, color: [u8; 3]) {
    let x = (index as u32 % COLUMNS) * TILE;
    let y = (index as u32 / COLUMNS) * TILE;
    for dy in 0..im.height().min(TILE) {
        for dx in 0..im.width().min(TILE) {
            let alpha = ATLAS.get_pixel(x + dx, y + dy)[3] as u32;
            if alpha == 0 {
                continue;
            }
            let background = im.get_pixel(dx, dy).0;
            let pixel = std::array::from_fn(|channel| {
                ((background[channel] as u32 * (255 - alpha) + color[channel] as u32 * alpha + 127)
                    / 255) as u8
            });
            im.put_pixel(dx, dy, Rgb(pixel));
        }
    }
}

/// Paint a mask at its fixed native 96×96 production position. Existing pixels
/// outside its alpha coverage are preserved, including album artwork.
pub fn draw(im: &mut RgbImage, icon: Icon, color: [u8; 3]) {
    blend(im, icon as usize, color);
}

/// Eight genuine spinner-gap-fill frames. Choose e.g. elapsed_ms/100 as step.
/// The spinner occupies the Radio glyph area; it leaves the label area free.
pub fn spinner(im: &mut RgbImage, step: usize, color: [u8; 3]) {
    blend(im, Icon::EnabledFrame as usize + 1 + step % 8, color);
}

static CORNER_SPINNERS: LazyLock<Vec<GrayImage>> = LazyLock::new(|| {
    (0..8)
        .map(|step| {
            let index = Icon::EnabledFrame as usize + 1 + step;
            let x = (index as u32 % COLUMNS) * TILE + 24;
            let y = (index as u32 / COLUMNS) * TILE + 8;
            let alpha =
                GrayImage::from_fn(48, 48, |dx, dy| Luma([ATLAS.get_pixel(x + dx, y + dy)[3]]));
            image::imageops::resize(&alpha, 20, 20, image::imageops::FilterType::Triangle)
        })
        .collect()
});

/// The same genuine Phosphor spinner, scaled to a 20px bottom-right badge.
pub fn corner_spinner(im: &mut RgbImage, step: usize, color: [u8; 3]) {
    paint_mask(im, &CORNER_SPINNERS[step % 8], 72, 72, color);
}

fn paint_mask(im: &mut RgbImage, mask: &GrayImage, x: u32, y: u32, color: [u8; 3]) {
    for (dx, dy, pixel) in mask.enumerate_pixels() {
        if pixel[0] == 0 || x + dx >= im.width() || y + dy >= im.height() {
            continue;
        }
        let a = u32::from(pixel[0]);
        let old = im.get_pixel(x + dx, y + dy).0;
        let pixel = std::array::from_fn(|channel| {
            ((u32::from(old[channel]) * (255 - a) + u32::from(color[channel]) * a + 127) / 255)
                as u8
        });
        im.put_pixel(x + dx, y + dy, Rgb(pixel));
    }
}

pub const COVER_GLYPH_SIZE: u32 = 19;
static COVER_GLYPHS: LazyLock<[(Icon, GrayImage); 4]> = LazyLock::new(|| {
    [Icon::Previous, Icon::Repeat, Icon::RepeatOne, Icon::Shuffle].map(|icon| {
        let index = icon as u32;
        let sx = index % COLUMNS * TILE + 20;
        let sy = index / COLUMNS * TILE + 20;
        let alpha = GrayImage::from_fn(56, 56, |x, y| Luma([ATLAS.get_pixel(sx + x, sy + y)[3]]));
        let glyph = image::imageops::resize(
            &alpha,
            COVER_GLYPH_SIZE,
            COVER_GLYPH_SIZE,
            image::imageops::FilterType::Triangle,
        );
        (icon, glyph)
    })
});

pub fn cover_glyph(
    im: &mut RgbImage,
    icon: Icon,
    x: u32,
    y: u32,
    color: [u8; 3],
    contour: [u8; 3],
) {
    let Some((_, mask)) = COVER_GLYPHS.iter().find(|(kind, _)| *kind == icon) else {
        return;
    };
    for py in y.saturating_sub(1)..=y + 1 {
        for px in x.saturating_sub(1)..=x + 1 {
            if (px, py) != (x, y) {
                paint_mask(im, mask, px, py, contour);
            }
        }
    }
    paint_mask(im, mask, x, y, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    const ALL: [Icon; 21] = [
        Icon::Previous,
        Icon::Play,
        Icon::Pause,
        Icon::Next,
        Icon::Repeat,
        Icon::RepeatOne,
        Icon::Shuffle,
        Icon::Back,
        Icon::SeekBack,
        Icon::SeekForward,
        Icon::Radio,
        Icon::Devices,
        Icon::NextPage,
        Icon::Album,
        Icon::Check,
        Icon::Unavailable,
        Icon::Heart,
        Icon::HeartFill,
        Icon::Sparkle,
        Icon::CoverFrame,
        Icon::EnabledFrame,
    ];

    #[test]
    fn enum_order_matches_named_svg_atlas_elements() {
        let metadata: serde_json::Value =
            serde_json::from_str(include_str!("../assets/icons/phosphor-atlas.json")).unwrap();
        for (index, icon) in ALL.into_iter().enumerate() {
            assert_eq!(metadata["icons"][index]["name"], format!("{icon:?}"));
            assert_eq!(metadata["icons"][index]["index"], index);
        }
    }

    #[test]
    fn every_named_production_mask_has_visible_pixels_and_stays_inside_the_key() {
        for icon in ALL {
            let mut im = RgbImage::from_pixel(TILE, TILE, Rgb([43, 70, 90]));
            draw(&mut im, icon, [208, 220, 227]);
            assert!(im.pixels().any(|p| p.0 != [43, 70, 90]), "empty {icon:?}");
            assert_eq!(im.get_pixel(0, 0).0, [43, 70, 90]);
            assert_eq!(im.get_pixel(95, 95).0, [43, 70, 90]);
        }
    }

    #[test]
    fn frame_has_full_four_pixel_inset_and_does_not_fill_the_middle() {
        let mut im = RgbImage::from_pixel(96, 96, Rgb([0, 0, 0]));
        draw(&mut im, Icon::EnabledFrame, [255, 255, 255]);
        assert_eq!(im.get_pixel(48, 48).0, [0, 0, 0]);
        for inset in 0..4 {
            for p in 0..96 {
                assert_eq!(im.get_pixel(p, inset).0, [0, 0, 0]);
                assert_eq!(im.get_pixel(p, 95 - inset).0, [0, 0, 0]);
                assert_eq!(im.get_pixel(inset, p).0, [0, 0, 0]);
                assert_eq!(im.get_pixel(95 - inset, p).0, [0, 0, 0]);
            }
        }
        assert_eq!(im.get_pixel(48, 4).0, [255, 255, 255]);
    }

    #[test]
    fn spinner_rotates_and_wraps_without_painting_over_the_label() {
        let make = |step| {
            let mut im = RgbImage::new(96, 96);
            spinner(&mut im, step, [208, 220, 227]);
            im
        };
        assert_ne!(make(0), make(1));
        assert_eq!(make(0), make(8));
        let frame = make(3);
        for y in 68..96 {
            for x in 0..96 {
                assert_eq!(frame.get_pixel(x, y).0, [0, 0, 0]);
            }
        }
    }
}
