//! One navigation state per physical deck. A press captures the visible target,
//! so device arrivals/reordering between keyDown and keyUp cannot redirect it.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use furumi_control_protocol::{Command, Device, RadioState, RemoteCommandState, Role, Snapshot};

pub const DEVICES_PER_PAGE: usize = 6;
const REMOTE_FALLBACK: Duration = Duration::from_secs(45);

pub fn conflicts_with_remote_playback(command: &Command) -> bool {
    !matches!(
        command,
        Command::Transfer { .. }
            | Command::Artwork { .. }
            | Command::SetLiked { .. }
            | Command::PickLikedRadioSeed { .. }
            | Command::RadioChoices { .. }
    )
}

#[derive(Clone, Debug)]
struct RemoteLatch {
    request_id: Option<String>,
    baseline: u64,
    observed: Option<u64>,
    started: Instant,
}

/// One canonical instance belongs to Surface; each deck receives a clone for
/// rendering/routing. This also blocks a second physical deck between snapshots.
#[derive(Clone, Debug, Default)]
pub struct RemoteGate {
    initialized: bool,
    owner: Option<String>,
    last_id: Option<u64>,
    latch: Option<RemoteLatch>,
    abandoned: Option<u64>,
}

impl RemoteGate {
    pub fn waiting(&self, snapshot: Option<&Snapshot>) -> bool {
        snapshot.is_some_and(|s| s.role == Role::Control && s.active_device_id == self.owner)
            && self.latch.is_some()
    }

    pub fn started(&self) -> Option<Instant> {
        self.latch.as_ref().map(|latch| latch.started)
    }

    /// Legacy local servers advertise no acknowledgement capability. Preserve
    /// their existing command behaviour rather than wait for an absent field.
    pub fn begin(&mut self, snapshot: &Snapshot, request_id: String, now: Instant) {
        if snapshot.role != Role::Control {
            return;
        }
        let Some(status) = &snapshot.remote_command else {
            return;
        };
        self.owner = snapshot.active_device_id.clone();
        self.initialized = true;
        self.latch = Some(RemoteLatch {
            request_id: Some(request_id),
            baseline: status.id,
            observed: None,
            started: now,
        });
    }

    pub fn reject(&mut self, id: &str) -> bool {
        if self
            .latch
            .as_ref()
            .is_some_and(|latch| latch.request_id.as_deref() == Some(id))
        {
            if let Some(mut latch) = self.latch.take() {
                if let Some(observed) = latch.observed {
                    // Another input may have reached the TUI first. Rejecting
                    // this local request does not cancel an authoritative
                    // pending command already seen in a snapshot.
                    latch.request_id = None;
                    latch.baseline = observed;
                    self.latch = Some(latch);
                } else {
                    self.abandoned = Some(latch.baseline);
                }
            }
            return true;
        }
        false
    }

    pub fn observe(&mut self, snapshot: &Snapshot, now: Instant) -> Option<String> {
        if snapshot.role != Role::Control {
            *self = Self::default();
            return None;
        }
        if self.initialized && snapshot.active_device_id != self.owner {
            *self = Self {
                initialized: true,
                owner: snapshot.active_device_id.clone(),
                last_id: snapshot.remote_command.as_ref().map(|status| status.id),
                abandoned: snapshot.remote_command.as_ref().map(|status| status.id),
                ..Self::default()
            };
            return None;
        }
        self.initialized = true;
        self.owner = snapshot.active_device_id.clone();
        let Some(status) = &snapshot.remote_command else {
            self.latch = None;
            self.last_id = None;
            self.abandoned = None;
            return None;
        };
        let mut error = None;
        if let Some(latch) = &mut self.latch {
            let newer = latch
                .observed
                .map_or(status.id > latch.baseline, |id| status.id >= id);
            if newer {
                match status.state {
                    RemoteCommandState::Pending => latch.observed = Some(status.id),
                    RemoteCommandState::Confirmed => {
                        self.latch = None;
                        self.abandoned = Some(status.id);
                    }
                    RemoteCommandState::Failed => {
                        self.latch = None;
                        self.abandoned = Some(status.id);
                        error = Some(remote_error(status.error.as_deref()));
                    }
                    // An idle snapshot may have been queued before dispatch.
                    RemoteCommandState::Idle => {}
                }
            }
        } else if status.state == RemoteCommandState::Pending
            && self.abandoned.is_none_or(|id| status.id > id)
            && self.last_id.is_none_or(|id| status.id >= id)
        {
            self.latch = Some(RemoteLatch {
                request_id: None,
                baseline: status.id,
                observed: Some(status.id),
                started: now,
            });
        } else if status.state == RemoteCommandState::Failed
            && self.last_id.is_some_and(|id| status.id > id)
        {
            error = Some(remote_error(status.error.as_deref()));
        }
        self.last_id = Some(self.last_id.map_or(status.id, |id| id.max(status.id)));
        if self.latch.is_none()
            && matches!(
                status.state,
                RemoteCommandState::Confirmed | RemoteCommandState::Failed
            )
        {
            self.abandoned = Some(self.abandoned.map_or(status.id, |id| id.max(status.id)));
        }
        error.or_else(|| self.expire(now))
    }

