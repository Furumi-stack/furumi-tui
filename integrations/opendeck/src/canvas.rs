//! Neo key windows in a shared pixel space. The masked strips between
//! displays have coordinates, but never need to be painted or encoded.
use image::RgbImage;

pub const KEY_PIXELS: u32 = 96;
// 6 mm between the 14 mm displays.
pub const GAP_PX: u32 = 41;
pub const KEY_STRIDE: u32 = KEY_PIXELS + GAP_PX;
pub const WIDTH: u32 = 3 * KEY_STRIDE + KEY_PIXELS;
pub const HEIGHT: u32 = KEY_STRIDE + KEY_PIXELS;

pub fn origin(slot: usize) -> (u32, u32) {
    (
        (slot % 4) as u32 * KEY_STRIDE,
        (slot / 4) as u32 * KEY_STRIDE,
    )
}

pub fn overlay(tile: &mut RgbImage, slot: usize, layer: &RgbImage, at: (u32, u32)) {
    let (x, y) = origin(slot);
    image::imageops::overlay(
        tile,
        layer,
        i64::from(at.0) - i64::from(x),
        i64::from(at.1) - i64::from(y),
    );
}
