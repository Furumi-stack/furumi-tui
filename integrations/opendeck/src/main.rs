#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod artwork;
mod canvas;
mod client;
mod heart;
mod host;
mod icons;
mod liked_radio;
mod model;
mod picker;
mod preview;
mod profile_upgrade;
mod render;
mod settings;
mod spectrum;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use furumi_control_protocol::{
    API_VERSION, ClientMessage, Command, MAX_MESSAGE_BYTES, ServerMessage, Snapshot,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

use model::{Deck, PendingRadio, PendingTransfer, RemoteGate, conflicts_with_remote_playback};

struct Surface {
    instances: host::Instances,
    decks: BTreeMap<String, Deck>,
    snapshot: Option<Snapshot>,
    snapshot_at: Instant,
    track_at: Instant,
    artwork: artwork::Artwork,
    last_art_position: Option<artwork::ArtPosition>,
    sent: BTreeMap<String, Vec<u8>>,
    sequence: u64,
    session_id: String,
    remote: RemoteGate,
    preferences: settings::Preferences,
    settings: settings::Store,
    host_outbox: Vec<Value>,
    spectrum: spectrum::History,
    spectrum_subscribed: bool,
    keys_dirty: bool,
}

impl Surface {
    fn new() -> Self {
        Self {
            instances: BTreeMap::new(),
            decks: BTreeMap::new(),
            snapshot: None,
            snapshot_at: Instant::now(),
            track_at: Instant::now(),
            artwork: artwork::Artwork::default(),
            last_art_position: None,
            sent: BTreeMap::new(),
            sequence: 0,
            session_id: format!(
                "deck-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            ),
            remote: RemoteGate::default(),
            preferences: settings::Preferences::default(),
            settings: settings::Store::default(),
            host_outbox: Vec::new(),
            spectrum: spectrum::History::default(),
            spectrum_subscribed: false,
            keys_dirty: true,
        }
    }
    fn request(&mut self, command: Command) -> (String, ClientMessage) {
        self.sequence += 1;
        let kind = if matches!(command, Command::Artwork { .. }) {
            "art"
        } else if matches!(command, Command::RadioChoices { .. }) {
            "choices"
        } else if matches!(
            command,
            Command::PickLikedRadioSeed { .. } | Command::StartLikedRadio { .. }
        ) {
            "likedradio"
        } else if matches!(command, Command::SetLiked { .. }) {
            "like"
        } else {
            "command"
        };
        let id = format!("{}-{kind}-{}", self.session_id, self.sequence);
        (id.clone(), ClientMessage::Command { id, command })
    }
    fn disconnect(&mut self) {
        let was_connected = self.snapshot.take().is_some();
        self.artwork = artwork::Artwork::default();
        self.remote = RemoteGate::default();
        self.spectrum = spectrum::History::default();
        self.spectrum_subscribed = false;
        self.keys_dirty = true;
        for deck in self.decks.values_mut() {
            deck.presses.clear();
            deck.holds.clear();
            deck.heart = None;
            deck.liked_radio = None;
            deck.pending = None;
            deck.radio = None;
            deck.remote = RemoteGate::default();
            deck.artwork_loading = None;
            if was_connected {
                deck.screen = model::Screen::Player;
            }
        }
    }

    fn artwork_request(&mut self, now: Instant) -> Option<ClientMessage> {
        let previous_loading = self.artwork.loading();
        self.artwork.expire(now);
        let online = self.snapshot.is_some()
            && now.saturating_duration_since(self.snapshot_at) <= Duration::from_secs(3);
        let visible = online
            && self.instances.values().any(|instance| {
                (instance.slot == Some(0)
                    || (self.preferences.album_art_2x2
                        && instance.slot.is_some_and(artwork::mosaic_slot)))
                    && self
                        .decks
                        .get(&instance.device)
                        .is_some_and(|deck| matches!(deck.screen, model::Screen::Player))
            });
        let command = self.artwork.needed(visible).map(|artwork_id| {
            let (id, command) = self.request(Command::Artwork {
                artwork_id: artwork_id.clone(),
                federation: true,
            });
            self.artwork.begin(id, artwork_id, now);
            command
        });
        let loading = self.artwork.loading();
        if previous_loading != loading {
            self.keys_dirty = true;
        }
        for deck in self.decks.values_mut() {
            deck.artwork_loading = loading;
        }
        command
    }

    fn artwork_request_id(&self, id: &str) -> bool {
        id.starts_with(&format!("{}-art-", self.session_id))
    }

    fn finish_heart(&mut self, id: &str, accepted: bool, error: Option<&str>) -> bool {
        if !id.starts_with(&format!("{}-like-", self.session_id)) {
            return false;
        }
        for deck in self.decks.values_mut() {
            let Some(heart) = &mut deck.heart else {
                continue;
            };
            if !matches!(&heart.phase, heart::Phase::Waiting(request, _) if request == id) {
                continue;
            }
            let now = Instant::now();
            if accepted {
                heart.phase = heart::Phase::Confirmed(now);
            } else {
                deck.heart = None;
                deck.notice = Some((error.unwrap_or("Could not update like").to_owned(), now));
            }
            self.keys_dirty = true;
        }
        true
    }

    fn host_event(&mut self, event: host::Event) -> Option<ClientMessage> {
        self.keys_dirty = true;
        match event.event.as_str() {
            "didReceiveGlobalSettings" => {
                if let Some(value) = self.settings.receive(&event.payload["settings"]) {
                    self.write_settings(value);
                }
                self.apply_preferences();
                None
            }
            "sendToPlugin"
                if matches!(event.action.as_str(), host::CELL | host::INFOBAR)
                    && event.payload["event"] == "preferencesPatch" =>
            {
                if let Some(value) = self.settings.patch(&event.payload["patch"]) {
                    self.write_settings(value);
                    self.apply_preferences();
                }
                None
            }
            "propertyInspectorDidAppear" => {
                if let Some(settings) = self.settings.raw_value() {
                    self.host_outbox.push(serde_json::json!({"event":"sendToPropertyInspector","context":event.context,"payload":{"event":"preferencesState","settings":settings}}));
                }
                None
            }
            "willAppear" => {
                if let Some(instance) = event.instance() {
                    self.decks
                        .entry(instance.device.clone())
                        .or_default()
                        .remote = self.remote.clone();
                    self.decks.get_mut(&instance.device).unwrap().preferences = self.preferences;
                    self.sent.remove(&instance.context);
                    self.instances.insert(instance.context.clone(), instance);
                }
                None
            }
            "willDisappear" => {
                if let Some(instance) = self.instances.remove(&event.context) {
                    if let Some(deck) = self.decks.get_mut(&instance.device) {
                        if instance.slot == Some(3) || instance.slot.is_none() {
                            deck.liked_radio = None;
                        }
                        deck.presses.remove(&event.context);
                        deck.holds.remove(&event.context);
                        if instance.slot == Some(0)
                            && deck
                                .heart
                                .as_ref()
                                .is_some_and(|h| matches!(h.phase, heart::Phase::Fading(_)))
                        {
                            deck.heart = None;
                        }
                    }
                    self.sent.remove(&event.context);
                    if !self.instances.values().any(|i| i.device == instance.device) {
                        self.decks.remove(&instance.device);
                    }
                }
                None
            }
            "deviceDidDisconnect" => {
                self.instances.retain(|_, i| i.device != event.device);
                self.sent
                    .retain(|context, _| self.instances.contains_key(context));
                self.decks.remove(&event.device);
                None
            }
            "keyDown" => {
                let instance = self.instances.get(&event.context)?;
                let slot = instance.slot?;
                let deck = self.decks.get_mut(&instance.device)?;
                if !deck.presses.contains_key(&event.context) {
                    let binding = deck.binding(slot, self.snapshot.as_ref());
                    deck.capture_hold(
                        &event.context,
                        &binding,
                        self.snapshot.as_ref(),
                        Instant::now(),
                    );
                    deck.presses.insert(event.context, binding);
                }
                None
            }
            "keyUp" => {
                let instance = self.instances.get(&event.context)?.clone();
                let now = Instant::now();
                if let Some(message) = self.fire_hold(&instance.device, &event.context, now) {
                    self.decks
                        .get_mut(&instance.device)?
                        .presses
                        .remove(&event.context);
                    return Some(message);
                }
                let deck = self.decks.get_mut(&instance.device)?;
                let hold = deck.holds.remove(&event.context);
                let binding = deck.presses.remove(&event.context)?;
                if hold.is_some_and(|h| {
                    matches!(h.target, picker::Target::Take { .. })
                        && now.saturating_duration_since(h.since) >= Duration::from_millis(400)
                }) {
                    return None; // A cancelled takeover stays on the player.
                }
                if matches!(binding, model::Binding::OpenPicker | model::Binding::Reroll) {
                    if deck.binding(instance.slot?, self.snapshot.as_ref()) != binding {
                        return None;
                    }
                    return self.draw_choices(
                        &instance.device,
                        binding == model::Binding::OpenPicker,
                        now,
                    );
                }
                if matches!(binding, model::Binding::Seed(_)) {
                    return None;
                }
                if matches!(deck.screen, model::Screen::Picker(_))
                    && deck.binding(instance.slot?, self.snapshot.as_ref()) != binding
                {
                    return None;
                }
                if binding == model::Binding::Command(Command::StartRadio)
                    && self.decks.values().any(|d| {
                        d.liked_radio
                            .as_ref()
                            .is_some_and(|a| !matches!(a.phase, liked_radio::Phase::Failed(_)))
                            || d.heart.as_ref().is_some_and(|h| {
                                matches!(h.phase, heart::Phase::Waiting(..) | heart::Phase::Sending)
                            })
                    })
                {
                    return None;
                }
                let deck = self.decks.get_mut(&instance.device)?;
                if binding == model::Binding::LikedRadio {
                    return self.pick_liked_radio(&instance.device, Instant::now());
                }
                if !matches!(binding, model::Binding::Disabled) {
                    deck.liked_radio = None;
                }
                if matches!(binding, model::Binding::Heart { .. })
                    && self.decks.values().any(|d| {
                        d.heart.as_ref().is_some_and(|h| {
                            matches!(h.phase, heart::Phase::Waiting(..) | heart::Phase::Sending)
                        })
                    })
                {
                    return None;
                }
                let deck = self.decks.get_mut(&instance.device)?;
                if matches!(
                    binding,
                    model::Binding::Back | model::Binding::Devices | model::Binding::Functions
                ) {
                    deck.presses.clear();
                    deck.holds.clear();
                }
                let command = deck.release(binding, self.snapshot.as_ref())?;
                let transfer = if let Command::Transfer { device_id } = &command {
                    Some(device_id.clone())
                } else {
                    None
                };
                let radio = matches!(command, Command::StartRadio | Command::StartRadioMix { .. });
                if matches!(command, Command::Seek { .. }) {
                    self.spectrum.clear();
                }
                let wait_remote = conflicts_with_remote_playback(&command) && !radio;
                let radio_baseline = self.snapshot.as_ref().map_or(0, |s| s.radio.id);
                let (id, message) = self.request(command);
                if let Some(h) = self.decks.get_mut(&instance.device)?.heart.as_mut()
                    && matches!(h.phase, heart::Phase::Sending)
                {
                    h.phase = heart::Phase::Waiting(id.clone(), Instant::now());
                }
                if wait_remote && let Some(snapshot) = &self.snapshot {
                    self.remote.begin(snapshot, id.clone(), Instant::now());
                    for deck in self.decks.values_mut() {
                        deck.remote = self.remote.clone();
                    }
                }
                if radio {
                    self.decks.get_mut(&instance.device)?.radio = Some(PendingRadio {
                        request_id: id.clone(),
                        baseline: radio_baseline,
                        started: Instant::now(),
                    });
                }
                if let Some(device_id) = transfer {
                    self.decks.get_mut(&instance.device)?.pending = Some(PendingTransfer {
                        request_id: id,
                        device_id,
                        started: Instant::now(),
                    });
                }
                Some(message)
            }
            _ => None,
        }
    }

    fn pick_liked_radio(&mut self, device: &str, now: Instant) -> Option<ClientMessage> {
        if self.decks.values().any(|d| {
            d.radio.is_some()
                || d.heart.as_ref().is_some_and(|h| {
                    matches!(h.phase, heart::Phase::Waiting(..) | heart::Phase::Sending)
                })
        }) {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        let owner = snapshot.active_device_id.clone();
        let deck = self.decks.get_mut(device)?;
        if deck.binding(3, Some(snapshot)) != model::Binding::LikedRadio {
            return None;
        }
        deck.heart = None;
        let old = deck.liked_radio.take();
        let exclude = old.as_ref().and_then(|a| a.last_key.clone());
        let replace_request_id = old.as_ref().and_then(|a| match &a.phase {
            liked_radio::Phase::Starting { id, .. } => Some(id.clone()),
            _ => None,
        });
        let (id, message) = self.request(Command::PickLikedRadioSeed {
            exclude: exclude.clone(),
            replace_request_id,
        });
        self.decks.get_mut(device)?.liked_radio = Some(liked_radio::Attempt {
            shown: false,
            widget_since: now,
            phase: liked_radio::Phase::Picking { id, since: now },
            last_key: exclude,
            owner,
        });
        self.keys_dirty = true;
        Some(message)
    }

    fn liked_radio_tick(&mut self, now: Instant) -> Vec<ClientMessage> {
        let mut due = Vec::new();
        for (device, deck) in &mut self.decks {
            let Some(attempt) = deck.liked_radio.as_mut() else {
                continue;
            };
            let visible = self
                .instances
                .values()
                .any(|i| &i.device == device && i.slot == Some(3))
                && self
                    .instances
                    .values()
                    .any(|i| &i.device == device && i.slot.is_none());
            if !visible
                || !matches!(deck.screen, model::Screen::Functions)
                || self
                    .snapshot
                    .as_ref()
                    .is_none_or(|s| !s.liked_radio_supported || s.active_device_id != attempt.owner)
                || now.saturating_duration_since(self.snapshot_at) > Duration::from_secs(3)
            {
                deck.liked_radio = None;
                self.keys_dirty = true;
                continue;
            }
            if let liked_radio::Phase::Starting { id, .. } = &attempt.phase
                && let Some(snapshot) = &self.snapshot
                && snapshot.radio.request_id.as_deref() == Some(id)
            {
                match snapshot.radio.state {
                    furumi_control_protocol::RadioState::Playing => {
                        deck.liked_radio = None;
                        deck.screen = model::Screen::Player;
                        self.keys_dirty = true;
                        continue;
                    }
                    furumi_control_protocol::RadioState::Failed => {
                        attempt.widget_since = now;
                        attempt.phase = liked_radio::Phase::Failed(
                            snapshot
                                .radio
                                .error
                                .clone()
                                .unwrap_or_else(|| "Liked radio failed".into()),
                        );
                        self.keys_dirty = true;
                    }
                    _ => {}
                }
            }
            if attempt.timed_out(now) {
                attempt.phase = liked_radio::Phase::Failed("Liked radio timed out".into());
                attempt.widget_since = now;
                self.keys_dirty = true;
            }
            let held_action = deck
                .presses
                .values()
                .any(|binding| *binding != model::Binding::Disabled);
            if !held_action && let Some(seed) = attempt.preview_due(now) {
                due.push((device.clone(), seed.key.clone()));
            }
        }
        let mut messages = Vec::new();
        for (device, seed_key) in due {
            if self.remote.waiting(self.snapshot.as_ref()) {
                if let Some(a) = self
                    .decks
                    .get_mut(&device)
                    .and_then(|d| d.liked_radio.as_mut())
                {
                    a.phase = liked_radio::Phase::Failed("Playback command pending".into());
                    a.widget_since = now;
                }
                continue;
            }
            let (id, message) = self.request(Command::StartLikedRadio { seed_key });
            if let Some(attempt) = self
                .decks
                .get_mut(&device)
                .and_then(|d| d.liked_radio.as_mut())
            {
                attempt.phase = liked_radio::Phase::Starting { id, since: now };
                attempt.widget_since = now;
                messages.push(message);
            }
        }
        messages
    }

    fn infobar_emitted(&mut self, context: &str, now: Instant) {
        let Some(instance) = self.instances.get(context).filter(|i| i.slot.is_none()) else {
            return;
        };
        if let Some(attempt) = self
            .decks
            .get_mut(&instance.device)
            .and_then(|d| d.liked_radio.as_mut())
            && !attempt.shown
            && let liked_radio::Phase::Preview { since, .. } = &mut attempt.phase
        {
            *since = now;
            attempt.widget_since = now;
            attempt.shown = true;
        }
    }

    fn heart_tick(&mut self, now: Instant) -> Vec<ClientMessage> {
        let track = self.snapshot.as_ref().and_then(|s| s.track.as_ref());
        let mut commands = Vec::new();
        for (device, deck) in &mut self.decks {
            let Some(h) = deck.heart.as_mut() else {
                continue;
            };
            if !matches!(deck.screen, model::Screen::Functions)
                || track.is_none_or(|t| t.key != h.key || t.liked.is_none())
                || now.saturating_duration_since(self.snapshot_at) > Duration::from_secs(3)
            {
                deck.heart = None;
                self.keys_dirty = true;
                continue;
            }
            if matches!(h.phase, heart::Phase::Fading(_))
                && track.is_some_and(|t| t.liked == Some(h.liked))
            {
                h.phase = heart::Phase::Confirmed(now);
                self.keys_dirty = true;
            }
            if let heart::Phase::Confirmed(start) = h.phase {
                if now.saturating_duration_since(start) >= heart::SAVED_DISPLAY {
                    deck.heart = None;
                    deck.screen = model::Screen::Player;
                    self.keys_dirty = true;
                }
                continue;
            }
            if let heart::Phase::Waiting(_, start) = h.phase
                && now.saturating_duration_since(start) >= heart::RESULT_TIMEOUT
            {
                deck.heart = None;
                deck.notice = Some(("Like update timed out".into(), now));
                self.keys_dirty = true;
                continue;
            }
            if let Some(command) = h.due(now) {
                commands.push((device.clone(), command));
            }
        }
        let mut messages = Vec::new();
        for (device, command) in commands {
            if self.decks.iter().any(|(other, d)| {
                other != &device
                    && d.heart
                        .as_ref()
                        .is_some_and(|h| matches!(h.phase, heart::Phase::Waiting(..)))
            }) {
                self.decks.get_mut(&device).unwrap().heart = None;
                continue;
            }
            let (id, message) = self.request(command);
            if let Some(heart) = self
                .decks
                .get_mut(&device)
                .and_then(|deck| deck.heart.as_mut())
            {
                heart.phase = heart::Phase::Waiting(id, now);
                messages.push(message);
            }
        }
        messages
    }

    fn write_settings(&mut self, value: Value) {
        self.host_outbox.push(
            serde_json::json!({"event":"setGlobalSettings","context":host::PLUGIN,"payload":value}),
        );
    }
    fn apply_preferences(&mut self) {
        self.preferences = self.settings.preferences();
        for deck in self.decks.values_mut() {
            deck.preferences = self.preferences;
        }
        self.keys_dirty = true;
        if self.preferences.infobar_background == settings::InfobarBackground::None {
            self.spectrum.clear();
        }
    }

    fn update(&mut self, update: client::Update) -> Option<artwork::CoverReply<String>> {
        let message = match update {
            client::Update::Disconnected => {
                self.disconnect();
                return None;
            }
            client::Update::Message(message) => *message,
        };
        match message {
            ServerMessage::RadioChoices { id, choices } => {
                for deck in self.decks.values_mut() {
                    if let model::Screen::Picker(p) = &mut deck.screen
                        && p.loading
                            .as_ref()
                            .is_some_and(|(request, _)| request == &id)
                    {
                        p.populate(choices);
                        deck.notice = None;
                        self.keys_dirty = true;
                        break;
                    }
                }
            }
            ServerMessage::LikedRadioSeed { id, seed } => {
                for deck in self.decks.values_mut() {
                    if let Some(a) = deck.liked_radio.as_mut()
                        && matches!(&a.phase,liked_radio::Phase::Picking{id:request,..} if request==&id)
                    {
                        a.last_key = Some(seed.key.clone());
                        a.shown = false;
                        a.widget_since = Instant::now();
                        a.phase = liked_radio::Phase::Preview {
                            seed: seed.clone(),
                            since: Instant::now(),
                        };
                        self.keys_dirty = true;
                        break;
                    }
                }
            }
            ServerMessage::Snapshot { snapshot } => {
                let snapshot = *snapshot;
                if snapshot.api_version != API_VERSION {
                    self.disconnect();
                    return None;
                }
                if self
                    .snapshot
                    .as_ref()
                    .is_some_and(|previous| snapshot.revision < previous.revision)
                {
                    return None;
                }
                if self
                    .snapshot
                    .as_ref()
                    .is_none_or(|previous| key_state_changed(previous, &snapshot))
                {
                    self.keys_dirty = true;
                }
                let changed = self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.track.as_ref())
                    .map(|t| &t.key)
                    != snapshot.track.as_ref().map(|t| &t.key);
                if changed {
                    self.track_at = Instant::now();
                    self.spectrum.clear();
                }
                if self.snapshot.as_ref().is_some_and(|old| {
                    old.active_device_id != snapshot.active_device_id
                        || (old.playing && !snapshot.playing)
                        || old.role != snapshot.role
                }) {
                    self.spectrum.clear();
                }
                if self.snapshot.as_ref().is_some_and(|s| {
                    s.active_device_id != snapshot.active_device_id || s.role != snapshot.role
                }) {
                    for deck in self.decks.values_mut() {
                        deck.presses.clear();
                        deck.holds.clear();
                        if matches!(deck.screen, model::Screen::Picker(_)) {
                            deck.screen = model::Screen::Functions;
                        }
                    }
                }
                self.artwork.observe(Some(&snapshot));
                let remote_error = self.remote.observe(&snapshot, Instant::now());
                for deck in self.decks.values_mut() {
                    deck.remote = self.remote.clone();
                    let transferring = deck.pending.is_some();
                    deck.update(&snapshot);
                    self.keys_dirty |= transferring != deck.pending.is_some();
                    if let Some(error) = &remote_error {
                        deck.notice = Some((error.clone(), Instant::now()));
                    }
                }
                self.snapshot = Some(snapshot);
                self.snapshot_at = Instant::now();
            }
            ServerMessage::Result {
                id,
                accepted,
                error,
            } => {
                if self.finish_draw(&id, error.as_deref()) {
                    return None;
                }
                let mut liked_match = false;
                for deck in self.decks.values_mut() {
                    if let Some(a) = deck.liked_radio.as_mut()
                        && a.request_id() == Some(id.as_str())
                    {
                        liked_match = true;
                        if !accepted {
                            a.phase = liked_radio::Phase::Failed(
                                error.clone().unwrap_or_else(|| "Liked radio failed".into()),
                            );
                            a.widget_since = Instant::now();
                            self.keys_dirty = true;
                        }
                    }
                }
                if liked_match || id.contains("-likedradio-") {
                    return None;
                }
                if self.finish_heart(&id, accepted, error.as_deref()) {
                    return None;
                }
                if self.artwork_request_id(&id) {
                    if !accepted {
                        self.artwork.reject(&id);
                        self.keys_dirty = true;
                    }
                    return None;
                }
                if !accepted {
                    self.keys_dirty = true;
                    self.remote.reject(&id);
                    for deck in self.decks.values_mut() {
                        deck.remote = self.remote.clone();
                        if deck.pending.as_ref().is_some_and(|p| p.request_id == id) {
                            deck.pending = None;
                        }
                        if deck.radio.as_ref().is_some_and(|p| p.request_id == id) {
                            deck.radio = None;
                        }
                        deck.notice = Some((
                            error.clone().unwrap_or_else(|| "Command rejected".into()),
                            Instant::now(),
                        ));
                    }
                }
            }
            ServerMessage::Artwork {
                id,
                artwork_id,
                png_base64,
            } => {
                if !self.artwork.matches(&id, &artwork_id) {
                    return None;
                }
                if let Some(image) = png_base64 {
                    return Some(artwork::CoverReply {
                        request_id: id,
                        artwork_id,
                        image,
                    });
                }
                self.artwork.complete(&id, &artwork_id, None);
                self.keys_dirty = true;
            }
            ServerMessage::Spectrum {
                epoch,
                sequence,
                bands,
            } => self.spectrum_frame(spectrum::Frame {
                epoch,
                sequence,
                bands,
            }),
        }
        None
    }

    fn cover_ready(&mut self, reply: artwork::CoverReply<Option<artwork::PreparedArt>>) {
        self.artwork
            .complete(&reply.request_id, &reply.artwork_id, reply.image);
        self.keys_dirty = true;
    }

    fn wants_spectrum(&self) -> bool {
        self.preferences.infobar_background.uses_spectrum()
            && self.snapshot.as_ref().is_some_and(|s| {
                s.spectrum_supported
                    && s.playing
                    && (s.role == furumi_control_protocol::Role::Active
                        || (s.role == furumi_control_protocol::Role::Jam
                            && s.active_device_id.as_deref() == Some(s.self_device_id.as_str())))
            })
            && self
                .instances
                .values()
                .any(|instance| instance.slot.is_none())
    }

    fn spectrum_request(&mut self) -> Option<ClientMessage> {
        let desired = self.wants_spectrum();
        if !desired {
            self.spectrum.clear();
        }
        if desired == self.spectrum_subscribed {
            return None;
        }
        // Older servers cannot parse this additive client message. Never send
        // it until the corresponding snapshot capability is advertised.
        if !self.snapshot.as_ref().is_some_and(|s| s.spectrum_supported) {
            self.spectrum_subscribed = false;
            return None;
        }
        self.spectrum_subscribed = desired;
        Some(ClientMessage::SubscribeSpectrum { enabled: desired })
    }

    fn spectrum_frame(&mut self, frame: spectrum::Frame) {
        if self.wants_spectrum() {
            if self.snapshot.as_ref().is_some_and(|s| s.paused) && frame.bands.is_some() {
                return;
            }
            self.spectrum.ingest(frame);
        } else {
            self.spectrum.clear();
        }
    }

    fn images(&mut self) -> Result<Vec<Value>> {
        self.images_at(Instant::now())
    }

    fn images_at(&mut self, now: Instant) -> Result<Vec<Value>> {
        if self.snapshot.is_some()
            && now.saturating_duration_since(self.snapshot_at) > Duration::from_secs(3)
        {
            self.disconnect();
        }
        self.artwork.expire(now);
        for deck in self.decks.values_mut() {
            if deck.artwork_loading != self.artwork.loading() {
                self.keys_dirty = true;
            }
            deck.artwork_loading = self.artwork.loading();
        }
        if let Some(error) = self.remote.expire(now) {
            self.keys_dirty = true;
            for deck in self.decks.values_mut() {
                deck.remote = self.remote.clone();
                deck.notice = Some((error.clone(), Instant::now()));
            }
        }
        let mut messages = Vec::new();
        let position = self
            .artwork
            .prepared()
            .filter(|_| self.preferences.album_art_2x2 && self.preferences.animate_album_art)
            .map(|art| art.position(now, self.preferences.album_motion));
        let moved = position != self.last_art_position;
        self.last_art_position = position;
        for instance in self.instances.values() {
            let Some(deck) = self.decks.get_mut(&instance.device) else {
                continue;
            };
            let image = match instance.slot {
                Some(slot) => {
                    let animated = match &deck.screen {
                        model::Screen::Player => {
                            (slot == 0
                                && (deck.artwork_loading.is_some() || !deck.holds.is_empty()))
                                || (moved && artwork::mosaic_slot(slot))
                                || (slot == 2 && deck.remote.waiting(self.snapshot.as_ref()))
                        }
                        model::Screen::Functions => {
                            (slot == 2 && deck.radio.is_some())
                                || (slot == 0 && deck.heart.is_some())
                        }
                        model::Screen::Picker(_) => {
                            deck.track_hold(slot).is_some() || (slot == 5 && deck.radio.is_some())
                        }
                        model::Screen::Devices { .. } => slot < 6,
                    };
                    if !self.keys_dirty && !animated {
                        continue;
                    }
                    render::key_prepared(
                        slot,
                        deck,
                        self.snapshot.as_ref(),
                        self.artwork.prepared(),
                        now,
                    )
                }
                None => render::bar_with_spectrum(
                    deck,
                    self.snapshot.as_ref(),
                    now.saturating_duration_since(self.track_at),
                    now.saturating_duration_since(self.snapshot_at),
                    Some(&self.spectrum),
                ),
            };
            let raw = image.as_raw();
            let first_preview = instance.slot.is_none()
                && deck.liked_radio.as_ref().is_some_and(|a| {
                    !a.shown && matches!(a.phase, liked_radio::Phase::Preview { .. })
                });
            if self.sent.get(&instance.context) == Some(raw) && !first_preview {
                continue;
            }
            self.sent.insert(instance.context.clone(), raw.clone());
            messages.push(host::image(&instance.context, render::data_uri(&image)?));
        }
        self.keys_dirty = false;
        Ok(messages)
    }
}

fn key_state_changed(a: &Snapshot, b: &Snapshot) -> bool {
    a.role != b.role
        || a.active_device_id != b.active_device_id
        || a.active_device_name != b.active_device_name
        || a.playing != b.playing
        || a.paused != b.paused
        || a.shuffle != b.shuffle
        || a.repeat != b.repeat
        || a.radio != b.radio
        || a.remote_command != b.remote_command
        || a.track != b.track
        || a.devices != b.devices
        || a.radio_picker_supported != b.radio_picker_supported
        || a.liked_radio_supported != b.liked_radio_supported
}

#[tokio::main]
async fn main() -> Result<()> {
    let os_args: Vec<_> = std::env::args_os().collect();
    if os_args.get(1).is_some_and(|a| a == "--upgrade-profile") {
        return profile_upgrade::upgrade(Path::new(
            os_args.get(2).context("usage: --upgrade-profile PATH")?,
        ));
    }
    let args: Vec<String> = os_args
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("OpenDeck launch arguments must be UTF-8"))
        })
        .collect::<Result<_>>()?;
    if args.get(1).is_some_and(|a| a == "--preview") {
        return preview::write(Path::new(
            args.get(2).map(String::as_str).unwrap_or("preview"),
        ));
    }
    if args.get(1).is_some_and(|a| a == "--write-profile") {
        let device = args
            .get(2)
            .context("usage: --write-profile sd-SERIAL OUTPUT.json")?;
        let output = args.get(3).context("missing output path")?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
            .context("profile output already exists or cannot be created")?;
        serde_json::to_writer_pretty(file, &host::profile(device)?)?;
        return Ok(());
    }
    if args.len() == 1 || args.iter().any(|a| a == "--help") {
        eprintln!(
            "Furumi OpenDeck plugin: launched by OpenDeck, or --preview DIR, --write-profile sd-SERIAL OUTPUT.json, --upgrade-profile PATH (with OpenDeck closed)"
        );
        return Ok(());
    }
    run_host(&args, None).await
}

