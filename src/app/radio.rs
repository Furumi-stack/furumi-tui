//! One-shot similarity radio: collect the whole candidate set before replacing
//! the queue. It is independent of the user's search page and request sequence.
use std::sync::Arc;
use std::time::{Duration, Instant};

use furumi_control_protocol::{Radio as Status, RadioState};

use super::event::AppEvent;
use super::state::{AppState, SimilaritySearchHit};
use super::{Runtime, update};
use crate::library::models::TrackItem;

#[derive(Debug, Default)]
pub(super) struct Radio {
    pub status: Status,
    seed: String,
    owner: Option<String>,
    queue: Vec<String>,
    expected: Option<String>,
    expected_queue: Vec<String>,
    remote_baseline: Option<i64>,
    deadline: Option<Instant>,
}

fn identity(track: &TrackItem) -> String {
    track
        .content_id
        .clone()
        .unwrap_or_else(|| track.key().to_string())
}

fn queue_identity(state: &AppState) -> Vec<String> {
    state.player.queue.iter().map(identity).collect()
}

fn busy(state: &AppState) -> bool {
    matches!(
        state.radio.status.state,
        RadioState::Searching | RadioState::Starting
    )
}

pub(super) fn begin(state: &mut AppState) -> Result<TrackItem, String> {
    if busy(state) {
        return Err("Radio is already being prepared".into());
    }
    if !state.similarity.settings.enabled {
        return Err("Enable similarity search in Furumi Settings first".into());
    }
    let seed = state
        .player
        .current
        .clone()
        .ok_or("Play a music track before starting radio")?;
    if seed.is_podcast() {
        return Err("Similarity radio is available for music tracks only".into());
    }
    state.radio = Radio {
        status: Status {
            id: state.radio.status.id.wrapping_add(1),
            state: RadioState::Searching,
            error: None,
        },
        seed: identity(&seed),
        owner: state.device_playback.active_device_id.clone(),
        queue: queue_identity(state),
        expected: None,
        expected_queue: Vec::new(),
        remote_baseline: None,
        deadline: Some(Instant::now() + Duration::from_secs(95)),
    };
    Ok(seed)
}

pub(super) fn start(state: &mut AppState, runtime: &mut Runtime) -> Result<(), String> {
    let seed = begin(state)?;
    if let Some(previous) = runtime.radio_task.take() {
        previous.abort();
    }
    let id = state.radio.status.id;
    let (similarity, federation, library, tx) = (
        Arc::clone(&runtime.similarity),
        Arc::clone(&runtime.federation),
        Arc::clone(&runtime.library),
        runtime.event_tx.clone(),
    );
    let network = state.federation.settings.enabled && runtime.similarity.network_allowed();
    runtime.radio_task = Some(tokio::spawn(async move {
        let work = async move {
            let (local, query) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                // A controller's numeric row IDs are not the output's IDs.
                let local_seed = if seed.id >= 0 && seed.fed.is_none() { seed.id } else {
                    let content_id = seed.content_id.as_deref().ok_or_else(|| anyhow::anyhow!("Import and index this track locally before starting similarity radio"))?;
                    library.track_by_content_id(content_id)?.ok_or_else(|| anyhow::anyhow!("Import and index this track locally before starting similarity radio"))?.id
                };
                similarity.search_track(local_seed, 49)
            }).await.map_err(|error| format!("Radio search worker failed: {error}"))?
                .map_err(|error| format!("Radio search failed: {error:#}"))?;
            let mut hits: Vec<_> = local
                .into_iter()
                .map(|hit| SimilaritySearchHit::Local {
                    track: hit.track,
                    score: hit.score,
                    embedding_signature: hit.embedding_signature,
                })
                .collect();
            if network {
                // Await the full existing bounded fan-out, not its first answer.
                let remote = tokio::time::timeout(
                    Duration::from_secs(75),
                    federation.search_similar(query, 50),
                )
                .await;
                match remote {
                    Ok(Ok(remote)) => hits.extend(remote.tracks.into_iter().map(|hit| {
                        SimilaritySearchHit::Federated {
                            track: hit.track,
                            score: hit.score,
                            embedding_signature: hit.embedding_signature,
                        }
                    })),
                    _ if !hits.is_empty() => {
                        tracing::debug!("radio peer search unavailable; using local matches")
                    }
                    _ => {
                        return Err(
                            "No radio matches available; peer search failed or timed out".into(),
                        );
                    }
                }
            }
            Ok(hits)
        };
        let result = tokio::time::timeout(Duration::from_secs(90), work)
            .await
            .unwrap_or_else(|_| Err("Radio search timed out; existing queue was kept".into()));
        let _ = tx.send(AppEvent::RadioReady { id, result });
    }));
    Ok(())
}

