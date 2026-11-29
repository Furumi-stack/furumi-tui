use furumi_control_protocol::{LikedRadioSeed, RadioState, Snapshot};
use std::time::{Duration, Instant};

pub const PREVIEW_TIME: Duration = Duration::from_secs(2);
pub const PICK_TIMEOUT: Duration = Duration::from_secs(10);
pub const START_TIMEOUT: Duration = Duration::from_secs(240);
pub enum Phase {
    Picking {
        id: String,
        since: Instant,
    },
    Preview {
        seed: LikedRadioSeed,
        since: Instant,
    },
    Starting {
        id: String,
        since: Instant,
    },
    Failed(String),
}

pub struct Attempt {
    pub shown: bool,
    pub widget_since: Instant,
    pub phase: Phase,
    pub last_key: Option<String>,
    pub owner: Option<String>,
}

pub fn can_pick(snapshot: &Snapshot, attempt: Option<&Attempt>) -> bool {
    snapshot.liked_radio_supported
        && match snapshot.radio.state {
            RadioState::Starting => false,
            RadioState::Searching => matches!(
                attempt.map(|attempt| &attempt.phase),
                Some(Phase::Starting { id, .. }) if snapshot.radio.request_id.as_ref() == Some(id)
            ),
            _ => true,
        }
}

impl Attempt {
    pub fn request_id(&self) -> Option<&str> {
        match &self.phase {
            Phase::Picking { id, .. } | Phase::Starting { id, .. } => Some(id),
            _ => None,
        }
    }
    pub fn preview_due(&self, now: Instant) -> Option<&LikedRadioSeed> {
        match &self.phase {
            Phase::Preview { seed, since }
                if self.shown && now.saturating_duration_since(*since) >= PREVIEW_TIME =>
            {
                Some(seed)
            }
            _ => None,
        }
    }
    pub fn timed_out(&self, now: Instant) -> bool {
        let (since, limit) = match &self.phase {
            Phase::Picking { since, .. } => (*since, PICK_TIMEOUT),
            Phase::Starting { since, .. } => (*since, START_TIMEOUT),
            _ => return false,
        };
        now.saturating_duration_since(since) >= limit
    }

    pub fn message(&self, now: Instant) -> (String, Option<f32>) {
        match &self.phase {
            Phase::Picking { .. } => ("Choosing track…".into(), None),
            Phase::Preview { seed, since } => {
                let elapsed = if self.shown {
                    now.saturating_duration_since(*since)
                } else {
                    Duration::ZERO
                };
                let remaining =
                    PREVIEW_TIME.saturating_sub(elapsed).as_secs_f32() / PREVIEW_TIME.as_secs_f32();
                let text = match (seed.title.trim(), seed.artist.trim()) {
                    ("", "") => "Unknown track".into(),
                    ("", artist) => artist.to_owned(),
                    (title, "") => title.to_owned(),
                    (title, artist) => format!("{title} · {artist}"),
                };
                (text, Some(remaining))
            }
            Phase::Starting { .. } => ("Starting radio…".into(), None),
            Phase::Failed(error) => (error.clone(), None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_waits_exactly_two_seconds_and_countdown_keeps_left_anchor() {
        let now = Instant::now();
        let a = Attempt {
            shown: true,
            widget_since: now,
            phase: Phase::Preview {
                seed: LikedRadioSeed {
                    key: "a".into(),
                    title: "Title".into(),
                    artist: "Artist".into(),
                },
                since: now,
            },
            last_key: Some("a".into()),
            owner: Some("self".into()),
        };
        assert!(a.preview_due(now + Duration::from_millis(1999)).is_none());
        assert_eq!(a.preview_due(now + PREVIEW_TIME).unwrap().key, "a");
        assert_eq!(a.message(now).1, Some(1.0));
        assert_eq!(a.message(now + Duration::from_secs(1)).1, Some(0.5));
        assert_eq!(a.message(now + PREVIEW_TIME).1, Some(0.0));
        let mut a = a;
        if let Phase::Preview { seed, .. } = &mut a.phase {
            seed.artist.clear();
        }
        assert_eq!(a.message(now).0, "Title");
        if let Phase::Preview { seed, .. } = &mut a.phase {
            seed.artist = "Artist".into();
            seed.title.clear();
        }
        assert_eq!(a.message(now).0, "Artist");
    }
}
