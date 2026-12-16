//! Demand-driven cover state. A request is scoped to a playback generation,
//! including A → B → A, and can never revive an image from an older request.
use std::time::{Duration, Instant};

use base64::Engine as _;
use furumi_control_protocol::Snapshot;
use image::RgbImage;

use crate::canvas::{self, KEY_PIXELS};
use crate::settings::AlbumMotion;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(35);
// Preserve the original, slightly tighter crop for static 2×2 covers.
pub const ART_GAP_PX: u32 = 34;
const ART_STRIDE: u32 = KEY_PIXELS + ART_GAP_PX;
const MOSAIC_SIZE: u32 = KEY_PIXELS + ART_STRIDE;
pub const COVER_SIZE: u32 = 160;
// Move a little farther than a physical gap so the centre can come into view.
const PAN_RANGE: u32 = 48;
const ZOOM_SIZE: u32 = canvas::HEIGHT + PAN_RANGE;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ArtPosition {
    Bounce(u32, u32),
    Zoom(f32, f32),
}

pub fn mosaic_slot(slot: usize) -> bool {
    matches!(slot, 0 | 1 | 4 | 5)
}

/// All cover sizes share the lifetime of a single artwork response.
pub struct PreparedArt {
    small: RgbImage,
    square: RgbImage,
    moving: RgbImage,
    zoomed: RgbImage,
    backdrop: RgbImage,
    pub since: Instant,
}

pub struct CoverReply<T> {
    pub request_id: String,
    pub artwork_id: String,
    pub image: T,
}

impl CoverReply<String> {
    /// Decode and resize on the image worker while the keys continue to accept input.
    pub fn prepare(self) -> CoverReply<Option<PreparedArt>> {
        let image = decode_png(&self.image).map(PreparedArt::new);
        CoverReply {
            request_id: self.request_id,
            artwork_id: self.artwork_id,
            image,
        }
    }
}

fn decode_png(encoded: &str) -> Option<RgbImage> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok().map(|image| image.into_rgb8())
}

impl PreparedArt {
    pub fn new(image: RgbImage) -> Self {
        let side = image.width().min(image.height());
        let square = image::imageops::crop_imm(
            &image,
            (image.width() - side) / 2,
            (image.height() - side) / 2,
            side,
            side,
        );
        // Prepare the dim, soft extension underneath the moving cover once.
        let mut wash = image::imageops::thumbnail(&*square, 5, 5);
        for channel in wash.as_mut() {
            *channel = 8 + *channel / 4;
        }
        let resize = |size| {
            image::imageops::resize(&*square, size, size, image::imageops::FilterType::Lanczos3)
        };
        Self {
            small: resize(KEY_PIXELS),
            square: resize(MOSAIC_SIZE),
            moving: resize(COVER_SIZE),
            zoomed: resize(ZOOM_SIZE),
            backdrop: image::imageops::resize(
                &wash,
                canvas::HEIGHT,
                canvas::HEIGHT,
                image::imageops::FilterType::Triangle,
            ),
            since: Instant::now(),
        }
    }
    pub fn small(&self) -> &RgbImage {
        &self.small
    }

    pub fn square(&self) -> &RgbImage {
        &self.square
    }

    pub fn static_tile(&self, slot: usize) -> RgbImage {
        let x = (slot % 4) as u32 * ART_STRIDE;
        let y = (slot / 4) as u32 * ART_STRIDE;
        image::imageops::crop_imm(self.square(), x, y, KEY_PIXELS, KEY_PIXELS).to_image()
    }

    pub fn position(&self, now: Instant, motion: AlbumMotion) -> ArtPosition {
        // All four windows sample the same 100 ms tick, even after skipped frames.
        let ticks = now.saturating_duration_since(self.since).as_millis() / 100;
        if motion == AlbumMotion::Zoom {
            // Cross diagonally, travel along one edge, then mirror the path.
            // Ease into each corner and keep fractional pixels for slow pans.
            const LEG: u128 = 100;
            let t = (ticks % LEG) as f32 / LEG as f32;
            let span = PAN_RANGE as f32;
            let offset = span * t * t * (3.0 - 2.0 * t);
            return match ticks / LEG % 4 {
                0 => ArtPosition::Zoom(offset, offset),
                1 => ArtPosition::Zoom(span - offset, span),
                2 => ArtPosition::Zoom(offset, span - offset),
                _ => ArtPosition::Zoom(span - offset, 0.0),
            };
        }
        let bounce = |speed: u128| {
            let travel = canvas::HEIGHT - COVER_SIZE;
            let phase = ((ticks * speed + 5) / 10 % u128::from(2 * travel)) as u32;
            travel - phase.abs_diff(travel)
        };
        ArtPosition::Bounce(bounce(6), bounce(4))
    }

