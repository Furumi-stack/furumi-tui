use furumi_control_protocol::Command;
use std::time::{Duration, Instant};

pub const REMOVE_DELAY: Duration = Duration::from_secs(3);
pub const SAVED_DISPLAY: Duration = Duration::from_millis(500);
pub const RESULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub enum Phase {
    Fading(Instant),
    Sending,
    Waiting(String, Instant),
    Confirmed(Instant),
}
#[derive(Clone)]
pub struct Heart {
    pub key: String,
    pub liked: bool,
    pub phase: Phase,
}

impl Heart {
    pub fn press(&mut self) -> Option<Command> {
        if matches!(self.phase, Phase::Fading(_)) {
            self.phase = Phase::Sending;
            Some(self.command())
        } else {
            None
        }
    }

    pub fn command(&self) -> Command {
        Command::SetLiked {
            track_key: self.key.clone(),
            liked: self.liked,
        }
    }

    pub fn due(&mut self, now: Instant) -> Option<Command> {
        if let Phase::Fading(start) = self.phase
            && now.saturating_duration_since(start) >= REMOVE_DELAY
        {
            return self.press();
        }
        None
    }

    pub fn fill(&self, now: Instant) -> f32 {
        match self.phase {
            Phase::Fading(start) => {
                1.0 - (now.saturating_duration_since(start).as_secs_f32()
                    / REMOVE_DELAY.as_secs_f32())
                .clamp(0.0, 1.0)
            }
            Phase::Confirmed(_) if self.liked => 1.0,
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn removal_waits_three_seconds_and_repeat_press_sends_once() {
        let now = Instant::now();
        let mut h = Heart {
            key: "a".into(),
            liked: false,
            phase: Phase::Fading(now),
        };
        assert!(h.due(now + Duration::from_millis(2999)).is_none());
        assert!((h.fill(now + Duration::from_millis(1500)) - 0.5).abs() < 0.001);
        assert!(h.due(now + Duration::from_secs(3)).is_some());
        assert_eq!(h.fill(now + REMOVE_DELAY), 0.0);
        assert!(h.press().is_none());
        h.phase = Phase::Fading(now);
        assert!(h.press().is_some());
        assert_eq!(h.fill(now), 0.0);
        h.phase = Phase::Waiting("request".into(), now);
        assert_eq!(h.fill(now), 0.0);
        h.phase = Phase::Confirmed(now);
        assert_eq!(h.fill(now), 0.0);
        assert!(h.press().is_none());
    }
}