/// Pure commit boundary: errors, stale generations and changed playback never
/// replace the user's queue. Ranking is shared with the TUI's similarity view.
pub(super) fn prepare(
    state: &mut AppState,
    id: u64,
    result: Result<Vec<SimilaritySearchHit>, String>,
) -> bool {
    if id != state.radio.status.id || state.radio.status.state != RadioState::Searching {
        return false;
    }
    if !seed_current(state) {
        fail(state, "Playback changed while radio was being prepared");
        return false;
    }
    if let Err(reason) = super::remote_playback::available(state) {
        fail(state, reason);
        return false;
    }
    let mut hits = match result {
        Ok(hits) => hits,
        Err(error) => {
            fail(state, &error);
            return false;
        }
    };
    super::rank_similarity_search_tracks(
        &mut hits,
        state.similarity.settings.max_tracks_per_artist,
    );
    let tracks: Vec<_> = hits
        .into_iter()
        .map(|hit| hit.track_item())
        .filter(|track| !track.is_podcast() && identity(track) != state.radio.seed)
        .collect();
    if tracks.is_empty() {
        fail(state, "No similar tracks found; existing queue was kept");
        return false;
    }
    state.radio.expected = Some(identity(&tracks[0]));
    state.radio.remote_baseline = state
        .radio
        .owner
        .as_ref()
        .and_then(|owner| state.device_playback.remote.get(owner))
        .map(|snapshot| snapshot.updated_at_ms);
    state.radio.status.state = RadioState::Starting;
    state.radio.deadline = Some(Instant::now() + Duration::from_secs(120));
    state.player.queue = tracks;
    state.player.queue_pos = 0;
    state.player.prefetched_pos = None;
    state.queue_tab.cursor = 0;
    update::on_new_queue(state);
    state.radio.expected_queue = queue_identity(state);
    true
}

pub(super) fn ready(
    state: &mut AppState,
    runtime: &mut Runtime,
    id: u64,
    result: Result<Vec<SimilaritySearchHit>, String>,
) {
    if prepare(state, id, result) {
        super::perform_effect(state, runtime, update::Effect::PlayCurrent);
    }
}

fn seed_current(state: &AppState) -> bool {
    state.player.current.as_ref().map(identity).as_ref() == Some(&state.radio.seed)
        && state.device_playback.active_device_id == state.radio.owner
        && queue_identity(state) == state.radio.queue
}

fn fail(state: &mut AppState, error: &str) {
    state.radio.status.state = RadioState::Failed;
    state.radio.status.error = Some(error.into());
    state.radio.deadline = None;
    state.status_message = Some(error.into());
}

pub(super) fn failed(state: &mut AppState, error: &str) {
    if state.radio.status.state == RadioState::Starting {
        fail(state, error);
    }
}

pub(super) fn started(state: &mut AppState) {
    if state.radio.status.state == RadioState::Starting
        && state.player.current.as_ref().map(identity) == state.radio.expected
        && state.player.playing
        && !state.player.paused
    {
        state.radio.status.state = RadioState::Playing;
        state.radio.deadline = None;
    }
}

pub(super) fn remote_started(state: &mut AppState, snapshot: &crate::devices::PlaybackSnapshot) {
    use crate::devices::PlaybackTrackExt as _;
    if state.radio.status.state == RadioState::Starting
        && snapshot.active
        && snapshot.state.playing
        && !snapshot.state.paused
        // The wire's playing flag is intent; advancing position confirms the
        // output passed source preparation, rather than merely accepting it.
        && snapshot.state.position_secs > 0.0
        && state.radio.remote_baseline.is_none_or(|baseline| snapshot.updated_at_ms > baseline)
        && Some(&snapshot.device_id) == state.radio.owner.as_ref()
        && snapshot.state.queue.iter().map(|track| identity(&track.to_track_item())).collect::<Vec<_>>() == state.radio.expected_queue
        && snapshot
            .state
            .queue
            .get(snapshot.state.queue_pos)
            .map(|track| identity(&track.to_track_item()))
            == state.radio.expected
    {
        state.radio.status.state = RadioState::Playing;
        state.radio.deadline = None;
    }
}

pub(super) fn tick(state: &mut AppState, runtime: &mut Runtime) {
    if !busy(state) {
        return;
    }
    if state.radio.status.state == RadioState::Searching && !seed_current(state) {
        fail(state, "Playback changed while radio was being prepared");
    } else if state.device_playback.active_device_id != state.radio.owner {
        fail(
            state,
            "Playback device changed while radio was being prepared",
        );
    } else if state
        .radio
        .deadline
        .is_some_and(|deadline| Instant::now() > deadline)
    {
        fail(state, "Radio preparation timed out");
    }
    if !busy(state)
        && let Some(task) = runtime.radio_task.take()
    {
        task.abort();
    }
}
