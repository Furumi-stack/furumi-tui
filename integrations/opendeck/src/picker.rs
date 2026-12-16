use std::time::{Duration, Instant};

use base64::Engine as _;
use furumi_control_protocol::{
    ClientMessage, Command, LikedRadioSeed, RADIO_COVER_SIZE, RADIO_SLOTS, RadioChoice, Role,
    Snapshot,
};
use image::RgbImage;

use crate::Surface;
use crate::model::{Binding, Deck, PendingTransfer, Screen};

pub const TAKE_TIME: Duration = Duration::from_millis(1500);
const PIN_TIME: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct Card {
    pub seed: LikedRadioSeed,
    pub cover: Option<RgbImage>,
}

#[derive(Debug, Clone, Default)]
pub struct Picker {
    pub cards: Vec<Card>,
    pub pinned: usize,
    pub loading: Option<(String, Instant)>,
}

impl Picker {
    pub fn keys(&self) -> Vec<String> {
        self.cards.iter().map(|c| c.seed.key.clone()).collect()
    }

    pub fn populate(&mut self, choices: Vec<RadioChoice>) {
        self.loading = None;
        self.cards.truncate(self.pinned);
        for choice in choices.into_iter().take(RADIO_SLOTS - self.pinned) {
            if self.cards.iter().any(|c| c.seed.key == choice.seed.key) {
                continue;
            }
            let cover = choice.cover_rgb_base64.and_then(|rgb| {
                let rgb = base64::engine::general_purpose::STANDARD.decode(rgb).ok()?;
                (rgb.len() == (RADIO_COVER_SIZE * RADIO_COVER_SIZE * 3) as usize)
                    .then(|| RgbImage::from_raw(RADIO_COVER_SIZE, RADIO_COVER_SIZE, rgb))
                    .flatten()
            });
            self.cards.push(Card {
                seed: choice.seed,
                cover,
            });
        }
    }

    fn toggle(&mut self, key: &str) {
        let Some(i) = self.cards.iter().position(|c| c.seed.key == key) else {
            return;
        };
        let card = self.cards.remove(i);
        if i < self.pinned {
            self.pinned -= 1;
            self.cards.insert(self.pinned, card);
        } else {
            self.cards.insert(self.pinned, card);
            self.pinned += 1;
        }
    }
}

pub enum Target {
    Track(String),
    Take { owner: String, local: String },
}

pub struct Hold {
    pub target: Target,
    pub since: Instant,
}

impl Hold {
    fn duration(&self) -> Duration {
        match self.target {
            Target::Track(_) => PIN_TIME,
            Target::Take { .. } => TAKE_TIME,
        }
    }

    pub fn progress(&self, now: Instant) -> f32 {
        (now.saturating_duration_since(self.since).as_secs_f32() / self.duration().as_secs_f32())
            .min(1.0)
    }
}

pub fn takeover_owner(snapshot: &Snapshot) -> Option<&str> {
    let owner = snapshot.active_device_id.as_deref()?;
    (snapshot.role == Role::Control
        && owner != snapshot.self_device_id
        && snapshot
            .devices
            .iter()
            .any(|d| d.is_self && d.id == snapshot.self_device_id && d.can_transfer && !d.active))
    .then_some(owner)
}

impl Deck {
    pub fn track_hold(&self, slot: usize) -> Option<&Hold> {
        let Screen::Picker(p) = &self.screen else {
            return None;
        };
        let card = p.cards.get(slot)?;
        self.holds
            .values()
            .find(|hold| matches!(&hold.target, Target::Track(key) if *key == card.seed.key))
    }

    pub fn capture_hold(
        &mut self,
        context: &str,
        binding: &Binding,
        snapshot: Option<&Snapshot>,
        now: Instant,
    ) {
        let target = match (&self.screen, binding, snapshot) {
            (Screen::Picker(p), Binding::Seed(key), _) => {
                let Some(card) = p.cards.iter().find(|c| &c.seed.key == key) else {
                    return;
                };
                self.notice = Some((format!("{} · {}", card.seed.title, card.seed.artist), now));
                Target::Track(key.clone())
            }
            (Screen::Player, Binding::Functions, Some(s)) => {
                let Some(owner) = takeover_owner(s) else {
                    return;
                };
                Target::Take {
                    owner: owner.to_owned(),
                    local: s.self_device_id.clone(),
                }
            }
            _ => return,
        };
        self.holds
            .insert(context.to_owned(), Hold { target, since: now });
    }
}