    pub fn expire(&mut self, now: Instant) -> Option<String> {
        if self
            .latch
            .as_ref()
            .is_some_and(|latch| now.saturating_duration_since(latch.started) >= REMOTE_FALLBACK)
        {
            if let Some(latch) = self.latch.take() {
                self.abandoned = Some(latch.observed.unwrap_or(latch.baseline));
            }
            return Some("Remote command timed out".into());
        }
        None
    }
}

fn remote_error(error: Option<&str>) -> String {
    let value = error
        .and_then(|value| value.lines().next())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("Remote command failed");
    let mut short: String = value.chars().take(72).collect();
    if value.chars().count() > 72 {
        short.push('…');
    }
    short
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    OpenPicker,
    Reroll,
    Seed(String),
    LikedRadio,
    Heart { key: String, liked: bool },
    Command(Command),
    Functions,
    Devices,
    NextPage,
    Back,
    Disabled,
}

#[derive(Clone, Debug)]
pub enum Screen {
    Picker(crate::picker::Picker),
    Player,
    Functions,
    Devices {
        page: usize,
        targets: Vec<Device>,
        name_since: [Instant; DEVICES_PER_PAGE],
    },
}

#[derive(Clone, Debug)]
pub struct PendingTransfer {
    pub request_id: String,
    pub device_id: String,
    pub started: Instant,
}

pub struct PendingRadio {
    pub request_id: String,
    pub baseline: u64,
    pub started: Instant,
}

pub struct Deck {
    pub liked_radio: Option<crate::liked_radio::Attempt>,
    pub heart: Option<crate::heart::Heart>,
    pub screen: Screen,
    pub holds: BTreeMap<String, crate::picker::Hold>,
    pub presses: BTreeMap<String, Binding>,
    pub pending: Option<PendingTransfer>,
    pub radio: Option<PendingRadio>,
    pub notice: Option<(String, Instant)>,
    pub remote: RemoteGate,
    pub artwork_loading: Option<Instant>,
    pub preferences: crate::settings::Preferences,
}

impl Default for Deck {
    fn default() -> Self {
        Self {
            liked_radio: None,
            heart: None,
            screen: Screen::Player,
            presses: BTreeMap::new(),
            holds: BTreeMap::new(),
            pending: None,
            radio: None,
            notice: None,
            remote: RemoteGate::default(),
            artwork_loading: None,
            preferences: crate::settings::Preferences::default(),
        }
    }
}

