//! One-shot similarity radio: collect the whole candidate set before replacing
//! the queue. It is independent of the user's search page and request sequence.
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use furumi_control_protocol::{LikedRadioSeed, Radio as Status, RadioState};
use rand::seq::SliceRandom;

use super::event::AppEvent;
use super::state::{AppState, SimilaritySearchHit};
use super::{Runtime, update};
use crate::library::{LIKES_PLAYLIST_ID, Library, models::TrackItem};

#[derive(Debug, Default)]
pub(super) struct Radio {
    pub status: Status,
    seeds: HashSet<String>,
    from_likes: bool,
    original_track: Option<String>,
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

pub(super) enum Seed {
    Tracks(Vec<TrackItem>),
    Liked(Vec<String>),
}

pub(super) fn begin(
    state: &mut AppState,
    chosen: Option<Seed>,
    request_id: String,
) -> Result<Seed, String> {
    if busy(state) {
        return Err("Radio is already being prepared".into());
    }
    if !state.similarity.settings.enabled {
        return Err("Enable similarity search in Furumi Settings first".into());
    }
    let seed = if let Some(chosen) = chosen {
        chosen
    } else {
        let track = state
            .player
            .current
            .as_ref()
            .ok_or("Play a music track before starting radio")?;
        Seed::Tracks(vec![track.clone()])
    };
    let seeds: HashSet<_> = match &seed {
        Seed::Liked(keys) => keys.iter().cloned().collect(),
        Seed::Tracks(tracks) => {
            if tracks.iter().any(TrackItem::is_podcast) {
                return Err("Similarity radio is available for music tracks only".into());
            }
            tracks.iter().map(identity).collect()
        }
    };
    if seeds.is_empty() {
        return Err("Select at least one track".into());
    }
    state.radio = Radio {
        status: Status {
            id: state.radio.status.id.wrapping_add(1),
            state: RadioState::Searching,
            error: None,
            request_id: Some(request_id),
        },
        seeds,
        from_likes: matches!(seed, Seed::Liked(_)),
        original_track: state.player.current.as_ref().map(identity),
        owner: state.device_playback.active_device_id.clone(),
        queue: queue_identity(state),
        expected: None,
        expected_queue: Vec::new(),
        remote_baseline: None,
        deadline: Some(Instant::now() + Duration::from_secs(95)),
    };
    Ok(seed)
}

// A controller's numeric row IDs are not the output's IDs.
fn local_id(library: &Library, track: &TrackItem) -> anyhow::Result<Option<i64>> {
    if track.id >= 0 && track.fed.is_none() && !track.is_podcast() {
        return Ok(Some(track.id));
    }
    match super::state::track_content_id(track) {
        Some(content_id) => library.track_id_by_content_id(&content_id),
        None => Ok(None),
    }
}

fn choose_liked(
    library: &Library,
    profile: Option<&str>,
    exclude: Option<&str>,
) -> anyhow::Result<LikedRadioSeed> {
    let previous: Vec<_> = exclude.map(str::to_owned).into_iter().collect();
    let (track, _) = draw_likes(library, profile, &[], &previous, 1)?
        .pop()
        .context("No liked tracks in the local similarity index")?;
    Ok(seed_card(&track))
}

fn seed_card(track: &TrackItem) -> LikedRadioSeed {
    LikedRadioSeed {
        key: identity(track),
        artist: track.artist_line(),
        title: track.title.clone(),
    }
}

fn draw_likes(
    library: &Library,
    profile: Option<&str>,
    pinned: &[String],
    previous: &[String],
    count: usize,
) -> anyhow::Result<Vec<(TrackItem, i64)>> {
    let mut tracks = library.playlist(LIKES_PLAYLIST_ID)?.tracks;
    anyhow::ensure!(!tracks.is_empty(), "Like a track first");
    let profile = profile.context("No similarity index is ready yet")?;
    tracks.shuffle(&mut rand::rng());
    // Stable partition keeps a random ordering within fresh and fallback choices.
    let (fresh, fallback): (Vec<_>, _) = tracks
        .into_iter()
        .partition(|t| !previous.contains(&identity(t)));

    let mut seen: HashSet<_> = pinned.iter().cloned().collect();
    let mut picked = Vec::new();
    for track in fresh.into_iter().chain(fallback) {
        if picked.len() == count {
            break;
        }
        if !seen.insert(identity(&track)) || track.is_podcast() {
            continue;
        }
        let Some(id) = local_id(library, &track)? else {
            continue;
        };
        if library.similarity_embedding(id, profile)?.is_some() {
            picked.push((track, id));
        }
    }
    anyhow::ensure!(
        !picked.is_empty() || !pinned.is_empty(),
        "No liked tracks in the local similarity index"
    );
    Ok(picked)
}

pub(crate) fn pick_grid(
    library: &Library,
    profile: &str,
    pinned: &[String],
    previous: &[String],
) -> anyhow::Result<Vec<furumi_control_protocol::RadioChoice>> {
    anyhow::ensure!(
        pinned.len() + previous.len() <= furumi_control_protocol::RADIO_SLOTS,
        "Too many radio slots"
    );
    let tracks = draw_likes(
        library,
        Some(profile),
        pinned,
        previous,
        furumi_control_protocol::RADIO_SLOTS - pinned.len(),
    )?;
    Ok(tracks
        .into_iter()
        .map(|(track, id)| {
            // Use the resolved local release even for a like synced from another device.
            let cover = track
                .cover_path
                .clone()
                .or_else(|| library.tracks_by_ids(&[id]).ok()?.pop()?.cover_path);
            furumi_control_protocol::RadioChoice {
                seed: seed_card(&track),
                cover_rgb_base64: cover.and_then(|p| crate::control::radio_cover(p.as_ref()).ok()),
            }
        })
        .collect())
}

// Rerolls may supersede only their own unfinished liked-radio search. Once
// the queue has committed, ordinary playback owns it.
pub(super) fn supersede(state: &mut AppState, request_id: &str) -> bool {
    if state.radio.from_likes
        && state.radio.status.state == RadioState::Searching
        && state.radio.status.request_id.as_deref() == Some(request_id)
    {
        state.radio.status.state = RadioState::Idle;
        state.radio.deadline = None;
        return true;
    }
    false
}

pub(super) fn pick_liked(
    state: &mut AppState,
    runtime: &mut Runtime,
    exclude: Option<String>,
    replace_request_id: Option<String>,
    reply: crate::control::ReplySender,
) {
    if replace_request_id
        .as_deref()
        .is_some_and(|id| supersede(state, id))
        && let Some(previous) = runtime.radio_task.take()
    {
        previous.abort();
    }
    if busy(state) {
        let _ = reply.send(Err("Radio is already being prepared".into()));
        return;
    }
    if !state.similarity.settings.enabled {
        let _ = reply.send(Err(
            "Enable similarity search in Furumi Settings first".into()
        ));
        return;
    }
    let library = Arc::clone(&runtime.library);
    let profile = runtime.similarity.status().active_profile;
    tokio::task::spawn_blocking(move || {
        let result = choose_liked(&library, profile.as_deref(), exclude.as_deref())
            .map(crate::control::Reply::LikedRadioSeed)
            .map_err(super::err_string);
        let _ = reply.send(result);
    });
}

fn liked_track_id(library: &Library, likes: &[TrackItem], key: &str) -> anyhow::Result<i64> {
    let track = likes
        .iter()
        .find(|track| identity(track) == key)
        .context("This track is no longer liked")?;
    local_id(library, track)?.context("This liked track is no longer available locally")
}

pub(super) fn start(
    state: &mut AppState,
    runtime: &mut Runtime,
    chosen: Option<Seed>,
    request_id: String,
) -> Result<(), String> {
    let seed = begin(state, chosen, request_id)?;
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
                let ids: Vec<_> = match seed {
                    Seed::Tracks(tracks) => tracks
                        .iter()
                        .map(|track| {
                            local_id(&library, track)?
                                .context("Import and index each selected track locally")
                        })
                        .collect::<anyhow::Result<_>>()?,
                    Seed::Liked(keys) => {
                        let likes = library.playlist(LIKES_PLAYLIST_ID)?.tracks;
                        keys.iter()
                            .map(|key| liked_track_id(&library, &likes, key))
                            .collect::<anyhow::Result<_>>()?
                    }
                };
                similarity.search_tracks(&ids, 49)
            })
            .await
            .map_err(|error| format!("Radio search worker failed: {error}"))?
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
    if !playback_unchanged(state) {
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
    hits.retain(|hit| !state.radio.seeds.contains(&hit.content_key()));
    super::rank_similarity_search_tracks(
        &mut hits,
        state.similarity.settings.max_tracks_per_artist,
    );
    let tracks: Vec<_> = hits
        .into_iter()
        .map(|hit| hit.track_item())
        .filter(|track| !track.is_podcast() && !state.radio.seeds.contains(&identity(track)))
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
    if state
        .track_selection
        .is_active_for(&super::state::TrackSelectionScope::Queue)
    {
        state.track_selection.clear();
    }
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

fn playback_unchanged(state: &AppState) -> bool {
    state.player.current.as_ref().map(identity) == state.radio.original_track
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
    if state.radio.status.state == RadioState::Searching && !playback_unchanged(state) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_only_indexed_likes_and_rechecks_the_exact_choice_on_start() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.sqlite3");
        let library = Library::open(&path).unwrap();
        assert!(choose_liked(&library, None, None).is_err());
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute("INSERT INTO releases (id, title) VALUES (1, 'Album')", [])
            .unwrap();
        for id in 1..=4 {
            db.execute("INSERT INTO tracks (id, title, release_id, file_path, content_id) VALUES (?1, ?2, 1, ?2, ?3)",
                rusqlite::params![id, format!("Song {id}"), format!("b3:{id:064x}")]).unwrap();
        }
        drop(db);
        library.set_synced_like(1, true, 1).unwrap();
        library.set_synced_like(3, true, 2).unwrap(); // No embedding for this track.
        let profile = "test-profile";
        library
            .ensure_similarity_profile(profile, "model", "1", "hash", "test", 1280)
            .unwrap();
        assert!(choose_liked(&library, Some(profile), None).is_err());
        let mut vector = vec![0.0; 1280];
        vector[0] = 1.0;
        for track in library.pending_similarity_tracks(profile).unwrap() {
            if track.id != 3 {
                library
                    .store_similarity_embedding(&track, profile, &vector)
                    .unwrap();
            }
        }
        let first = choose_liked(&library, Some(profile), None).unwrap();
        assert_eq!(first.title, "Song 1");
        assert_eq!(
            choose_liked(&library, Some(profile), Some(&first.key)).unwrap(),
            first
        );

        // A liked entry learned from another device can use a local embedding
        // by content ID even before the library has reconciled the like rows.
        let remote_like = crate::federation::FedTrack {
            item_id: "peer-track".into(),
            owner: "peer".into(),
            own: false,
            title: "Remote title".into(),
            artist_names: vec!["Artist".into()],
            featured_artist_names: vec![],
            content_id: Some(format!("b3:{:064x}", 2)),
            release_title: None,
            year: None,
            duration_seconds: None,
            track_number: None,
            disc_number: None,
        };
        library.upsert_synced_fed_like(&remote_like, 3).unwrap();
        let second = choose_liked(&library, Some(profile), Some(&first.key)).unwrap();
        assert_eq!(second.title, remote_like.title);
        assert_eq!(second.artist, "Artist");
        assert_eq!(
            liked_track_id(
                &library,
                &library.playlist(LIKES_PLAYLIST_ID).unwrap().tracks,
                &second.key
            )
            .unwrap(),
            2
        );
        assert_eq!(
            choose_liked(&library, Some(profile), Some(&second.key)).unwrap(),
            first
        );
        let art = directory.path().join("cover.png");
        image::RgbImage::from_pixel(32, 24, image::Rgb([7, 85, 100]))
            .save(&art)
            .unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute(
            "UPDATE releases SET cover_path = ?1 WHERE id = 1",
            [art.to_str().unwrap()],
        )
        .unwrap();
        let grid = pick_grid(&library, profile, &[], &[]).unwrap();
        assert_eq!(grid.len(), 2);
        let keys: HashSet<_> = grid.iter().map(|c| c.seed.key.clone()).collect();
        assert_eq!(keys.len(), 2);
        for card in grid {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(card.cover_rgb_base64.unwrap())
                .unwrap();
            assert_eq!(bytes.len(), 96 * 96 * 3);
            assert_eq!(&bytes[..3], &[7, 85, 100]);
        }
        let reroll = pick_grid(
            &library,
            profile,
            std::slice::from_ref(&first.key),
            std::slice::from_ref(&second.key),
        )
        .unwrap();
        assert_eq!(reroll.len(), 1);
        assert_eq!(reroll[0].seed, second);
        library.remove_fed_like_by_content_id(&second.key).unwrap();
        assert!(
            liked_track_id(
                &library,
                &library.playlist(LIKES_PLAYLIST_ID).unwrap().tracks,
                &second.key
            )
            .is_err()
        );
        assert_eq!(
            liked_track_id(
                &library,
                &library.playlist(LIKES_PLAYLIST_ID).unwrap().tracks,
                &first.key
            )
            .unwrap(),
            1
        );
    }
}
