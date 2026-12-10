//! Pure control snapshots and routing into the ordinary playback runtime.
use furumi_control_protocol::{API_VERSION, Command, Device, Repeat, Role, Snapshot, Track};

use super::action::Action;
use super::state::{self, AppState, DevicePlaybackRole};
use super::{Runtime, perform_effect, update};

pub(crate) fn published(state: &AppState, revision: u64) -> crate::control::Published {
    let now = state::unix_time_ms();
    let current = state.player.current.as_ref();
    let artwork = crate::control::art::Source::current(state);
    let track = current.map(|track| Track {
        key: track.key().to_string(),
        title: track.title.clone(),
        artist: track.artist_line(),
        album: track.release_title.clone(),
        year: track.release_year,
        liked: super::likes::status(state, track),
        artwork_id: artwork.id(&track.key().to_string()),
    });
    let has_episodes = state.player.queue.iter().any(|track| track.is_podcast())
        || current.is_some_and(|track| track.is_podcast());
    let mut devices = Vec::new();
    if let Some(status) = &state.federation.devices {
        for device in status.devices.iter().filter(|device| !device.revoked) {
            let is_self =
                device.is_self || device.device_id == state.device_playback.self_device_id;
            let online = state::device_status_online(state, device, now);
            let reason = if state.device_playback.role == DevicePlaybackRole::Jam {
                Some("leave the current Jam before switching personal devices")
            } else if !online {
                Some("device is offline")
            } else if !is_self
                && has_episodes
                && !music_dht::device_sync::supports_podcasts(device.protocol_version)
            {
                Some("this device does not support podcast queues")
            } else {
                None
            };
            devices.push(Device {
                id: device.device_id.clone(),
                name: state::device_display_name(device),
                is_self,
                active: state.device_playback.active_device_id.as_deref()
                    == Some(&device.device_id),
                online,
                can_transfer: reason.is_none(),
                unavailable_reason: reason.map(str::to_owned),
            });
        }
    }
    if !devices.iter().any(|device| device.is_self) {
        let jam = state.device_playback.role == DevicePlaybackRole::Jam;
        devices.push(Device {
            id: state.device_playback.self_device_id.clone(),
            name: state.device_playback.self_device_name.clone(),
            is_self: true,
            active: state.device_playback.is_audio_owner(),
            online: true,
            can_transfer: !jam,
            unavailable_reason: jam
                .then(|| "leave the current Jam before switching personal devices".into()),
        });
    }
    devices.sort_by(|a, b| {
        b.is_self
            .cmp(&a.is_self)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    crate::control::Published {
        snapshot: Snapshot {
            api_version: API_VERSION,
            spectrum_supported: true,
            liked_radio_supported: true,
            radio_picker_supported: true,
            revision,
            updated_at_ms: now.max(0) as u64,
            role: match state.device_playback.role {
                DevicePlaybackRole::Active => Role::Active,
                DevicePlaybackRole::Control => Role::Control,
                DevicePlaybackRole::Jam => Role::Jam,
            },
            self_device_id: state.device_playback.self_device_id.clone(),
            active_device_id: state.device_playback.active_device_id.clone(),
            active_device_name: state.device_playback.active_device_name.clone(),
            playing: state.player.playing,
            paused: state.player.paused,
            position_secs: finite(state.player.position_secs),
            duration_secs: current
                .map(|track| finite(track.duration_seconds))
                .unwrap_or(0.0),
            volume: state.player.volume,
            shuffle: state.player.shuffle,
            repeat: match state.player.repeat {
                state::RepeatMode::Off => Repeat::Off,
                state::RepeatMode::All => Repeat::All,
                state::RepeatMode::One => Repeat::One,
            },
            remote_command: Some(state.device_playback.control.status.clone()),
            radio: state.radio.status.clone(),
            track,
            devices,
        },
        radio_profile: if state.similarity.settings.enabled {
            state
                .similarity
                .status
                .active_profile
                .clone()
                .ok_or("No similarity index is ready yet")
        } else {
            Err("Enable similarity search in Furumi Settings first")
        },
        artwork,
    }
}

fn finite(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Share the visualizer's existing sample, even when the fullscreen view is
/// closed. A pause freezes the waterfall. Losing the local output clears it.
pub(crate) fn publish_spectrum(
    spectrum: &mut crate::control::Spectrum,
    state: &AppState,
    sampled_at: Option<std::time::Instant>,
    preparing: bool,
    output_playing: bool,
) {
    if preparing || !crate::visualizer::status::visible(state) {
        spectrum.clear();
    } else if let Some(at) = sampled_at
        && !state.player.paused
        && output_playing
    {
        spectrum.sample(at, &state.player.audio_analysis.spectrum);
    }
}

pub(super) enum Intent {
    Action(Action),
    Transfer(Device),
    Radio,
    PickLikedRadioSeed {
        exclude: Option<String>,
        replace_request_id: Option<String>,
    },
    StartLikedRadio {
        seed_keys: Vec<String>,
    },
    SetLiked {
        track: Box<crate::federation::FedTrack>,
        liked: bool,
    },
}

pub(super) fn intent(state: &AppState, command: Command) -> Result<Intent, String> {
    if !matches!(
        command,
        Command::Transfer { .. }
            | Command::Artwork { .. }
            | Command::SetLiked { .. }
            | Command::RadioChoices { .. }
            | Command::PickLikedRadioSeed { .. }
    ) {
        super::remote_playback::available(state)?;
    }
    Ok(match command {
        Command::PlayPause => {
            if state.player.current.is_none() && state.player.queue.is_empty() {
                return Err("nothing queued".into());
            }
            Intent::Action(Action::PlayPause)
        }
        Command::Next => Intent::Action(Action::NextTrack),
        Command::Previous => Intent::Action(Action::PrevTrack),
        Command::VolumeUp => Intent::Action(Action::VolumeUp),
        Command::VolumeDown => Intent::Action(Action::VolumeDown),
        Command::ToggleShuffle => Intent::Action(Action::ToggleShuffle),
        Command::CycleRepeat => Intent::Action(Action::CycleRepeat),
        Command::StartRadio => Intent::Radio,
        Command::PickLikedRadioSeed {
            exclude,
            replace_request_id,
        } => Intent::PickLikedRadioSeed {
            exclude,
            replace_request_id,
        },
        Command::StartLikedRadio { seed_key } => Intent::StartLikedRadio {
            seed_keys: vec![seed_key],
        },
        Command::StartRadioMix { seed_keys } => {
            if !(1..=furumi_control_protocol::RADIO_SLOTS).contains(&seed_keys.len()) {
                return Err("Select one to four liked tracks".into());
            }
            Intent::StartLikedRadio { seed_keys }
        }
        Command::SetLiked { track_key, liked } => Intent::SetLiked {
            track: Box::new(super::likes::target(state, &track_key)?),
            liked,
        },
        Command::Seek { seconds } => {
            if state.player.current.is_none() {
                return Err("nothing playing".into());
            }
            if seconds.unsigned_abs() > 86_400 {
                return Err("seek exceeds one day".into());
            }
            if seconds >= 0 {
                Intent::Action(Action::SeekForward {
                    seconds: seconds as u32,
                })
            } else {
                Intent::Action(Action::SeekBackward {
                    seconds: seconds.unsigned_abs() as u32,
                })
            }
        }
        Command::Transfer { device_id } => {
            let device = published(state, 0)
                .snapshot
                .devices
                .into_iter()
                .find(|device| device.id == device_id)
                .ok_or_else(|| "unknown or revoked device".to_owned())?;
            if !device.can_transfer {
                return Err(device
                    .unavailable_reason
                    .unwrap_or_else(|| "device unavailable".into()));
            }
            Intent::Transfer(device)
        }
        Command::Artwork { .. } | Command::RadioChoices { .. } => {
            return Err("image requests belong to the control service".into());
        }
    })
}

pub(super) fn dispatch(
    state: &mut AppState,
    runtime: &mut Runtime,
    request: crate::control::Request,
) {
    if matches!(request.command, Command::Seek { .. })
        && !state.device_playback.is_control()
        && let Some(reason) = super::podcast_runtime::seek_refusal(state, runtime)
    {
        let _ = request.reply.send(Err(reason));
        return;
    }
    let result = match intent(state, request.command) {
        Err(error) => Err(error),
        Ok(Intent::SetLiked { track, liked }) => {
            super::likes::set(runtime, *track, liked, request.reply);
            return;
        }
        Ok(Intent::Radio) => super::radio::start(state, runtime, None, request.id),
        Ok(Intent::PickLikedRadioSeed {
            exclude,
            replace_request_id,
        }) => {
            super::radio::pick_liked(state, runtime, exclude, replace_request_id, request.reply);
            return;
        }
        Ok(Intent::StartLikedRadio { seed_keys }) => super::radio::start(
            state,
            runtime,
            Some(super::radio::Seed::Liked(seed_keys)),
            request.id,
        ),
        Ok(Intent::Action(action)) => {
            // Same state transitions, remote targeting and podcast checks as media keys.
            let id = state.device_playback.control.status.id;
            if let Some(effect) = update(state, action) {
                perform_effect(state, runtime, effect);
            }
            if state.device_playback.role == DevicePlaybackRole::Control
                && state.device_playback.control.status.id == id
            {
                Err(state
                    .status_message
                    .clone()
                    .unwrap_or_else(|| "No playback change to send".into()))
            } else {
                Ok(())
            }
        }
        Ok(Intent::Transfer(device)) if device.active => Ok(()),
        Ok(Intent::Transfer(device)) => {
            if device.is_self {
                super::transfer_active_to_this_device_inner(state, runtime, true);
            } else {
                super::transfer_active_to_remote_device(
                    state,
                    runtime,
                    device.id.clone(),
                    device.name,
                );
            }
            if state.device_playback.active_device_id.as_ref() == Some(&device.id) {
                Ok(())
            } else {
                Err(state
                    .status_message
                    .clone()
                    .unwrap_or_else(|| "handoff failed".into()))
            }
        }
    };
    let _ = request
        .reply
        .send(result.map(|()| crate::control::Reply::Done));
}