impl Deck {
    pub fn targets(snapshot: &Snapshot) -> Vec<Device> {
        let mut devices: Vec<_> = snapshot
            .devices
            .iter()
            .filter(|d| d.online || d.is_self)
            .cloned()
            .collect();
        devices.sort_by(|a, b| {
            b.is_self
                .cmp(&a.is_self)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        devices
    }

    pub fn binding(&self, slot: usize, snapshot: Option<&Snapshot>) -> Binding {
        if self.pending.is_some() {
            return Binding::Disabled;
        }
        let binding = match &self.screen {
            Screen::Player => match slot {
                0 => Binding::Functions,
                1 => Binding::Command(Command::Previous),
                2 => Binding::Command(Command::PlayPause),
                3 => Binding::Command(Command::Next),
                4 => Binding::Command(Command::CycleRepeat),
                5 => Binding::Command(Command::ToggleShuffle),
                6 => Binding::Command(Command::Seek { seconds: -10 }),
                7 => Binding::Command(Command::Seek { seconds: 30 }),
                _ => Binding::Disabled,
            },
            Screen::Picker(p) => match slot {
                7 => Binding::Back,
                _ if self.radio.is_some()
                    || p.loading.is_some()
                    || !snapshot.is_some_and(|s| s.radio_picker_supported) =>
                {
                    Binding::Disabled
                }
                0..=3 => p
                    .cards
                    .get(slot)
                    .map_or(Binding::Disabled, |c| Binding::Seed(c.seed.key.clone())),
                4 if p.pinned < furumi_control_protocol::RADIO_SLOTS => Binding::Reroll,
                5 if p.pinned > 0 => Binding::Command(Command::StartRadioMix {
                    seed_keys: p.cards[..p.pinned]
                        .iter()
                        .map(|c| c.seed.key.clone())
                        .collect(),
                }),
                _ => Binding::Disabled,
            },
            Screen::Functions => match slot {
                3 if snapshot
                    .is_some_and(|s| s.radio_picker_supported || !s.liked_radio_supported)
                    && self.radio.is_none()
                    && self.heart.as_ref().is_none_or(|h| {
                        !matches!(
                            h.phase,
                            crate::heart::Phase::Waiting(..) | crate::heart::Phase::Sending
                        )
                    }) =>
                {
                    Binding::OpenPicker
                }
                0 => snapshot
                    .and_then(|s| s.track.as_ref())
                    .and_then(|t| {
                        t.liked.map(|liked| Binding::Heart {
                            key: t.key.clone(),
                            liked,
                        })
                    })
                    .unwrap_or(Binding::Disabled),
                2 if self.radio.is_none()
                    && self.liked_radio.as_ref().is_none_or(|a| {
                        matches!(a.phase, crate::liked_radio::Phase::Failed(_))
                    })
                    && self.heart.as_ref().is_none_or(|h| {
                        !matches!(
                            h.phase,
                            crate::heart::Phase::Waiting(..) | crate::heart::Phase::Sending
                        )
                    }) =>
                {
                    Binding::Command(Command::StartRadio)
                }
                3 if snapshot.is_some_and(|s| {
                    crate::liked_radio::can_pick(s, self.liked_radio.as_ref())
                }) && self.radio.is_none()
                    && self.heart.as_ref().is_none_or(|h| {
                        !matches!(
                            h.phase,
                            crate::heart::Phase::Waiting(..) | crate::heart::Phase::Sending
                        )
                    }) =>
                {
                    Binding::LikedRadio
                }
                1 => Binding::Devices,
                7 => Binding::Back,
                _ => Binding::Disabled,
            },
            Screen::Devices { page, targets, .. } => match slot {
                7 => Binding::Back,
                6 if targets.len() > DEVICES_PER_PAGE => Binding::NextPage,
                0..=5 => targets
                    .get(page * DEVICES_PER_PAGE + slot)
                    .filter(|d| d.can_transfer && !d.active)
                    .map_or(Binding::Disabled, |d| {
                        Binding::Command(Command::Transfer {
                            device_id: d.id.clone(),
                        })
                    }),
                _ => Binding::Disabled,
            },
        };
        if snapshot.is_none() && matches!(&binding, Binding::Command(_)) {
            return Binding::Disabled;
        }
        if self.remote.waiting(snapshot)
            && matches!(&binding,Binding::Command(command) if conflicts_with_remote_playback(command))
        {
            Binding::Disabled
        } else {
            binding
        }
    }

    pub fn release(&mut self, binding: Binding, snapshot: Option<&Snapshot>) -> Option<Command> {
        // Recheck liveness and capability; the captured ID is never replaced by
        // the device that happens to occupy that cell in a newer snapshot.
        let Some(snapshot) = snapshot else {
            match binding {
                Binding::Functions => self.screen = Screen::Functions,
                Binding::Devices => {
                    self.screen = Screen::Devices {
                        page: 0,
                        targets: Vec::new(),
                        name_since: [Instant::now(); DEVICES_PER_PAGE],
                    }
                }
                Binding::Back => {
                    self.screen =
                        if matches!(self.screen, Screen::Devices { .. } | Screen::Picker(_)) {
                            Screen::Functions
                        } else {
                            Screen::Player
                        }
                }
                _ => {}
            }
            return None;
        };
        if self.remote.waiting(Some(snapshot))
            && matches!(&binding,Binding::Command(command) if conflicts_with_remote_playback(command))
        {
            return None;
        }
        if self.pending.is_some() {
            return None;
        }
        if self.radio.is_some() && binding == Binding::Command(Command::StartRadio) {
            return None;
        }
        if binding != Binding::Disabled {
            self.notice = None;
        }
        if !matches!(binding, Binding::Heart { .. } | Binding::Disabled) {
            self.heart = None;
        }
        match binding {
            Binding::OpenPicker | Binding::Reroll | Binding::Seed(_) | Binding::LikedRadio => None,
            Binding::Heart { key, liked } => {
                if !matches!(self.screen, Screen::Functions)
                    || snapshot
                        .track
                        .as_ref()
                        .is_none_or(|t| t.key != key || t.liked != Some(liked))
                {
                    return None;
                }
                if let Some(heart) = &mut self.heart {
                    return heart.press();
                }
                let heart = crate::heart::Heart {
                    key,
                    liked: !liked,
                    phase: if liked {
                        crate::heart::Phase::Fading(Instant::now())
                    } else {
                        crate::heart::Phase::Sending
                    },
                };
                let command = (!liked).then(|| heart.command());
                self.heart = Some(heart);
                command
            }
            Binding::Functions => {
                self.screen = Screen::Functions;
                None
            }
            Binding::Devices => {
                self.screen = Screen::Devices {
                    page: 0,
                    targets: Self::targets(snapshot),
                    name_since: [Instant::now(); DEVICES_PER_PAGE],
                };
                None
            }
            Binding::NextPage => {
                if let Screen::Devices {
                    page,
                    targets,
                    name_since,
                } = &mut self.screen
                {
                    *targets = Self::targets(snapshot);
                    *page = (*page + 1) % targets.len().div_ceil(DEVICES_PER_PAGE).max(1);
                    name_since.fill(Instant::now());
                }
                None
            }
            Binding::Back => {
                self.screen = if matches!(self.screen, Screen::Devices { .. } | Screen::Picker(_)) {
                    Screen::Functions
                } else {
                    Screen::Player
                };
                None
            }
            Binding::Command(Command::Transfer { device_id }) => {
                if snapshot.devices.iter().any(|d| {
                    d.id == device_id && (d.online || d.is_self) && d.can_transfer && !d.active
                }) {
                    Some(Command::Transfer { device_id })
                } else {
                    self.notice = Some(("Device unavailable".into(), Instant::now()));
                    None
                }
            }
            Binding::Command(command) => Some(command),
            Binding::Disabled => None,
        }
    }

    pub fn update(&mut self, snapshot: &Snapshot) {
        if let Some(pending) = &self.pending {
            // Accepted only means local dispatch; do not show confirmed remote
            // playback before the deadline or invent an acknowledgement.
            if pending.started.elapsed() > Duration::from_secs(10) {
                self.pending = None;
                self.notice = Some(("Transfer not confirmed".into(), Instant::now()));
            } else if snapshot.active_device_id.as_deref() == Some(&pending.device_id) {
                self.screen = Screen::Player;
                // Ownership snapshot is useful feedback, but not an audio ACK.
                self.pending = None;
            }
        }
        if let Some(radio) = &self.radio {
            let matches_request =
                if snapshot.liked_radio_supported || snapshot.radio.request_id.is_some() {
                    snapshot.radio.request_id.as_deref() == Some(radio.request_id.as_str())
                } else {
                    snapshot.radio.id > radio.baseline
                };
            if matches_request && snapshot.radio.state == RadioState::Playing {
                self.screen = Screen::Player;
                self.radio = None;
            } else if matches_request && snapshot.radio.state == RadioState::Failed {
                self.notice = Some((
                    snapshot
                        .radio
                        .error
                        .clone()
                        .unwrap_or_else(|| "Radio failed".into()),
                    Instant::now(),
                ));
                self.radio = None;
            } else if radio.started.elapsed() > Duration::from_secs(240) {
                self.notice = Some(("Radio timed out".into(), Instant::now()));
                self.radio = None;
            }
        }
        if self.presses.is_empty()
            && let Screen::Devices {
                page,
                targets,
                name_since,
            } = &mut self.screen
        {
            let next = Self::targets(snapshot);
            let next_page = (*page).min(next.len().saturating_sub(1) / DEVICES_PER_PAGE);
            let now = Instant::now();
            for (slot, since) in name_since.iter_mut().enumerate() {
                let old = targets.get(*page * DEVICES_PER_PAGE + slot);
                let new = next.get(next_page * DEVICES_PER_PAGE + slot);
                if old.map(|d| (&d.id, &d.name)) != new.map(|d| (&d.id, &d.name)) {
                    *since = now;
                }
            }
            *targets = next;
            *page = next_page;
        }
        if self.notice.as_ref().is_some_and(|(message, at)| {
            at.elapsed()
                > Duration::from_secs((message.chars().count() as u64 / 2 + 5).clamp(6, 45))
        }) {
            self.notice = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::fixture;
    use furumi_control_protocol::RemoteCommand;

    fn controlled() -> Snapshot {
        let mut snapshot = fixture();
        snapshot.role = Role::Control;
        snapshot.active_device_id = Some("laptop".into());
        snapshot.remote_command = Some(RemoteCommand::default());
        snapshot
    }

    #[test]
    fn remote_latch_ignores_idle_and_old_confirmation_until_new_command_finishes() {
        let now = Instant::now();
        let mut snapshot = controlled();
        snapshot.remote_command.as_mut().unwrap().id = 4;
        let mut gate = RemoteGate::default();
        gate.observe(&snapshot, now);
        gate.begin(&snapshot, "request-5".into(), now);
        assert!(gate.waiting(Some(&snapshot)));
        gate.observe(&snapshot, now);
        assert!(gate.waiting(Some(&snapshot)));
        snapshot.remote_command.as_mut().unwrap().state = RemoteCommandState::Confirmed;
        gate.observe(&snapshot, now);
        assert!(gate.waiting(Some(&snapshot)));
        snapshot.remote_command = Some(RemoteCommand {
            id: 5,
            state: RemoteCommandState::Pending,
            error: None,
        });
        gate.observe(&snapshot, now);
        assert!(gate.waiting(Some(&snapshot)));
        snapshot.remote_command = Some(RemoteCommand {
            id: 4,
            state: RemoteCommandState::Idle,
            error: None,
        });
        gate.observe(&snapshot, now);
        assert!(gate.waiting(Some(&snapshot)));
        snapshot.remote_command = Some(RemoteCommand {
            id: 5,
            state: RemoteCommandState::Confirmed,
            error: None,
        });
        gate.observe(&snapshot, now);
        assert!(!gate.waiting(Some(&snapshot)));
        snapshot.remote_command.as_mut().unwrap().state = RemoteCommandState::Pending;
        gate.observe(&snapshot, now);
        assert!(
            !gate.waiting(Some(&snapshot)),
            "stale pending cannot restart a completed command"
        );
    }

    #[test]
    fn authoritative_pending_blocks_keyboard_and_radio_conflicts_but_not_navigation_or_transfer() {
        let now = Instant::now();
        let mut snapshot = controlled();
        snapshot.remote_command = Some(RemoteCommand {
            id: 8,
            state: RemoteCommandState::Pending,
            error: None,
        });
        let mut deck = Deck::default();
        deck.remote.observe(&snapshot, now);
        for slot in 1..8 {
            assert_eq!(deck.binding(slot, Some(&snapshot)), Binding::Disabled);
        }
        assert_eq!(deck.binding(0, Some(&snapshot)), Binding::Functions);
        // A command captured before the authoritative snapshot is rechecked.
        assert!(
            deck.release(Binding::Command(Command::Next), Some(&snapshot))
                .is_none()
        );
        deck.release(Binding::Functions, Some(&snapshot));
        assert_eq!(deck.binding(2, Some(&snapshot)), Binding::Disabled);
        assert_eq!(deck.binding(1, Some(&snapshot)), Binding::Devices);
        deck.release(Binding::Devices, Some(&snapshot));
        assert!(matches!(
            deck.binding(1, Some(&snapshot)),
            Binding::Command(Command::Transfer { .. })
        ));
    }

    #[test]
    fn remote_failure_reject_owner_change_and_legacy_servers_release_local_wait() {
        let now = Instant::now();
        let mut snapshot = controlled();
        let mut gate = RemoteGate::default();
        gate.begin(&snapshot, "rejected".into(), now);
        assert!(gate.reject("rejected"));
        assert!(!gate.waiting(Some(&snapshot)));
        gate.begin(&snapshot, "failed".into(), now);
        snapshot.remote_command = Some(RemoteCommand {
            id: 1,
            state: RemoteCommandState::Failed,
            error: Some("Output unavailable".into()),
        });
        assert_eq!(
            gate.observe(&snapshot, now),
            Some("Output unavailable".into())
        );
        assert!(!gate.waiting(Some(&snapshot)));
        gate.begin(&snapshot, "changed-owner".into(), now);
        snapshot.active_device_id = Some("studio".into());
        gate.observe(&snapshot, now);
        assert!(!gate.waiting(Some(&snapshot)));
        snapshot.remote_command = None;
        gate.begin(&snapshot, "legacy".into(), now);
        assert!(!gate.waiting(Some(&snapshot)));
        snapshot.remote_command = Some(RemoteCommand {
            id: 2,
            state: RemoteCommandState::Pending,
            error: None,
        });
        snapshot.role = Role::Jam;
        gate.observe(&snapshot, now);
        assert!(!gate.waiting(Some(&snapshot)));
    }

    #[test]
    fn remote_timeout_is_bounded_and_same_pending_snapshot_cannot_relock() {
        let now = Instant::now();
        let mut snapshot = controlled();
        let mut gate = RemoteGate::default();
        gate.begin(&snapshot, "slow".into(), now);
        snapshot.remote_command = Some(RemoteCommand {
            id: 1,
            state: RemoteCommandState::Pending,
            error: None,
        });
        gate.observe(&snapshot, now);
        assert_eq!(
            gate.expire(now + REMOTE_FALLBACK),
            Some("Remote command timed out".into())
        );
        assert!(!gate.waiting(Some(&snapshot)));
        gate.observe(&snapshot, now + REMOTE_FALLBACK);
        assert!(!gate.waiting(Some(&snapshot)));
        snapshot.remote_command.as_mut().unwrap().id = 2;
        gate.observe(&snapshot, now + REMOTE_FALLBACK);
        assert!(gate.waiting(Some(&snapshot)));
    }

    #[test]
    fn rejecting_our_racing_request_preserves_another_authoritative_pending_command() {
        let now = Instant::now();
        let mut snapshot = controlled();
        let mut gate = RemoteGate::default();
        gate.begin(&snapshot, "ours".into(), now);
        snapshot.remote_command = Some(RemoteCommand {
            id: 1,
            state: RemoteCommandState::Pending,
            error: None,
        });
        gate.observe(&snapshot, now);
        gate.reject("ours");
        assert!(gate.waiting(Some(&snapshot)));
        snapshot.remote_command.as_mut().unwrap().state = RemoteCommandState::Confirmed;
        gate.observe(&snapshot, now);
        assert!(!gate.waiting(Some(&snapshot)));
    }

    #[test]
    fn press_keeps_identity_when_devices_reorder_or_disappear() {
        let mut snapshot = fixture();
        let mut deck = Deck::default();
        deck.release(Binding::Devices, Some(&snapshot));
        let binding = deck.binding(1, Some(&snapshot));
        let Binding::Command(Command::Transfer { device_id }) = &binding else {
            panic!("target")
        };
        snapshot.devices.retain(|d| &d.id != device_id);
        assert_eq!(deck.release(binding, Some(&snapshot)), None);
    }

    #[test]
    fn navigation_does_not_reuse_release_as_new_screen_command() {
        let snapshot = fixture();
        let mut deck = Deck::default();
        let press = deck.binding(0, Some(&snapshot));
        assert_eq!(deck.release(press, Some(&snapshot)), None);
        assert!(matches!(deck.screen, Screen::Functions));
        let press = deck.binding(1, Some(&snapshot));
        assert_eq!(deck.release(press, Some(&snapshot)), None);
        assert!(matches!(deck.screen, Screen::Devices { .. }));
        assert_eq!(deck.binding(7, Some(&snapshot)), Binding::Back);
    }

    #[test]
    fn a_renamed_device_restarts_only_its_own_marquee() {
        let mut s = fixture();
        let mut deck = Deck::default();
        deck.release(Binding::Devices, Some(&s));
        let earlier = Instant::now() - Duration::from_secs(4);
        let Screen::Devices { name_since, .. } = &mut deck.screen else {
            unreachable!()
        };
        name_since.fill(earlier);
        s.position_secs += 1.0;
        s.devices[0].active = false;
        deck.update(&s);
        let Screen::Devices { name_since, .. } = &deck.screen else {
            unreachable!()
        };
        assert_eq!(name_since, &[earlier; DEVICES_PER_PAGE]);
        s.devices[0].name = "New local name".into();
        deck.update(&s);
        let Screen::Devices { name_since, .. } = &deck.screen else {
            unreachable!()
        };
        assert!(name_since[0] > earlier);
        assert!(name_since[1..].iter().all(|since| *since == earlier));
    }

    #[test]
    fn pagination_wraps_and_devices_are_independent() {
        let mut snapshot = fixture();
        for n in 0..9 {
            let mut d = snapshot.devices[1].clone();
            d.id = format!("extra-{n}");
            d.name = d.id.clone();
            snapshot.devices.push(d);
        }
        let mut a = Deck::default();
        let b = Deck::default();
        a.release(Binding::Devices, Some(&snapshot));
        a.release(Binding::NextPage, Some(&snapshot));
        assert!(matches!(a.screen, Screen::Devices { page: 1, .. }));
        assert!(matches!(b.screen, Screen::Player));
        assert_eq!(a.binding(7, Some(&snapshot)), Binding::Back);
        a.release(Binding::NextPage, Some(&snapshot));
        a.release(Binding::NextPage, Some(&snapshot));
        assert!(matches!(a.screen, Screen::Devices { page: 0, .. }));
    }

    #[test]
    fn old_radio_servers_without_request_ids_keep_generation_fallback() {
        let mut snapshot = fixture();
        snapshot.liked_radio_supported = false;
        snapshot.radio.request_id = None;
        snapshot.radio.id = 2;
        snapshot.radio.state = RadioState::Playing;
        let mut deck = Deck {
            screen: Screen::Functions,
            radio: Some(PendingRadio {
                request_id: "legacy".into(),
                baseline: 1,
                started: Instant::now(),
            }),
            ..Default::default()
        };
        deck.update(&snapshot);
        assert!(matches!(deck.screen, Screen::Player));
        assert!(deck.radio.is_none());
    }

    #[test]
    fn radio_waits_for_new_operation_and_actual_playback() {
        let mut snapshot = fixture();
        snapshot.radio.id = 10;
        snapshot.radio.state = RadioState::Playing;
        let mut deck = Deck {
            screen: Screen::Functions,
            radio: Some(PendingRadio {
                request_id: "radio-11".into(),
                baseline: 10,
                started: Instant::now(),
            }),
            ..Deck::default()
        };
        deck.update(&snapshot);
        assert!(deck.radio.is_some());
        snapshot.radio.id = 11;
        snapshot.radio.request_id = Some("another-deck".into());
        deck.update(&snapshot);
        assert!(deck.radio.is_some());
        snapshot.radio.request_id = Some("radio-11".into());
        snapshot.radio.state = RadioState::Searching;
        deck.update(&snapshot);
        assert!(deck.radio.is_some());
        snapshot.radio.state = RadioState::Starting;
        deck.update(&snapshot);
        assert!(deck.radio.is_some());
        snapshot.radio.state = RadioState::Playing;
        snapshot.paused = true;
        deck.update(&snapshot);
        // Started is an explicit acknowledged state. A pause before the next
        // snapshot must not leave an already-started radio spinning forever.
        assert!(deck.radio.is_none());
        assert!(matches!(deck.screen, Screen::Player));
    }

    #[test]
    fn device_back_returns_to_functions_and_new_main_layout_routes_repeat_shuffle() {
        let snapshot = fixture();
        let mut deck = Deck::default();
        assert_eq!(
            deck.binding(4, Some(&snapshot)),
            Binding::Command(Command::CycleRepeat)
        );
        assert_eq!(
            deck.binding(5, Some(&snapshot)),
            Binding::Command(Command::ToggleShuffle)
        );
        deck.release(Binding::Functions, Some(&snapshot));
        assert_eq!(
            deck.binding(2, Some(&snapshot)),
            Binding::Command(Command::StartRadio)
        );
        deck.release(Binding::Devices, Some(&snapshot));
        deck.release(Binding::Back, Some(&snapshot));
        assert!(matches!(deck.screen, Screen::Functions));
    }
}
