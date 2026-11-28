//! Latest local audio levels. A connection owns a receiver only for the
//! lifetime of its subscription, so multiple decks share one sampled frame.
use std::time::{Duration, Instant};

use furumi_control_protocol::{SPECTRUM_BANDS, ServerMessage};
use tokio::sync::watch;

const FRAME_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Frame {
    epoch: u64,
    sequence: u64,
    bands: Option<[u8; SPECTRUM_BANDS]>,
}

pub(crate) struct Spectrum {
    pub(super) frames: watch::Sender<Frame>,
    last_frame: Option<Instant>,
}

impl Default for Spectrum {
    fn default() -> Self {
        Self {
            frames: watch::Sender::new(Frame::default()),
            last_frame: None,
        }
    }
}

impl Spectrum {
    pub(crate) fn sample(&mut self, at: Instant, levels: &[f64]) {
        if self.frames.receiver_count() == 0
            || self
                .last_frame
                .is_some_and(|last| at.saturating_duration_since(last) < FRAME_INTERVAL)
        {
            return;
        }
        let Ok(levels) = <&[f64; SPECTRUM_BANDS]>::try_from(levels) else {
            return;
        };
        self.last_frame = Some(at);
        let bands = levels.map(|level| (level.clamp(0.0, 1.0) * 255.0).round() as u8);
        self.frames.send_modify(|frame| {
            frame.sequence = frame.sequence.wrapping_add(1);
            frame.bands = Some(bands);
        });
    }

    pub(crate) fn clear(&mut self) {
        if self.last_frame.take().is_some() {
            self.frames.send_modify(|frame| {
                frame.epoch = frame.epoch.wrapping_add(1);
                frame.sequence = frame.sequence.wrapping_add(1);
                frame.bands = None;
            });
        }
    }
}

pub(super) async fn next_frame(
    subscription: &mut Option<watch::Receiver<Frame>>,
) -> Option<ServerMessage> {
    let Some(receiver) = subscription else {
        return std::future::pending().await;
    };
    receiver.changed().await.ok()?;
    let frame = *receiver.borrow_and_update();
    Some(ServerMessage::Spectrum {
        epoch: frame.epoch,
        sequence: frame.sequence,
        bands: frame.bands,
    })
}