async fn run_host(args: &[String], endpoint_path: Option<PathBuf>) -> Result<()> {
    let (port, registration) = host::registration(args)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let (mut host, _) = tokio_tungstenite::connect_async_with_config(
        format!("ws://127.0.0.1:{port}"),
        Some(config),
        false,
    )
    .await?;
    host.send(Message::text(serde_json::to_string(&registration)?))
        .await?;
    host.send(Message::text(
        serde_json::json!({"event":"getGlobalSettings","context":host::PLUGIN}).to_string(),
    ))
    .await?;
    let (command_tx, command_rx) = mpsc::channel(32);
    let (update_tx, mut update_rx) = mpsc::channel(16);
    let (spectrum_tx, mut spectrum_rx) = tokio::sync::watch::channel(None);
    let client = tokio::spawn(client::run(
        command_rx,
        update_tx,
        endpoint_path,
        spectrum_tx,
    ));
    let mut surface = Surface::new();
    let mut cover_worker = tokio::task::JoinSet::new();
    let mut next_cover = None;
    let mut clock = tokio::time::interval(Duration::from_millis(100));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let result: Result<()> = async {
        loop {
            let command = tokio::select! {
                incoming = host.next() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            surface.host_event(serde_json::from_str(&text)?)
                        }
                        Some(Ok(Message::Ping(bytes))) => {
                            host.send(Message::Pong(bytes)).await?;
                            None
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Err(error)) => return Err(error.into()),
                        _ => None,
                    }
                }
                update = update_rx.recv() => {
                    let Some(update) = update else { bail!("control client ended") };
                    if let Some(cover) = surface.update(update) {
                        next_cover = Some(cover);
                    }
                    None
                }
                Some(completed) = cover_worker.join_next(), if !cover_worker.is_empty() => {
                    if let Ok(cover) = completed {
                        surface.cover_ready(cover);
                    }
                    None
                }
                _ = clock.tick() => {
                    if spectrum_rx.has_changed().unwrap_or(false) {
                        let frame = spectrum_rx.borrow_and_update().clone();
                        match frame {
                            Some(frame) => surface.spectrum_frame(frame),
                            None => surface.spectrum.clear(),
                        }
                    }
                    None
                }
            };
            // A quick track change replaces queued work. An in-flight result is
            // checked against the current request again when the worker returns.
            if cover_worker.is_empty()
                && let Some(cover) = next_cover.take()
                && surface
                    .artwork
                    .matches(&cover.request_id, &cover.artwork_id)
            {
                cover_worker.spawn_blocking(move || cover.prepare());
            }
            let artwork = surface.artwork_request(Instant::now());
            let spectrum = surface.spectrum_request();
            let hearts = surface.heart_tick(Instant::now());
            let liked_radio = surface.liked_radio_tick(Instant::now());
            for command in command
                .into_iter()
                .chain(artwork)
                .chain(spectrum)
                .chain(hearts)
                .chain(liked_radio)
                .chain(surface.hold_tick(Instant::now()))
            {
                if let Err(error) = command_tx.try_send(command) {
                    match error.into_inner() {
                        ClientMessage::SubscribeSpectrum { enabled } => {
                            surface.spectrum_subscribed = !enabled;
                            continue;
                        }
                        ClientMessage::Command { id, .. } => {
                            if surface.finish_draw(&id, Some("Command not sent")) {
                                continue;
                            }
                            if id.contains("-likedradio-") {
                                for deck in surface.decks.values_mut() {
                                    if let Some(a) = deck.liked_radio.as_mut()
                                        && a.request_id() == Some(id.as_str())
                                    {
                                        a.phase =
                                            liked_radio::Phase::Failed("Command not sent".into());
                                        a.widget_since = Instant::now();
                                    }
                                }
                                surface.keys_dirty = true;
                                continue;
                            }
                            if surface.finish_heart(&id, false, Some("Command not sent")) {
                                continue;
                            }
                            if surface.artwork_request_id(&id) {
                                surface.artwork.reject(&id);
                                surface.keys_dirty = true;
                                continue;
                            }
                            surface.remote.reject(&id);
                        }
                        _ => {}
                    }
                    for deck in surface.decks.values_mut() {
                        deck.remote = surface.remote.clone();
                        deck.pending = None;
                        deck.radio = None;
                        deck.notice = Some(("Command not sent".into(), Instant::now()));
                    }
                }
            }
            for message in surface.host_outbox.drain(..) {
                tokio::time::timeout(
                    Duration::from_secs(3),
                    host.send(Message::text(message.to_string())),
                )
                .await??;
            }
            let images = surface.images()?;
            if !images.is_empty() {
                // OpenAction needs a message per key. Flush the group together
                // and only start preview timers after the write succeeds.
                tokio::time::timeout(Duration::from_secs(3), async {
                    for message in &images {
                        host.feed(Message::text(serde_json::to_string(message)?))
                            .await?;
                    }
                    host.flush().await?;
                    Ok::<_, anyhow::Error>(())
                })
                .await??;
                let emitted = Instant::now();
                for message in images {
                    if let Some(context) = message["context"].as_str() {
                        surface.infobar_emitted(context, emitted);
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    client.abort();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use image::RgbImage;
    use serde_json::json;
    fn event(kind: &str, slot: usize) -> host::Event {
        serde_json::from_value(json!({"event":kind,"action":host::CELL,"context":format!("test-{slot}"),"device":"deck-1","payload":{"controller":"Keypad","coordinates":{"row":slot/4,"column":slot%4},"isInMultiAction":false}})).unwrap()
    }

    fn spectrum_surface() -> Surface {
        let mut surface = Surface::new();
        surface.host_event(serde_json::from_value(json!({"event":"didReceiveGlobalSettings","payload":{"settings":{"infobar_background":"spectrogram"}}})).unwrap());
        let mut snapshot = preview::fixture();
        snapshot.spectrum_supported = true;
        surface.update(snapshot_update(snapshot));
        surface.host_event(serde_json::from_value(json!({"event":"willAppear","action":host::INFOBAR,"context":"infobar","device":"deck-1","payload":{"controller":"Infobar","coordinates":{"row":0,"column":0}}})).unwrap());
        surface
    }

    fn liked_surface() -> Surface {
        let mut surface = spectrum_surface();
        surface.snapshot.as_mut().unwrap().radio_picker_supported = false; // Legacy single-seed player.
        surface.host_event(event("willAppear", 0));
        surface.host_event(event("willAppear", 3));
        surface.host_event(event("keyDown", 0));
        surface.host_event(event("keyUp", 0));
        surface
    }
    fn pick(surface: &mut Surface) -> String {
        surface.host_event(event("keyDown", 3));
        let Some(ClientMessage::Command {
            id,
            command: Command::PickLikedRadioSeed { .. },
        }) = surface.host_event(event("keyUp", 3))
        else {
            panic!("pick only")
        };
        id
    }
    fn picked(surface: &mut Surface, id: String, key: &str) {
        surface.update(client::Update::Message(Box::new(
            ServerMessage::LikedRadioSeed {
                id,
                seed: furumi_control_protocol::LikedRadioSeed {
                    key: key.into(),
                    title: format!("Title {key}"),
                    artist: "Artist".into(),
                },
            },
        )));
        surface.images().unwrap();
        surface.infobar_emitted("infobar", Instant::now());
    }
    fn picker_surface() -> Surface {
        let mut surface = Surface::new();
        surface.update(snapshot_update(preview::fixture()));
        for i in 0..8 {
            surface.host_event(event("willAppear", i));
        }
        tap(&mut surface, 0);
        surface
    }

    fn tap(surface: &mut Surface, slot: usize) -> Option<ClientMessage> {
        surface.host_event(event("keyDown", slot));
        surface.host_event(event("keyUp", slot))
    }

    fn fill_picker(surface: &mut Surface, id: String, keys: &[&str]) {
        let choices = keys
            .iter()
            .map(|k| furumi_control_protocol::RadioChoice {
                seed: furumi_control_protocol::LikedRadioSeed {
                    key: k.to_string(),
                    title: format!("Track {k}"),
                    artist: "Artist".into(),
                },
                cover_rgb_base64: None,
            })
            .collect();
        surface.update(client::Update::Message(Box::new(
            ServerMessage::RadioChoices { id, choices },
        )));
    }

    #[test]
    fn picker_pins_by_identity_rerolls_only_free_slots_and_requires_explicit_start() {
        for count in 1..=4 {
            let mut s = picker_surface();
            let Some(ClientMessage::Command {
                id,
                command: Command::RadioChoices { pinned, previous },
            }) = tap(&mut s, 3)
            else {
                panic!("open picker")
            };
            assert!(pinned.is_empty() && previous.is_empty());
            fill_picker(&mut s, id, &["a", "b", "c", "d"]);
            assert!(tap(&mut s, 5).is_none());
            assert!(tap(&mut s, 3).is_none());
            assert!(
                s.decks["deck-1"]
                    .notice
                    .as_ref()
                    .unwrap()
                    .0
                    .contains("Track d")
            );
            let mut expected = Vec::new();
            for key in ["d", "c", "b", "a"].iter().take(count) {
                s.host_event(event("keyDown", 3));
                let at = s.decks["deck-1"].holds["test-3"].since;
                assert!(s.hold_tick(at + Duration::from_millis(999)).is_empty());
                assert!(s.hold_tick(at + Duration::from_secs(1)).is_empty());
                assert!(s.host_event(event("keyUp", 3)).is_none());
                expected.push(key.to_string());
                let model::Screen::Picker(p) = &s.decks["deck-1"].screen else {
                    panic!()
                };
                assert_eq!(&p.keys()[..p.pinned], expected);
            }
            if count < 4 {
                let Some(ClientMessage::Command {
                    id,
                    command: Command::RadioChoices { pinned, previous },
                }) = tap(&mut s, 4)
                else {
                    panic!("reroll")
                };
                assert_eq!(pinned, expected);
                assert_eq!(previous.len(), 4 - count);
                fill_picker(&mut s, "stale".into(), &["wrong"]);
                fill_picker(&mut s, id, &["e", "f", "g"][..4 - count]);
            } else {
                assert!(tap(&mut s, 4).is_none());
            }
            let Some(ClientMessage::Command {
                id,
                command: Command::StartRadioMix { seed_keys },
            }) = tap(&mut s, 5)
            else {
                panic!("explicit start")
            };
            assert_eq!(seed_keys, expected);
            assert!(tap(&mut s, 5).is_none());
            let mut snapshot = s.snapshot.clone().unwrap();
            snapshot.radio.request_id = Some(id);
            snapshot.radio.state = furumi_control_protocol::RadioState::Playing;
            s.update(snapshot_update(snapshot));
            assert!(matches!(s.decks["deck-1"].screen, model::Screen::Player));
        }
    }

    #[test]
    fn picker_animates_only_the_held_track_then_marks_its_new_slot() {
        let mut s = picker_surface();
        let Some(ClientMessage::Command { id, .. }) = tap(&mut s, 3) else {
            panic!()
        };
        fill_picker(&mut s, id, &["a", "b", "c", "d"]);
        s.host_event(event("keyDown", 3));
        let at = s.decks["deck-1"].holds["test-3"].since;
        s.images_at(at).unwrap();
        let frames = s.images_at(at + Duration::from_millis(500)).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["context"], "test-3");
        let key = |s: &Surface, slot, at| {
            render::key(slot, &s.decks["deck-1"], s.snapshot.as_ref(), None, at)
        };
        let half = key(&s, 3, at + Duration::from_millis(500));
        assert_ne!(half.get_pixel(4, 48), half.get_pixel(91, 48));
        assert!(s.hold_tick(at + Duration::from_secs(1)).is_empty());
        s.host_event(event("keyUp", 3));
        let selected = key(&s, 0, at + Duration::from_secs(1));
        let free = key(&s, 3, at + Duration::from_secs(1));
        for (x, y) in [(4, 48), (91, 48), (48, 4), (48, 91)] {
            assert_eq!(selected.get_pixel(x, y), half.get_pixel(91, 48));
            assert_ne!(free.get_pixel(x, y), selected.get_pixel(x, y));
        }
        s.host_event(event("keyDown", 0));
        let unpin = s.decks["deck-1"].holds["test-0"].since;
        assert_ne!(
            key(&s, 0, unpin + Duration::from_millis(500)).get_pixel(91, 48),
            selected.get_pixel(91, 48)
        );
        s.hold_tick(unpin + Duration::from_secs(1));
        assert_ne!(
            key(&s, 0, unpin + Duration::from_secs(1)).get_pixel(91, 48),
            selected.get_pixel(91, 48)
        );
    }

    #[test]
    fn takeover_consumes_only_a_complete_live_control_hold() {
        let mut s = Surface::new();
        s.update(snapshot_update(preview::controlled_fixture()));
        s.host_event(event("willAppear", 0));
        s.host_event(event("keyDown", 0));
        let at = s.decks["deck-1"].holds["test-0"].since;
        assert!(s.hold_tick(at + Duration::from_millis(1499)).is_empty());
        s.host_event(event("willDisappear", 0));
        assert!(s.hold_tick(at + Duration::from_secs(2)).is_empty());
        s.host_event(event("willAppear", 0));
        s.host_event(event("keyDown", 0));
        let since = s.decks["deck-1"].holds["test-0"].since;
        let cover = |surface: &Surface, at| {
            render::key(
                0,
                &surface.decks["deck-1"],
                surface.snapshot.as_ref(),
                None,
                at,
            )
        };
        assert_ne!(cover(&s, since), cover(&s, since + Duration::from_secs(1)));
        let commands = s.hold_tick(since + Duration::from_millis(1500));
        assert!(
            matches!(commands.as_slice(), [ClientMessage::Command{command:Command::Transfer{device_id},..}] if device_id == "self")
        );
        assert!(s.hold_tick(since + Duration::from_secs(3)).is_empty());
        assert!(s.host_event(event("keyUp", 0)).is_none());
        assert!(matches!(s.decks["deck-1"].screen, model::Screen::Player));
        assert!(s.decks["deck-1"].pending.is_some());
        s.update(snapshot_update(preview::fixture()));
        assert!(s.decks["deck-1"].pending.is_none());
    }

    #[test]
    fn control_tap_opens_functions_but_cancelled_or_stale_holds_stay_on_player() {
        let mut s = Surface::new();
        s.update(snapshot_update(preview::controlled_fixture()));
        s.host_event(event("willAppear", 0));
        s.host_event(event("willAppear", 7));
        assert!(tap(&mut s, 0).is_none());
        assert!(matches!(s.decks["deck-1"].screen, model::Screen::Functions));
        tap(&mut s, 7);
        s.host_event(event("keyDown", 0));
        s.decks
            .get_mut("deck-1")
            .unwrap()
            .holds
            .get_mut("test-0")
            .unwrap()
            .since -= Duration::from_millis(750);
        assert!(s.host_event(event("keyUp", 0)).is_none());
        assert!(matches!(s.decks["deck-1"].screen, model::Screen::Player));
        s.host_event(event("keyDown", 0));
        let mut changed = preview::controlled_fixture();
        changed.devices[0].can_transfer = false;
        s.update(snapshot_update(changed));
        assert!(s.hold_tick(Instant::now() + picker::TAKE_TIME).is_empty());
        assert!(s.host_event(event("keyUp", 0)).is_none());
        assert!(matches!(s.decks["deck-1"].screen, model::Screen::Player));
    }

    #[test]
    fn captured_reroll_press_before_deadline_suppresses_start_until_paired_release() {
        let mut surface = liked_surface();
        let id = pick(&mut surface);
        picked(&mut surface, id, "shown");
        let liked_radio::Phase::Preview { since, .. } =
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase
        else {
            panic!()
        };
        surface.host_event(event("keyDown", 3));
        let due = since + liked_radio::PREVIEW_TIME;
        surface.snapshot_at = due;
        assert!(surface.liked_radio_tick(due).is_empty());
        assert!(
            matches!(surface.host_event(event("keyUp",3)),Some(ClientMessage::Command{command:Command::PickLikedRadioSeed{exclude:Some(key),..},..}) if key=="shown")
        );
        assert!(surface.host_event(event("keyUp", 3)).is_none());
        assert!(surface.liked_radio_tick(due).is_empty());
    }

    #[test]
    fn radio_actions_do_not_replace_each_other_or_pending_heart_writes() {
        let mut surface = liked_surface();
        surface.host_event(event("willAppear", 2));
        surface.decks.get_mut("deck-1").unwrap().radio = Some(PendingRadio {
            request_id: "ordinary".into(),
            baseline: 0,
            started: Instant::now(),
        });
        assert!(surface.pick_liked_radio("deck-1", Instant::now()).is_none());
        assert!(surface.decks["deck-1"].radio.is_some());
        surface.decks.get_mut("deck-1").unwrap().radio = None;
        pick(&mut surface);
        surface.host_event(event("keyDown", 2));
        assert!(surface.host_event(event("keyUp", 2)).is_none());
        assert!(surface.decks["deck-1"].liked_radio.is_some());
        surface.decks.get_mut("deck-1").unwrap().heart = Some(heart::Heart {
            key: "preview-track".into(),
            liked: true,
            phase: heart::Phase::Waiting("saving".into(), Instant::now()),
        });
        assert!(surface.pick_liked_radio("deck-1", Instant::now()).is_none());
        assert!(surface.decks["deck-1"].heart.is_some());
    }

    #[test]
    fn preview_clock_starts_with_first_infobar_frame_and_late_keyup_cannot_rearm_it() {
        let mut surface = liked_surface();
        let id = pick(&mut surface);
        surface.update(client::Update::Message(Box::new(
            ServerMessage::LikedRadioSeed {
                id,
                seed: furumi_control_protocol::LikedRadioSeed {
                    key: "a".into(),
                    title: "A".into(),
                    artist: String::new(),
                },
            },
        )));
        let now = Instant::now() + Duration::from_secs(5);
        surface.snapshot_at = now;
        assert!(surface.liked_radio_tick(now).is_empty());
        assert!(!surface.decks["deck-1"].liked_radio.as_ref().unwrap().shown);
        surface.images().unwrap();
        assert!(!surface.decks["deck-1"].liked_radio.as_ref().unwrap().shown);
        surface.infobar_emitted("infobar", Instant::now());
        assert!(surface.decks["deck-1"].liked_radio.as_ref().unwrap().shown);
        surface.host_event(event("keyDown", 3));
        surface.host_event(event("willAppear", 7));
        surface.host_event(event("keyDown", 7));
        surface.host_event(event("keyUp", 7));
        assert!(surface.host_event(event("keyUp", 3)).is_none());
        assert!(surface.host_event(event("keyUp", 3)).is_none());
        assert!(surface.decks["deck-1"].liked_radio.is_none());
    }

    #[test]
    fn liked_pick_and_start_use_different_bounded_timeouts() {
        let mut surface = liked_surface();
        pick(&mut surface);
        let now = Instant::now();
        surface.snapshot_at = now + liked_radio::PICK_TIMEOUT;
        surface.liked_radio_tick(now + liked_radio::PICK_TIMEOUT);
        assert!(matches!(
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase,
            liked_radio::Phase::Failed(_)
        ));
        surface
            .decks
            .get_mut("deck-1")
            .unwrap()
            .liked_radio
            .as_mut()
            .unwrap()
            .phase = liked_radio::Phase::Starting {
            id: "start".into(),
            since: now,
        };
        surface.snapshot_at = now + Duration::from_secs(239);
        surface.liked_radio_tick(now + Duration::from_secs(239));
        assert!(matches!(
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase,
            liked_radio::Phase::Starting { .. }
        ));
        surface.liked_radio_tick(now + liked_radio::START_TIMEOUT);
        assert!(matches!(
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase,
            liked_radio::Phase::Failed(_)
        ));
    }

    #[test]
    fn liked_radio_latest_pick_owns_full_two_second_preview_and_starts_exactly_once() {
        let mut surface = liked_surface();
        let first = pick(&mut surface);
        let second = pick(&mut surface);
        picked(&mut surface, first, "stale");
        assert!(matches!(
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase,
            liked_radio::Phase::Picking { .. }
        ));
        picked(&mut surface, second, "chosen");
        let liked_radio::Phase::Preview { since, .. } =
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase
        else {
            panic!()
        };
        surface.snapshot_at = since;
        assert!(
            surface
                .liked_radio_tick(since + Duration::from_millis(1999))
                .is_empty()
        );
        let messages = surface.liked_radio_tick(since + Duration::from_secs(2));
        assert_eq!(messages.len(), 1);
        let ClientMessage::Command {
            id,
            command: Command::StartLikedRadio { seed_key },
        } = &messages[0]
        else {
            panic!()
        };
        assert_eq!(seed_key, "chosen");
        assert!(
            surface
                .liked_radio_tick(since + Duration::from_secs(2))
                .is_empty()
        );
        let mut status = surface.snapshot.clone().unwrap();
        status.radio.request_id = Some(id.clone());
        status.radio.state = furumi_control_protocol::RadioState::Starting;
        surface.update(snapshot_update(status.clone()));
        assert_eq!(
            surface.decks["deck-1"].binding(3, surface.snapshot.as_ref()),
            model::Binding::Disabled
        );
        status.radio.state = furumi_control_protocol::RadioState::Searching;
        surface.update(snapshot_update(status));
        surface.host_event(event("keyDown", 3));
        assert!(
            matches!(surface.host_event(event("keyUp",3)),Some(ClientMessage::Command{command:Command::PickLikedRadioSeed{exclude:Some(key),replace_request_id:Some(_)},..}) if key=="chosen")
        );
    }
    #[test]
    fn liked_radio_ignores_old_failures_and_requires_its_own_playback_confirmation() {
        let mut surface = liked_surface();
        let old = pick(&mut surface);
        let fresh = pick(&mut surface);
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id: old,
            accepted: false,
            error: Some("Old failure".into()),
        })));
        assert!(matches!(
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase,
            liked_radio::Phase::Picking { .. }
        ));
        picked(&mut surface, fresh, "a");
        let liked_radio::Phase::Preview { since, .. } =
            surface.decks["deck-1"].liked_radio.as_ref().unwrap().phase
        else {
            panic!()
        };
        let now = since + liked_radio::PREVIEW_TIME;
        surface.snapshot_at = now;
        let ClientMessage::Command { id, .. } = surface.liked_radio_tick(now).pop().unwrap() else {
            panic!()
        };
        let mut snapshot = surface.snapshot.clone().unwrap();
        snapshot.radio.state = furumi_control_protocol::RadioState::Playing;
        snapshot.radio.request_id = Some("other-deck".into());
        surface.update(snapshot_update(snapshot.clone()));
        surface.liked_radio_tick(now);
        assert!(matches!(
            surface.decks["deck-1"].screen,
            model::Screen::Functions
        ));
        snapshot.radio.request_id = Some(id);
        surface.update(snapshot_update(snapshot));
        surface.liked_radio_tick(now);
        assert!(matches!(
            surface.decks["deck-1"].screen,
            model::Screen::Player
        ));
        surface.disconnect();
        assert!(surface.decks.values().all(|d| d.liked_radio.is_none()));
    }

    #[test]
    fn liked_preview_cancels_on_owner_navigation_hidden_infobar_or_key_and_old_hosts_disable_it() {
        for cancel in 0..4 {
            let mut surface = liked_surface();
            let id = pick(&mut surface);
            picked(&mut surface, id, "a");
            let now = Instant::now();
            match cancel {
                0 => {
                    let mut s = surface.snapshot.clone().unwrap();
                    s.active_device_id = Some("other".into());
                    surface.update(snapshot_update(s));
                }
                1 => {
                    surface.host_event(event("willAppear", 7));
                    surface.host_event(event("keyDown", 7));
                    surface.host_event(event("keyUp", 7));
                }
                2 => {
                    surface.host_event(
                        serde_json::from_value(
                            json!({"event":"willDisappear","context":"infobar"}),
                        )
                        .unwrap(),
                    );
                }
                _ => {
                    surface.host_event(event("willDisappear", 3));
                }
            }
            surface.snapshot_at = now + Duration::from_secs(2);
            assert!(
                surface
                    .liked_radio_tick(now + Duration::from_secs(2))
                    .is_empty()
            );
            assert!(surface.decks["deck-1"].liked_radio.is_none());
        }
        let mut s = preview::fixture();
        s.radio_picker_supported = false;
        s.liked_radio_supported = false;
        let deck = model::Deck {
            screen: model::Screen::Functions,
            ..Default::default()
        };
        assert_eq!(deck.binding(3, Some(&s)), model::Binding::OpenPicker);
    }

    #[test]
    fn heart_result_is_correlated_and_confirmed_display_returns_after_half_second() {
        let mut surface = Surface::new();
        surface.update(snapshot_update(preview::fixture()));
        surface.host_event(event("willAppear", 0));
        surface.host_event(event("keyDown", 0));
        surface.host_event(event("keyUp", 0));
        surface.host_event(event("keyDown", 0));
        let Some(ClientMessage::Command {
            id,
            command:
                Command::SetLiked {
                    track_key,
                    liked: true,
                },
        }) = surface.host_event(event("keyUp", 0))
        else {
            panic!("heart should like immediately")
        };
        assert_eq!(track_key, "preview-track");
        surface.host_event(event("keyDown", 0));
        assert!(surface.host_event(event("keyUp", 0)).is_none());
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id: "stale".into(),
            accepted: true,
            error: None,
        })));
        assert!(matches!(
            surface.decks["deck-1"].heart.as_ref().unwrap().phase,
            heart::Phase::Waiting(..)
        ));
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id: id.clone(),
            accepted: true,
            error: None,
        })));
        let heart::Phase::Confirmed(start) = surface.decks["deck-1"].heart.as_ref().unwrap().phase
        else {
            panic!()
        };
        surface.heart_tick(start + Duration::from_millis(499));
        assert!(matches!(
            surface.decks["deck-1"].screen,
            model::Screen::Functions
        ));
        surface.heart_tick(start + Duration::from_millis(500));
        assert!(matches!(
            surface.decks["deck-1"].screen,
            model::Screen::Player
        ));
    }

    #[test]
    fn fading_unlike_observes_external_save_and_hidden_cover_cancels_before_send() {
        for hidden in [false, true] {
            let mut surface = Surface::new();
            let mut snapshot = preview::fixture();
            snapshot.track.as_mut().unwrap().liked = Some(true);
            surface.update(snapshot_update(snapshot.clone()));
            surface.host_event(event("willAppear", 0));
            surface.host_event(serde_json::from_value(json!({"event":"willAppear","action":host::INFOBAR,"context":"infobar","device":"deck-1","payload":{"controller":"Infobar","coordinates":{"row":0,"column":0}}})).unwrap());
            surface.host_event(event("keyDown", 0));
            surface.host_event(event("keyUp", 0));
            surface.host_event(event("keyDown", 0));
            surface.host_event(event("keyUp", 0));
            let now = Instant::now();
            if hidden {
                surface.host_event(event("willDisappear", 0));
                assert!(surface.decks["deck-1"].heart.is_none());
            } else {
                snapshot.track.as_mut().unwrap().liked = Some(false);
                surface.update(snapshot_update(snapshot));
            }
            assert!(surface.heart_tick(now).is_empty());
            if !hidden {
                assert!(matches!(
                    surface.decks["deck-1"].heart.as_ref().unwrap().phase,
                    heart::Phase::Confirmed(_)
                ));
            }
            surface.snapshot_at = now + Duration::from_secs(4);
            assert!(surface.heart_tick(now + Duration::from_secs(4)).is_empty());
        }
    }

    #[test]
    fn likes_are_independent_of_control_transport_gate() {
        let command = Command::SetLiked {
            track_key: "preview-track".into(),
            liked: true,
        };
        assert!(!conflicts_with_remote_playback(&command));
        let mut surface = Surface::new();
        let mut snapshot = preview::fixture();
        snapshot.role = furumi_control_protocol::Role::Control;
        snapshot.active_device_id = Some("laptop".into());
        surface
            .remote
            .begin(&snapshot, "transport".into(), Instant::now());
        surface.update(snapshot_update(snapshot));
        surface.host_event(event("willAppear", 0));
        surface.host_event(event("keyDown", 0));
        surface.host_event(event("keyUp", 0));
        surface.host_event(event("keyDown", 0));
        let Some(ClientMessage::Command { id, command: sent }) =
            surface.host_event(event("keyUp", 0))
        else {
            panic!("expected a like request")
        };
        assert_eq!(sent, command);
        assert!(surface.finish_heart(&id, false, Some("Command not sent")));
        assert!(surface.decks["deck-1"].heart.is_none());
        assert!(surface.remote.waiting(surface.snapshot.as_ref()));
    }

    #[test]
    fn heart_unlike_timer_is_drained_once_by_runtime_and_other_decks_cannot_duplicate() {
        let mut surface = Surface::new();
        let mut snapshot = preview::fixture();
        snapshot.track.as_mut().unwrap().liked = Some(true);
        surface.update(snapshot_update(snapshot));
        surface.host_event(event("willAppear", 0));
        surface.host_event(event("keyDown", 0));
        surface.host_event(event("keyUp", 0));
        surface.host_event(event("keyDown", 0));
        surface.host_event(event("keyUp", 0));
        let heart::Phase::Fading(start) = surface.decks["deck-1"].heart.as_ref().unwrap().phase
        else {
            panic!()
        };
        let due = start + Duration::from_secs(3);
        surface.snapshot_at = due;
        let other = model::Deck {
            screen: model::Screen::Functions,
            heart: surface.decks["deck-1"].heart.clone(),
            ..Default::default()
        };
        surface.decks.insert("other".into(), other);
        let messages = surface.heart_tick(due);
        assert_eq!(messages.len(), 1);
        assert!(surface.heart_tick(due).is_empty());
        let ClientMessage::Command {
            id,
            command: Command::SetLiked { liked: false, .. },
        } = messages.into_iter().next().unwrap()
        else {
            panic!()
        };
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id: id.clone(),
            accepted: false,
            error: Some("Save failed".into()),
        })));
        assert!(surface.decks.values().all(|d| d.heart.is_none()));
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id,
            accepted: true,
            error: None,
        })));
        assert!(surface.decks.values().all(|d| d.heart.is_none()));
        let mut legacy = preview::fixture();
        legacy.track.as_mut().unwrap().liked = None;
        assert_eq!(
            surface.decks["deck-1"].binding(0, Some(&legacy)),
            model::Binding::Disabled
        );
    }

    #[test]
    fn delayed_unlike_cancels_on_track_change_navigation_and_disconnect() {
        for cancel in 0..3 {
            let mut surface = Surface::new();
            let mut snapshot = preview::fixture();
            snapshot.track.as_mut().unwrap().liked = Some(true);
            surface.update(snapshot_update(snapshot.clone()));
            surface.host_event(event("willAppear", 0));
            surface.host_event(event("willAppear", 7));
            surface.host_event(event("keyDown", 0));
            surface.host_event(event("keyUp", 0));
            surface.host_event(event("keyDown", 0));
            assert!(surface.host_event(event("keyUp", 0)).is_none());
            assert!(surface.decks["deck-1"].heart.is_some());
            match cancel {
                0 => {
                    snapshot.track.as_mut().unwrap().key = "new".into();
                    surface.update(snapshot_update(snapshot));
                }
                1 => {
                    surface.host_event(event("keyDown", 7));
                    surface.host_event(event("keyUp", 7));
                }
                _ => surface.disconnect(),
            }
            assert!(
                surface
                    .heart_tick(Instant::now() + Duration::from_secs(3))
                    .is_empty()
            );
            assert!(surface.decks["deck-1"].heart.is_none());
        }
    }

    #[test]
    fn switching_spectrum_modes_preserves_history_and_existing_subscription() {
        let mut surface = spectrum_surface();
        assert!(matches!(
            surface.spectrum_request(),
            Some(ClientMessage::SubscribeSpectrum { enabled: true })
        ));
        surface.spectrum_frame(spectrum::Frame {
            epoch: 1,
            sequence: 1,
            bands: Some([170; 31]),
        });
        let paint = |surface: &Surface| {
            let mut im = RgbImage::new(31, 30);
            surface.spectrum.paint(
                &mut im,
                (0, 0, 31, 30),
                settings::InfobarBackground::Spectrogram,
            );
            im
        };
        let before = paint(&surface);
        for mode in ["bars", "spectrogram", "bars"] {
            surface.host_event(serde_json::from_value(json!({"event":"didReceiveGlobalSettings","payload":{"settings":{"infobar_background":mode}}})).unwrap());
            assert!(
                surface.spectrum_request().is_none(),
                "hot switching must not resubscribe"
            );
            assert_eq!(
                paint(&surface),
                before,
                "hot switching retains source history"
            );
        }
        surface.host_event(
            serde_json::from_value(json!({"event":"willDisappear","context":"infobar"})).unwrap(),
        );
        assert!(matches!(
            surface.spectrum_request(),
            Some(ClientMessage::SubscribeSpectrum { enabled: false })
        ));
    }

    #[test]
    fn spectrum_subscription_is_capability_and_visibility_gated_and_pause_freezes_history() {
        let mut surface = spectrum_surface();
        assert!(matches!(
            surface.spectrum_request(),
            Some(ClientMessage::SubscribeSpectrum { enabled: true })
        ));
        assert!(surface.spectrum_request().is_none());
        surface.spectrum_frame(spectrum::Frame {
            epoch: 1,
            sequence: 1,
            bands: Some([100; 31]),
        });
        let paint = |surface: &Surface| {
            let mut im = RgbImage::new(10, 10);
            surface.spectrum.paint(
                &mut im,
                (0, 0, 10, 10),
                settings::InfobarBackground::Spectrogram,
            );
            im
        };
        let before = paint(&surface);
        let mut snapshot = surface.snapshot.clone().unwrap();
        snapshot.paused = true;
        snapshot.revision += 1;
        surface.update(snapshot_update(snapshot.clone()));
        assert!(surface.spectrum_request().is_none());
        surface.spectrum_frame(spectrum::Frame {
            epoch: 1,
            sequence: 2,
            bands: Some([255; 31]),
        });
        assert_eq!(paint(&surface), before);
        snapshot.role = furumi_control_protocol::Role::Control;
        snapshot.revision += 1;
        surface.update(snapshot_update(snapshot.clone()));
        assert!(matches!(
            surface.spectrum_request(),
            Some(ClientMessage::SubscribeSpectrum { enabled: false })
        ));
        assert_eq!(paint(&surface), RgbImage::new(10, 10));
        snapshot.role = furumi_control_protocol::Role::Active;
        snapshot.paused = false;
        snapshot.spectrum_supported = false;
        snapshot.revision += 1;
        surface.update(snapshot_update(snapshot));
        assert!(
            surface.spectrum_request().is_none(),
            "legacy servers must receive no unknown subscription variant"
        );
        surface.disconnect();
        assert!(!surface.spectrum_subscribed);
    }

    #[test]
    fn spectrum_frames_only_update_infobar_not_key_images() {
        let mut surface = spectrum_surface();
        for slot in 0..8 {
            surface.host_event(event("willAppear", slot));
        }
        surface.images().unwrap();
        assert!(!surface.keys_dirty);
        surface.spectrum_frame(spectrum::Frame {
            epoch: 1,
            sequence: 1,
            bands: Some([255; 31]),
        });
        let images = surface.images().unwrap();
        assert!(!images.is_empty());
        assert!(images.iter().all(|message| message["context"] == "infobar"));
        assert!(!surface.keys_dirty);
    }

    fn snapshot_update(snapshot: Snapshot) -> client::Update {
        client::Update::Message(Box::new(ServerMessage::Snapshot {
            snapshot: Box::new(snapshot),
        }))
    }

    fn cover_snapshot(key: &str, artwork_id: &str, revision: u64) -> Snapshot {
        let mut s = preview::fixture();
        s.revision = revision;
        let track = s.track.as_mut().unwrap();
        track.key = key.into();
        track.artwork_id = Some(artwork_id.into());
        s
    }

    fn art_request(surface: &mut Surface) -> (String, String) {
        let Some(ClientMessage::Command {
            id,
            command:
                Command::Artwork {
                    artwork_id,
                    federation: true,
                },
        }) = surface.artwork_request(Instant::now())
        else {
            panic!("visible cover should issue one federation-enabled request")
        };
        (id, artwork_id)
    }

    #[test]
    fn mosaic_repaints_four_keys_on_motion_and_sleeps_outside_player() {
        let mut s = Surface::new();
        s.preferences.album_art_2x2 = true;
        s.preferences.animate_album_art = true;
        s.update(snapshot_update(cover_snapshot("A", "art-A", 1)));
        for slot in 0..8 {
            s.host_event(event("willAppear", slot));
        }
        let (id, artwork_id) = art_request(&mut s);
        let art = artwork::PreparedArt::new(RgbImage::from_fn(160, 160, |x, y| {
            image::Rgb([x as u8, y as u8, 100])
        }));
        let at = art.since;
        s.artwork.complete(&id, &artwork_id, Some(art));
        assert_eq!(s.images_at(at).unwrap().len(), 8);
        assert!(
            s.images_at(at + Duration::from_millis(50))
                .unwrap()
                .is_empty()
        );
        let frames = s.images_at(at + Duration::from_millis(500)).unwrap();
        let keys: Vec<_> = frames
            .iter()
            .map(|m| m["context"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["test-0", "test-1", "test-4", "test-5"]);
        let settings = |animate| {
            serde_json::from_value(json!({
                "event": "didReceiveGlobalSettings",
                "payload": {"settings": {"album_art_2x2": true, "animate_album_art": animate}}
            }))
            .unwrap()
        };
        s.host_event(settings(false));
        assert_eq!(
            s.images_at(at + Duration::from_millis(600)).unwrap().len(),
            4
        );
        assert!(
            s.images_at(at + Duration::from_millis(800))
                .unwrap()
                .is_empty()
        );
        s.host_event(settings(true));
        assert_eq!(
            s.images_at(at + Duration::from_millis(900)).unwrap().len(),
            4
        );
        assert!(s.artwork_request(at + Duration::from_secs(1)).is_none());
        s.host_event(serde_json::from_value(json!({
            "event": "didReceiveGlobalSettings",
            "payload": {"settings": {"album_art_2x2": true, "animate_album_art": true, "album_motion": "zoom"}}
        })).unwrap());
        assert_eq!(s.images_at(at + Duration::from_secs(1)).unwrap().len(), 4);
        assert!(
            s.images_at(at + Duration::from_millis(1050))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            s.images_at(at + Duration::from_millis(1500)).unwrap().len(),
            4
        );
        assert!(
            s.artwork_request(at + Duration::from_millis(1500))
                .is_none()
        );
        tap(&mut s, 0);
        s.images_at(at + Duration::from_millis(1600)).unwrap();
        assert!(s.images_at(at + Duration::from_secs(2)).unwrap().is_empty());
    }

    #[test]
    fn mosaic_cover_demand_includes_visible_previous_repeat_and_shuffle_keys() {
        for slot in [1, 4, 5] {
            let mut surface = Surface::new();
            surface.update(snapshot_update(cover_snapshot("A", "art-A", 1)));
            surface.host_event(event("willAppear", slot));
            assert!(surface.artwork_request(Instant::now()).is_none());
            surface.preferences.album_art_2x2 = true;
            assert_eq!(art_request(&mut surface).1, "art-A");
        }
    }

    #[test]
    fn artwork_fetch_requires_attached_player_cover_and_navigation_rechecks_after_snapshot() {
        let mut surface = Surface::new();
        surface.update(snapshot_update(cover_snapshot("A", "art-A", 1)));
        assert!(
            surface.artwork_request(Instant::now()).is_none(),
            "background plugin does not fetch"
        );
        surface.host_event(event("willAppear", 1));
        assert!(
            surface.artwork_request(Instant::now()).is_none(),
            "only key0 can demand a cover"
        );
        surface.host_event(event("willAppear", 0));
        surface.host_event(event("willAppear", 7));
        surface.host_event(event("keyDown", 0));
        surface.host_event(event("keyUp", 0));
        assert!(
            surface.artwork_request(Instant::now()).is_none(),
            "Functions does not fetch covers"
        );
        surface.host_event(event("keyDown", 7));
        surface.host_event(event("keyUp", 7));
        let (_, artwork_id) = art_request(&mut surface);
        assert_eq!(artwork_id, "art-A");
        assert!(
            surface.artwork_request(Instant::now()).is_none(),
            "one request per generation"
        );
        surface.host_event(event("willDisappear", 0));
        surface.update(snapshot_update(cover_snapshot("B", "art-B", 2)));
        assert!(
            surface.artwork_request(Instant::now()).is_none(),
            "hidden profile cannot request a new cover"
        );
        surface.host_event(event("willAppear", 0));
        let (_, artwork_id) = art_request(&mut surface);
        assert_eq!(artwork_id, "art-B");
    }

    #[test]
    fn late_a_reply_and_rejection_cannot_replace_new_a_after_a_b_a_navigation() {
        let mut surface = Surface::new();
        surface.host_event(event("willAppear", 0));
        surface.update(snapshot_update(cover_snapshot("A", "art-A", 1)));
        let (old_id, _) = art_request(&mut surface);
        let image = RgbImage::from_pixel(96, 96, image::Rgb([180, 30, 70]));
        let data = base64::engine::general_purpose::STANDARD.encode(render::png(&image).unwrap());
        let in_flight = surface
            .update(client::Update::Message(Box::new(ServerMessage::Artwork {
                id: old_id.clone(),
                artwork_id: "art-A".into(),
                png_base64: Some(data.clone()),
            })))
            .unwrap();
        surface.update(snapshot_update(cover_snapshot("B", "art-B", 2)));
        art_request(&mut surface);
        surface.update(snapshot_update(cover_snapshot("A", "art-A", 3)));
        let (new_id, _) = art_request(&mut surface);
        surface.cover_ready(in_flight.prepare());
        assert!(surface.artwork.image().is_none());
        let stale = surface.update(client::Update::Message(Box::new(ServerMessage::Artwork {
            id: old_id.clone(),
            artwork_id: "art-A".into(),
            png_base64: Some(data.clone()),
        })));
        assert!(stale.is_none());
        assert!(surface.artwork.image().is_none());
        assert!(surface.artwork.loading().is_some());
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id: old_id,
            accepted: false,
            error: Some("Old art expired".into()),
        })));
        assert!(surface.artwork.loading().is_some());
        assert!(surface.decks["deck-1"].notice.is_none());
        let cover = surface
            .update(client::Update::Message(Box::new(ServerMessage::Artwork {
                id: new_id,
                artwork_id: "art-A".into(),
                png_base64: Some(data),
            })))
            .unwrap();
        assert!(surface.artwork.image().is_none());
        surface.cover_ready(cover.prepare());
        assert_eq!(surface.artwork.image(), Some(&image));
    }

    #[test]
    fn artwork_rejection_is_terminal_and_never_cancels_pending_transport() {
        use furumi_control_protocol::Role;
        let mut surface = Surface::new();
        let mut s = cover_snapshot("A", "art-A", 1);
        s.role = Role::Control;
        surface.update(snapshot_update(s));
        surface.host_event(event("willAppear", 0));
        surface.host_event(event("willAppear", 2));
        let (id, _) = art_request(&mut surface);
        surface.host_event(event("keyDown", 2));
        assert!(
            surface.host_event(event("keyUp", 2)).is_some(),
            "transport remains usable during art loading"
        );
        assert!(surface.remote.waiting(surface.snapshot.as_ref()));
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id,
            accepted: false,
            error: Some("Art unavailable".into()),
        })));
        assert!(surface.remote.waiting(surface.snapshot.as_ref()));
        assert!(surface.decks["deck-1"].notice.is_none());
        assert!(surface.artwork_request(Instant::now()).is_none());
        assert!(surface.artwork.loading().is_none());
    }

    #[test]
    fn terminal_missing_cover_does_not_retry_on_each_playback_snapshot() {
        let mut surface = Surface::new();
        surface.host_event(event("willAppear", 0));
        surface.update(snapshot_update(cover_snapshot("A", "art-A", 1)));
        let (id, artwork_id) = art_request(&mut surface);
        surface.update(client::Update::Message(Box::new(ServerMessage::Artwork {
            id,
            artwork_id,
            png_base64: None,
        })));
        for revision in 2..8 {
            surface.update(snapshot_update(cover_snapshot("A", "art-A", revision)));
            assert!(surface.artwork_request(Instant::now()).is_none());
        }
        assert!(surface.artwork.image().is_none());
        assert!(surface.artwork.loading().is_none());
    }

    #[test]
    fn artwork_federation_flag_is_additive_and_defaults_to_local_only() {
        let old: Command =
            serde_json::from_value(json!({"type":"artwork","artwork_id":"art"})).unwrap();
        assert_eq!(
            old,
            Command::Artwork {
                artwork_id: "art".into(),
                federation: false
            }
        );
        assert!(
            serde_json::to_value(old)
                .unwrap()
                .get("federation")
                .is_none()
        );
        assert_eq!(
            serde_json::to_value(Command::Artwork {
                artwork_id: "art".into(),
                federation: true
            })
            .unwrap()["federation"],
            true
        );
    }

    #[test]
    fn offline_reconnect_attempts_do_not_close_functions() {
        let mut surface = Surface::new();
        surface.host_event(event("willAppear", 0));
        surface.host_event(event("keyDown", 0));
        surface.host_event(event("keyUp", 0));
        surface.update(client::Update::Disconnected);
        assert!(matches!(
            surface.decks["deck-1"].screen,
            model::Screen::Functions
        ));
        assert!(surface.artwork_request(Instant::now()).is_none());
    }

    #[test]
    fn remote_pending_is_global_across_decks_and_accepted_dispatch_does_not_release_it() {
        use furumi_control_protocol::{RemoteCommand, RemoteCommandState, Role};
        let mut surface = Surface::new();
        let mut snapshot = preview::fixture();
        snapshot.role = Role::Control;
        snapshot.active_device_id = Some("laptop".into());
        surface.update(snapshot_update(snapshot.clone()));
        for slot in 0..8 {
            surface.host_event(event("willAppear", slot));
        }
        let other = |kind: &str| {
            let mut e = event(kind, 2);
            e.device = "deck-2".into();
            e.context = "other-play".into();
            e
        };
        surface.host_event(other("willAppear"));
        // Capture a conflicting key before the first command is dispatched.
        surface.host_event(event("keyDown", 3));
        surface.host_event(other("keyDown"));
        let Some(ClientMessage::Command { id, .. }) = surface.host_event(other("keyUp")) else {
            panic!("first control command")
        };
        assert!(surface.host_event(event("keyUp", 3)).is_none());
        assert!(
            surface
                .decks
                .values()
                .all(|d| d.remote.waiting(surface.snapshot.as_ref()))
        );
        surface.update(client::Update::Message(Box::new(ServerMessage::Result {
            id,
            accepted: true,
            error: None,
        })));
        assert!(surface.remote.waiting(surface.snapshot.as_ref()));
        snapshot.revision = 2;
        surface.update(snapshot_update(snapshot.clone()));
        assert!(
            surface.remote.waiting(surface.snapshot.as_ref()),
            "idle snapshot queued before dispatch must not unlock"
        );
        snapshot.revision = 3;
        snapshot.remote_command = Some(RemoteCommand {
            id: 1,
            state: RemoteCommandState::Pending,
            error: None,
        });
        surface.update(snapshot_update(snapshot.clone()));
        surface.host_event(event("keyDown", 1));
        assert!(surface.host_event(event("keyUp", 1)).is_none());
        snapshot.revision = 4;
        snapshot.remote_command.as_mut().unwrap().state = RemoteCommandState::Confirmed;
        surface.update(snapshot_update(snapshot));
        assert!(!surface.remote.waiting(surface.snapshot.as_ref()));
        surface.host_event(event("keyDown", 1));
        assert!(surface.host_event(event("keyUp", 1)).is_some());
        surface.disconnect();
        assert!(!surface.remote.waiting(surface.snapshot.as_ref()));
    }

    #[test]
    fn additive_remote_status_field_keeps_legacy_local_snapshots_readable() {
        let mut value = serde_json::to_value(preview::fixture()).unwrap();
        value.as_object_mut().unwrap().remove("remote_command");
        let snapshot: Snapshot = serde_json::from_value(value).unwrap();
        assert!(snapshot.remote_command.is_none());
        assert!(
            serde_json::to_value(snapshot)
                .unwrap()
                .get("remote_command")
                .is_none()
        );
        assert_eq!(
            serde_json::to_value(preview::fixture()).unwrap()["remote_command"]["state"],
            "idle"
        );
    }
    #[test]
    fn host_screen_switch_and_paired_press_dispatch_a_single_command() {
        let mut surface = Surface::new();
        surface.update(client::Update::Message(Box::new(ServerMessage::Snapshot {
            snapshot: Box::new(preview::fixture()),
        })));
        for i in 0..8 {
            surface.host_event(event("willAppear", i));
        }
        surface.host_event(event("keyDown", 0));
        assert!(surface.host_event(event("keyUp", 0)).is_none());
        assert!(matches!(
            surface.decks["deck-1"].screen,
            model::Screen::Functions
        ));
        surface.host_event(event("keyDown", 1));
        assert!(surface.host_event(event("keyUp", 1)).is_none());
        assert!(matches!(
            surface.decks["deck-1"].screen,
            model::Screen::Devices { .. }
        ));
        surface.host_event(event("keyDown", 1));
        let message = surface.host_event(event("keyUp", 1));
        assert!(matches!(
            message,
            Some(ClientMessage::Command {
                command: Command::Transfer { .. },
                ..
            })
        ));
        assert!(surface.host_event(event("keyUp", 1)).is_none());
        surface.update(client::Update::Disconnected);
        assert!(surface.snapshot.is_none());
        assert!(surface.host_event(event("keyDown", 0)).is_none());
        assert!(surface.host_event(event("keyUp", 0)).is_none());
    }

    #[tokio::test]
    async fn websocket_host_authenticates_draws_native_images_and_controls_furumi() {
        use furumi_control_protocol::Discovery;
        use image::GenericImageView as _;
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        tokio::time::timeout(Duration::from_secs(10), async {
            let host_listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
            let api_listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
            let directory=tempfile::tempdir().unwrap();let discovery=directory.path().join("endpoint.json");
            let endpoint=Discovery{api_version:API_VERSION,port:api_listener.local_addr().unwrap().port(),token:"test-only-secret".into()};
            std::fs::write(&discovery,serde_json::to_vec(&endpoint).unwrap()).unwrap();
            let args=vec!["plugin".into(),"-port".into(),host_listener.local_addr().unwrap().port().to_string(),"-pluginUUID".into(),host::PLUGIN.into(),"-registerEvent".into(),"registerPlugin".into()];
            let plugin=tokio::spawn(async move{run_host(&args,Some(discovery)).await});
            let mut host=accept_async(host_listener.accept().await.unwrap().0).await.unwrap();
            let registration:Value=serde_json::from_slice(&host.next().await.unwrap().unwrap().into_data()).unwrap();
            assert_eq!(registration["event"],"registerPlugin");assert_eq!(registration["uuid"],host::PLUGIN);
            let mut api=accept_async(api_listener.accept().await.unwrap().0).await.unwrap();
            let auth:ClientMessage=serde_json::from_slice(&api.next().await.unwrap().unwrap().into_data()).unwrap();
            assert!(matches!(auth,ClientMessage::Authenticate{token,..} if token=="test-only-secret"));
            let mut snapshot=preview::fixture();snapshot.radio_picker_supported=false;snapshot.paused=true;
            api.send(Message::text(serde_json::to_string(&ServerMessage::Snapshot{snapshot:Box::new(snapshot.clone())}).unwrap())).await.unwrap();
            let key_context="fake-profile.cell.2";
            host.send(Message::text(json!({"event":"willAppear","action":host::CELL,"context":key_context,"device":"sd-FAKE","payload":{"controller":"Keypad","coordinates":{"row":0,"column":2}}}).to_string())).await.unwrap();
            host.send(Message::text(json!({"event":"willAppear","action":host::INFOBAR,"context":"fake-profile.infobar","device":"sd-FAKE","payload":{"controller":"Infobar","coordinates":{"row":0,"column":0}}}).to_string())).await.unwrap();
            let expected=render::data_uri(&render::bar(&Deck::default(),Some(&snapshot),Duration::ZERO,Duration::ZERO)).unwrap();
            let mut saw_key=false;
            loop {
                let message=host.next().await.unwrap().unwrap();
                if let Message::Text(text)=message {let event:Value=serde_json::from_str(&text).unwrap();
                    if event["context"]==key_context {let data=event["payload"]["image"].as_str().unwrap().split_once(',').unwrap().1;let bytes=base64::engine::general_purpose::STANDARD.decode(data).unwrap();assert_eq!(image::load_from_memory(&bytes).unwrap().dimensions(),(96,96));saw_key=true;}
                    if event["payload"]["image"]==expected {break;}
                }
            }
            assert!(saw_key);
            for kind in ["keyDown","keyUp"] {host.send(Message::text(json!({"event":kind,"context":key_context,"device":"sd-FAKE"}).to_string())).await.unwrap();}
            let command:ClientMessage=serde_json::from_slice(&api.next().await.unwrap().unwrap().into_data()).unwrap();
            assert!(matches!(command,ClientMessage::Command{command:Command::PlayPause,..}));
            host.send(Message::text(json!({"event":"didReceiveGlobalSettings","payload":{"settings":{"future":{"keep":42}}}}).to_string())).await.unwrap();
            for (action,context,patch) in [(host::CELL,key_context,json!({"album_art_2x2":true})),(host::INFOBAR,"fake-profile.infobar",json!({"invert_colors":true}))] {
                host.send(Message::text(json!({"event":"sendToPlugin","action":action,"context":context,"payload":{"event":"preferencesPatch","patch":patch}}).to_string())).await.unwrap();
            }
            let mut writes=Vec::new();while writes.len()<2 {let item=host.next().await.unwrap().unwrap();if let Message::Text(text)=item {let event:Value=serde_json::from_str(&text).unwrap();if event["event"]=="setGlobalSettings" {assert_eq!(event["context"],host::PLUGIN);writes.push(event["payload"].clone());}}}
            assert_eq!(writes[1]["album_art_2x2"],true);assert_eq!(writes[1]["invert_colors"],true);assert_eq!(writes[1]["future"]["keep"],42);
            for slot in [0,3] {
                host.send(Message::text(json!({"event":"willAppear","action":host::CELL,"context":format!("liked-cell-{slot}"),"device":"sd-FAKE","payload":{"controller":"Keypad","coordinates":{"row":0,"column":slot}}}).to_string())).await.unwrap();
            }
            for slot in [0,3] {for kind in ["keyDown","keyUp"] {host.send(Message::text(json!({"event":kind,"context":format!("liked-cell-{slot}"),"device":"sd-FAKE"}).to_string())).await.unwrap();}}
            let pick:ClientMessage=serde_json::from_slice(&api.next().await.unwrap().unwrap().into_data()).unwrap();
            let ClientMessage::Command{id,command:Command::PickLikedRadioSeed{..}}=pick else {panic!("first request chooses without searching")};
            let selected=ServerMessage::LikedRadioSeed{id,seed:furumi_control_protocol::LikedRadioSeed{key:"shown-seed".into(),title:"Shown title".into(),artist:"Shown artist".into()}};
            let selected_at=Instant::now();
            api.send(Message::text(serde_json::to_string(&ServerMessage::Snapshot{snapshot:Box::new(snapshot.clone())}).unwrap())).await.unwrap();
            api.send(Message::text(serde_json::to_string(&selected).unwrap())).await.unwrap();
            let early=tokio::time::timeout(Duration::from_millis(1900),async {loop {tokio::select! {message=api.next()=>return message,_=host.next()=>{}}}}).await;
            assert!(early.is_err(),"no search command during the preview");
            let next=loop {tokio::select! {message=api.next()=>break message,_=host.next()=>{}}};
            let command:ClientMessage=serde_json::from_slice(&next.unwrap().unwrap().into_data()).unwrap();
            assert!(selected_at.elapsed()>=liked_radio::PREVIEW_TIME);
            assert!(matches!(command,ClientMessage::Command{command:Command::StartLikedRadio{seed_key},..} if seed_key=="shown-seed"));
            host.close(None).await.unwrap();
            plugin.await.unwrap().unwrap();
        }).await.expect("mock host/API must finish without real configuration, peers or hardware");
    }
}