    pub fn moving_tile(&self, slot: usize, position: ArtPosition, invert: bool) -> RgbImage {
        match position {
            ArtPosition::Bounce(x, y) => {
                let mut tile = RgbImage::new(KEY_PIXELS, KEY_PIXELS);
                if !invert {
                    canvas::overlay(&mut tile, slot, &self.backdrop, (0, 0));
                }
                canvas::overlay(&mut tile, slot, &self.moving, (x, y));
                tile
            }
            ArtPosition::Zoom(dx, dy) => {
                let (left, top) = canvas::origin(slot);
                RgbImage::from_fn(KEY_PIXELS, KEY_PIXELS, |x, y| {
                    image::imageops::interpolate_bilinear(
                        &self.zoomed,
                        (left + x) as f32 + dx,
                        (top + y) as f32 + dy,
                    )
                    .expect("the zoomed cover spans every mosaic window at both extremes")
                })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    track_key: String,
    artwork_id: Option<String>,
}

#[derive(Debug)]
struct Pending {
    request_id: String,
    artwork_id: String,
    generation: u64,
    started: Instant,
}

#[derive(Default)]
pub struct Artwork {
    identity: Option<Identity>,
    generation: u64,
    pending: Option<Pending>,
    terminal: bool,
    image: Option<PreparedArt>,
}

impl Artwork {
    pub fn observe(&mut self, snapshot: Option<&Snapshot>) {
        let identity = snapshot
            .and_then(|s| s.track.as_ref())
            .map(|track| Identity {
                track_key: track.key.clone(),
                artwork_id: track.artwork_id.clone(),
            });
        if identity != self.identity {
            self.identity = identity;
            self.generation = self.generation.wrapping_add(1);
            self.pending = None;
            self.terminal = false;
            self.image = None;
        }
    }

    pub fn needed(&self, visible: bool) -> Option<String> {
        if !visible || self.terminal || self.pending.is_some() {
            return None;
        }
        self.identity.as_ref()?.artwork_id.clone()
    }

    pub fn begin(&mut self, request_id: String, artwork_id: String, now: Instant) {
        self.pending = Some(Pending {
            request_id,
            artwork_id,
            generation: self.generation,
            started: now,
        });
    }

    pub fn matches(&self, id: &str, artwork_id: &str) -> bool {
        self.pending.as_ref().is_some_and(|p| {
            p.request_id == id && p.artwork_id == artwork_id && p.generation == self.generation
        })
    }

    pub fn complete(&mut self, id: &str, artwork_id: &str, image: Option<PreparedArt>) {
        if !self.matches(id, artwork_id) {
            return;
        }
        self.pending = None;
        self.terminal = true;
        self.image = image;
    }

    pub fn reject(&mut self, id: &str) {
        if self.pending.as_ref().is_some_and(|p| p.request_id == id) {
            self.pending = None;
            self.terminal = true;
            self.image = None;
        }
    }

    pub fn expire(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.started) >= REQUEST_TIMEOUT)
        {
            self.pending = None;
            self.terminal = true;
            self.image = None;
        }
    }

    pub fn loading(&self) -> Option<Instant> {
        self.pending.as_ref().map(|p| p.started)
    }
    #[cfg(test)]
    pub fn image(&self) -> Option<&RgbImage> {
        self.image.as_ref().map(PreparedArt::small)
    }
    pub fn prepared(&self) -> Option<&PreparedArt> {
        self.image.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::fixture;

    #[test]
    fn zoom_visits_every_corner_and_keeps_all_four_windows_filled() {
        let art = PreparedArt::new(RgbImage::from_fn(ZOOM_SIZE, ZOOM_SIZE, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 177])
        }));
        let position = |ms| art.position(art.since + Duration::from_millis(ms), AlbumMotion::Zoom);
        for (sec, dx, dy) in [
            (0, 0, 0),
            (10, 48, 48),
            (20, 0, 48),
            (30, 48, 0),
            (40, 0, 0),
        ] {
            let at = position(sec * 1000);
            assert_eq!(at, ArtPosition::Zoom(dx as f32, dy as f32));
            for slot in [0, 1, 4, 5] {
                let (x, y) = canvas::origin(slot);
                let expected =
                    image::imageops::crop_imm(&art.zoomed, x + dx, y + dy, KEY_PIXELS, KEY_PIXELS)
                        .to_image();
                assert_eq!(art.moving_tile(slot, at, false), expected);
                assert_eq!(art.moving_tile(slot, at, true), expected);
            }
        }
        let mut previous = (0.0, 0.0);
        for tick in 0..=400 {
            let ArtPosition::Zoom(x, y) = position(tick * 100) else {
                panic!()
            };
            assert!((0.0..=48.0).contains(&x) && (0.0..=48.0).contains(&y));
            assert!((x - previous.0).abs() < 1.0 && (y - previous.1).abs() < 1.0);
            previous = (x, y);
        }
    }

    #[test]
    fn zoom_interpolates_fractional_offsets_across_the_same_gap() {
        let art = PreparedArt::new(RgbImage::from_fn(ZOOM_SIZE, ZOOM_SIZE, |x, y| {
            image::Rgb([if x % 2 == 0 { 0 } else { 200 }, (y % 256) as u8, 177])
        }));
        let at = art.position(art.since + Duration::from_millis(2500), AlbumMotion::Zoom);
        assert_eq!(at, ArtPosition::Zoom(7.5, 7.5));
        for slot in [0, 1, 4, 5] {
            let tile = art.moving_tile(slot, at, false);
            assert!(tile.pixels().all(|p| p[0] == 100 && p[2] == 177));
            assert_eq!(tile.get_pixel(0, 0)[1], canvas::origin(slot).1 as u8 + 8);
        }
    }

    #[test]
    fn no_request_without_visible_cover_and_missing_is_terminal_for_this_generation() {
        let mut s = fixture();
        s.track.as_mut().unwrap().artwork_id = Some("art-A".into());
        let mut art = Artwork::default();
        art.observe(Some(&s));
        assert_eq!(art.needed(false), None);
        assert_eq!(art.needed(true), Some("art-A".into()));
        art.begin("request-A".into(), "art-A".into(), Instant::now());
        assert!(art.loading().is_some());
        art.complete("request-A", "art-A", None);
        assert!(art.image().is_none());
        assert!(art.loading().is_none());
        assert_eq!(art.needed(true), None);
        art.observe(Some(&s));
        assert_eq!(art.needed(true), None);
    }

    #[test]
    fn returning_to_same_artwork_rejects_the_first_a_response_by_request_id() {
        let now = Instant::now();
        let mut s = fixture();
        s.track.as_mut().unwrap().artwork_id = Some("same-cover".into());
        let mut art = Artwork::default();
        art.observe(Some(&s));
        art.begin("A-first".into(), "same-cover".into(), now);
        let original_key = s.track.as_ref().unwrap().key.clone();
        s.track.as_mut().unwrap().key = "B".into();
        art.observe(Some(&s));
        s.track.as_mut().unwrap().key = original_key;
        art.observe(Some(&s));
        art.begin("A-new".into(), "same-cover".into(), now);
        let image = RgbImage::new(96, 96);
        art.complete(
            "A-first",
            "same-cover",
            Some(PreparedArt::new(image.clone())),
        );
        assert!(art.image().is_none());
        assert!(art.loading().is_some());
        art.complete("A-new", "same-cover", Some(PreparedArt::new(image.clone())));
        assert_eq!(art.image(), Some(&image));
    }

    #[test]
    fn timeout_and_reject_clear_loading_without_retry_or_late_image() {
        let now = Instant::now();
        let mut s = fixture();
        s.track.as_mut().unwrap().artwork_id = Some("art".into());
        let mut art = Artwork::default();
        art.observe(Some(&s));
        art.begin("timeout".into(), "art".into(), now);
        art.expire(now + REQUEST_TIMEOUT);
        art.complete(
            "timeout",
            "art",
            Some(PreparedArt::new(RgbImage::new(96, 96))),
        );
        assert!(art.image().is_none());
        assert_eq!(art.needed(true), None);
        s.track.as_mut().unwrap().key = "next".into();
        art.observe(Some(&s));
        art.begin("rejected".into(), "art".into(), now);
        art.reject("other");
        assert!(art.loading().is_some());
        art.reject("rejected");
        assert!(art.loading().is_none());
        assert_eq!(art.needed(true), None);
    }
}
