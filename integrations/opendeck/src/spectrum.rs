//! Ephemeral local-output visual history. It never derives synthetic audio
//! from track metadata, and epoch/sequence checks discard stale frames.
use std::collections::VecDeque;
use std::sync::LazyLock;

use furumi_control_protocol::SPECTRUM_BANDS;
use image::{Rgb, RgbImage};

use crate::settings::InfobarBackground;

// The input is already in dB (−60..0 dBFS). Give the commonly occupied
// middle of that range most of the blue-to-teal transition. White 26 px
// marquee text retains over 3:1 contrast even against the warmest peaks.
static COLORS: LazyLock<[Rgb<u8>; 256]> = LazyLock::new(|| {
    const STOPS: [(u8, [u8; 3]); 8] = [
        (0, [8, 10, 13]),
        (24, [46, 42, 107]),
        (64, [63, 66, 166]),
        (96, [34, 96, 193]),
        (132, [6, 132, 159]),
        (160, [44, 148, 129]),
        (192, [147, 140, 72]),
        (255, [202, 126, 47]),
    ];
    let mut colors = [Rgb([0; 3]); 256];
    for (&(low, from), &(high, to)) in STOPS.iter().zip(&STOPS[1..]) {
        let span = u16::from(high - low);
        for level in low..=high {
            let step = u16::from(level - low);
            colors[usize::from(level)] = Rgb(std::array::from_fn(|channel| {
                ((u16::from(from[channel]) * (span - step)
                    + u16::from(to[channel]) * step
                    + span / 2)
                    / span) as u8
            }));
        }
    }
    colors
});

#[derive(Clone, Debug)]
pub struct Frame {
    pub epoch: u64,
    pub sequence: u64,
    pub bands: Option<[u8; SPECTRUM_BANDS]>,
}

#[derive(Default)]
pub struct History {
    epoch: Option<u64>,
    sequence: Option<u64>,
    columns: VecDeque<[u8; SPECTRUM_BANDS]>,
}

impl History {
    pub fn clear(&mut self) {
        self.columns.clear();
    }

    pub fn ingest(&mut self, frame: Frame) {
        if self.epoch.is_some_and(|epoch| frame.epoch < epoch) {
            return;
        }
        if self.epoch != Some(frame.epoch) {
            self.columns.clear();
            self.sequence = None;
            self.epoch = Some(frame.epoch);
        }
        if self
            .sequence
            .is_some_and(|sequence| frame.sequence <= sequence)
        {
            return;
        }
        self.sequence = Some(frame.sequence);
        match frame.bands {
            Some(bands) => {
                self.columns.push_back(bands);
                if self.columns.len() > 232 {
                    self.columns.pop_front();
                }
            }
            None => self.columns.clear(),
        }
    }