impl Surface {
    pub fn draw_choices(
        &mut self,
        device: &str,
        open: bool,
        now: Instant,
    ) -> Option<ClientMessage> {
        let deck = self.decks.get_mut(device)?;
        if open {
            deck.screen = Screen::Picker(Picker::default());
            deck.heart = None;
            deck.presses.clear();
            deck.holds.clear();
        }
        let Screen::Picker(p) = &mut deck.screen else {
            return None;
        };
        if !self.snapshot.as_ref()?.radio_picker_supported {
            deck.notice = Some(("Update Furumi to 0.7.0-rc1 or later".into(), now));
            return None;
        }
        let keys = p.keys();
        let command = Command::RadioChoices {
            pinned: keys[..p.pinned].to_vec(),
            previous: keys[p.pinned..].to_vec(),
        };
        deck.notice = None;
        deck.holds.clear();
        deck.presses.clear();
        let (id, message) = self.request(command);
        if let Screen::Picker(p) = &mut self.decks.get_mut(device)?.screen {
            p.loading = Some((id, now));
        }
        Some(message)
    }

    pub fn finish_draw(&mut self, id: &str, error: Option<&str>) -> bool {
        if !id.starts_with(&format!("{}-choices-", self.session_id)) {
            return false;
        }
        for deck in self.decks.values_mut() {
            if let Screen::Picker(p) = &mut deck.screen
                && p.loading.as_ref().is_some_and(|(request, _)| request == id)
            {
                p.loading = None;
                deck.notice = Some((
                    error.unwrap_or("Could not load liked tracks").into(),
                    Instant::now(),
                ));
                self.keys_dirty = true;
                return true;
            }
        }
        true // Ignore a late failure after Back or a newer draw.
    }

    pub fn hold_tick(&mut self, now: Instant) -> Vec<ClientMessage> {
        let mut due = Vec::new();
        for (device, deck) in &mut self.decks {
            if let Screen::Picker(p) = &mut deck.screen
                && p.loading.as_ref().is_some_and(|(_, since)| {
                    now.saturating_duration_since(*since) >= Duration::from_secs(15)
                })
            {
                p.loading = None;
                deck.notice = Some(("Loading liked tracks timed out".into(), now));
                self.keys_dirty = true;
            }
            due.extend(
                deck.holds
                    .keys()
                    .map(|context| (device.clone(), context.clone())),
            );
        }
        due.into_iter()
            .filter_map(|(device, context)| self.fire_hold(&device, &context, now))
            .collect()
    }

    pub fn fire_hold(
        &mut self,
        device: &str,
        context: &str,
        now: Instant,
    ) -> Option<ClientMessage> {
        let deck = self.decks.get_mut(device)?;
        let hold = deck.holds.get(context)?;
        if now.saturating_duration_since(hold.since) < hold.duration() {
            return None;
        }
        let target = deck.holds.remove(context)?.target;
        deck.presses.insert(context.to_owned(), Binding::Disabled);
        self.keys_dirty = true;
        if now.saturating_duration_since(self.snapshot_at) > Duration::from_secs(3) {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        match target {
            Target::Track(key) => {
                if let Screen::Picker(p) = &mut deck.screen
                    && p.loading.is_none()
                    && deck.radio.is_none()
                {
                    p.toggle(&key);
                }
                None
            }
            Target::Take { owner, local } => {
                if !matches!(deck.screen, Screen::Player)
                    || takeover_owner(snapshot) != Some(owner.as_str())
                    || snapshot.self_device_id != local
                {
                    return None;
                }
                let command = deck.release(
                    Binding::Command(Command::Transfer {
                        device_id: local.clone(),
                    }),
                    Some(snapshot),
                )?;
                let (id, message) = self.request(command);
                self.decks.get_mut(device)?.pending = Some(PendingTransfer {
                    request_id: id,
                    device_id: local,
                    started: now,
                });
                Some(message)
            }
        }
    }
}