    pub fn paint(
        &self,
        im: &mut RgbImage,
        (x, y, width, height): (u32, u32, u32, u32),
        mode: InfobarBackground,
    ) {
        let Some(latest) = self.columns.back() else {
            return;
        };
        let width = width.min(im.width().saturating_sub(x));
        let height = height.min(im.height().saturating_sub(y));
        if width == 0 || height == 0 {
            return;
        }
        match mode {
            InfobarBackground::None => {}
            InfobarBackground::Spectrogram => {
                for (age, bands) in self.columns.iter().rev().take(width as usize).enumerate() {
                    let px = x + width - 1 - age as u32;
                    for dy in 0..height {
                        let band = ((height - 1 - dy) * SPECTRUM_BANDS as u32 / height) as usize;
                        let level = bands[band];
                        if level != 0 {
                            im.put_pixel(px, y + dy, COLORS[usize::from(level)]);
                        }
                    }
                }
            }
            InfobarBackground::Bars => {
                let count = width.min(SPECTRUM_BANDS as u32);
                for column in 0..count {
                    // A very wide time field can leave fewer pixels than bands.
                    let first = (column * SPECTRUM_BANDS as u32 / count) as usize;
                    let end = ((column + 1) * SPECTRUM_BANDS as u32 / count) as usize;
                    let level = *latest[first..end].iter().max().unwrap();
                    let rows = (u32::from(level) * height).div_ceil(255);
                    let left = x + column * width / count;
                    let right = x + (column + 1) * width / count;
                    let gutter = u32::from(right - left >= 3);
                    for py in y + height - rows..y + height {
                        for px in left..right - gutter {
                            im.put_pixel(px, py, COLORS[usize::from(level)]);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_and_midrange_levels_are_visible_and_white_titles_keep_contrast() {
        fn luminance(rgb: Rgb<u8>) -> f64 {
            let [r, g, b] = rgb.0.map(|value| {
                let value = f64::from(value) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        let background = luminance(Rgb([8, 10, 13])) + 0.05;
        // −48 and −30 dBFS, respectively. The previous linear ramp was nearly black here.
        assert!((luminance(COLORS[51]) + 0.05) / background >= 2.0);
        assert!((luminance(COLORS[128]) + 0.05) / background >= 4.0);
        assert!(COLORS.iter().all(|&c| 1.05 / (luminance(c) + 0.05) >= 3.0));
    }

    #[test]
    fn bars_use_only_the_latest_frame_at_fixed_frequency_positions() {
        let mut history = History::default();
        let mut bands = [0; SPECTRUM_BANDS];
        bands[0] = 255;
        bands[15] = 128;
        history.ingest(Frame {
            epoch: 1,
            sequence: 1,
            bands: Some(bands),
        });
        let paint = |history: &History| {
            let mut frame = RgbImage::new(124, 32);
            history.paint(&mut frame, (0, 0, 124, 32), InfobarBackground::Bars);
            frame
        };
        let low = paint(&history);
        assert_eq!(*low.get_pixel(0, 0), COLORS[255]);
        assert_eq!(*low.get_pixel(3, 31), Rgb([0; 3])); // gutter
        assert_eq!(*low.get_pixel(60, 14), Rgb([0; 3]));
        assert_eq!(*low.get_pixel(60, 15), COLORS[128]);
        assert_eq!(*low.get_pixel(120, 31), Rgb([0; 3]));

        let mut treble = [0; SPECTRUM_BANDS];
        treble[30] = 255;
        history.ingest(Frame {
            epoch: 1,
            sequence: 2,
            bands: Some(treble),
        });
        let high = paint(&history);
        assert_eq!(*high.get_pixel(0, 31), Rgb([0; 3]));
        assert_eq!(*high.get_pixel(120, 0), COLORS[255]);
    }

    #[test]
    fn silence_preserves_the_selected_background_in_both_audio_modes() {
        let mut history = History::default();
        history.ingest(Frame {
            epoch: 1,
            sequence: 1,
            bands: Some([0; SPECTRUM_BANDS]),
        });
        for color in [Rgb([0; 3]), Rgb([8, 10, 13])] {
            for mode in [InfobarBackground::Spectrogram, InfobarBackground::Bars] {
                let mut frame = RgbImage::from_pixel(124, 32, color);
                history.paint(&mut frame, (0, 0, 124, 32), mode);
                assert!(frame.pixels().all(|&pixel| pixel == color));
            }
        }
    }

    #[test]
    fn epoch_and_sequence_prevent_old_audio_from_reappearing() {
        let mut history = History::default();
        history.ingest(Frame {
            epoch: 1,
            sequence: 1,
            bands: Some([100; 31]),
        });
        history.ingest(Frame {
            epoch: 1,
            sequence: 1,
            bands: Some([250; 31]),
        });
        assert_eq!(history.columns.len(), 1);
        history.ingest(Frame {
            epoch: 2,
            sequence: 1,
            bands: None,
        });
        assert!(history.columns.is_empty());
        history.ingest(Frame {
            epoch: 1,
            sequence: 10,
            bands: Some([255; 31]),
        });
        assert!(history.columns.is_empty());
        history.ingest(Frame {
            epoch: 2,
            sequence: 2,
            bands: Some([50; 31]),
        });
        assert_eq!(history.columns.len(), 1);
    }
}
