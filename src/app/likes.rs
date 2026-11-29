//! Personal library likes shared by the TUI and local control surfaces.
use std::collections::HashSet;

use anyhow::{Result, ensure};
use tokio::sync::mpsc;

use super::event::AppEvent;
use super::state::{self, AppState};
use super::{Runtime, err_string, update};
use crate::devices::DeviceSync;
use crate::federation::FedTrack;
use crate::library::{Library, models::TrackItem};

#[derive(Debug)]
pub(crate) struct LikeIds {
    pub local: HashSet<String>,
    pub federated: HashSet<String>,
}

impl LikeIds {
    fn load(library: &Library) -> Result<Self> {
        Ok(Self {
            local: library.liked_content_ids()?.into_iter().collect(),
            federated: library.fed_like_ids()?.into_iter().collect(),
        })
    }

    fn contains(&self, track: &FedTrack) -> bool {
        self.federated.contains(&track.item_id)
            || track
                .content_id
                .as_ref()
                .is_some_and(|id| self.local.contains(id) || self.federated.contains(id))
    }
}

// Serialize library reads and edits from the keyboard and control clients.
// In particular, old federated entries without a content ID have only a local
// toggle operation and cannot be changed by a trusted-device sync.
pub(super) fn in_background(
    runtime: &Runtime,
    work: impl FnOnce(&Library, &DeviceSync, &mpsc::UnboundedSender<AppEvent>) + Send + 'static,
) {
    let (library, devices, tx, gate) = (
        runtime.library.clone(),
        runtime.devices.clone(),
        runtime.event_tx.clone(),
        runtime.like_io.clone(),
    );
    tokio::task::spawn_blocking(move || {
        let _guard = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        work(&library, &devices, &tx);
    });
}

pub(super) fn reload(library: &Library, tx: &mpsc::UnboundedSender<AppEvent>) {
    let _ = tx.send(AppEvent::LikesLoaded(
        LikeIds::load(library).map_err(err_string),
    ));
}

pub(super) fn status(state: &AppState, track: &TrackItem) -> Option<bool> {
    let identifiable = state::track_content_id(track).is_some()
        || track
            .fed
            .as_ref()
            .is_some_and(|fed| !fed.item_id.is_empty());
    (state.likes_ready && !track.is_podcast() && identifiable).then(|| state.track_liked(track))
}

pub(super) fn target(state: &AppState, key: &str) -> Result<FedTrack, String> {
    let track = state
        .player
        .current
        .as_ref()
        .filter(|track| track.key().to_string() == key)
        .ok_or("Track is no longer current")?;
    status(state, track).ok_or("Likes are unavailable for this track")?;
    let mut fed = update::fed_track_for_download(track).ok_or("Track has no music identity")?;
    fed.content_id = state::track_content_id(track);
    if fed.item_id.is_empty() {
        // A controller may only know the content hash and the owner's playback
        // metadata. Keep distinct playlist entries and resolve by hash on play.
        fed.item_id = fed
            .content_id
            .clone()
            .ok_or("Track has no music identity")?;
    }
    Ok(fed)
}

pub(super) fn set(
    runtime: &Runtime,
    track: FedTrack,
    liked: bool,
    reply: crate::control::ReplySender,
) {
    in_background(runtime, move |library, devices, tx| {
        let write = set_in_library(library, devices, &track, liked, tx).map_err(err_string);
        // Refresh both kinds of markers even after a partial storage failure.
        // Only confirm a state that the library can actually read back.
        let ids = LikeIds::load(library).map_err(err_string);
        let saved = match &ids {
            Ok(ids) if ids.contains(&track) == liked => Ok(()),
            Ok(_) => Err("Liked state changed during the update".into()),
            Err(error) => Err(error.clone()),
        };
        let _ = tx.send(AppEvent::LikesLoaded(ids));
        let _ = reply.send(write.and(saved).map(|()| crate::control::Reply::Done));
    });
}

fn set_in_library(
    library: &Library,
    devices: &DeviceSync,
    track: &FedTrack,
    liked: bool,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> Result<()> {
    let previous = LikeIds::load(library)?;
    if previous.contains(track) == liked {
        return Ok(());
    }
    let event = if let Some(id) = &track.content_id
        && library.track_id_by_content_id(id)?.is_some()
    {
        // This absolute sync operation also updates the local library offline.
        devices.record_content_like(id, liked)?;
        if !liked && previous.federated.contains(id) {
            library.remove_fed_like_by_content_id(id)?;
        }
        AppEvent::LikeToggled {
            content_id: id.clone(),
            liked,
        }
    } else {
        if track.content_id.is_some() {
            devices.record_fed_like(track, liked)?;
        } else {
            // Keyboard and control requests share the library's item-ID-only toggle.
            ensure!(
                library.toggle_fed_like(track)? == liked,
                "Liked state changed during the update"
            );
        }
        AppEvent::FedLikeToggled {
            item_id: track.item_id.clone(),
            content_id: track.content_id.clone(),
            liked,
        }
    };
    // A federated like saved before its hash was known can still have a
    // separate item-ID-only row. Remove that old identity as well.
    if !liked
        && let Some(id) = &track.content_id
        && previous.federated.contains(&track.item_id)
        && !previous.federated.contains(id)
        && library.fed_like_ids()?.contains(&track.item_id)
    {
        ensure!(
            !library.toggle_fed_like(track)?,
            "Liked state changed during the update"
        );
    }
    let _ = tx.send(event);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn explicit_sets_are_idempotent_in_local_federated_and_legacy_libraries() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("library.sqlite3");
        let library = Arc::new(Library::open(&path).unwrap());
        let devices = DeviceSync::with_test_library(library.clone());
        let (tx, mut events) = mpsc::unbounded_channel();
        let local_id = format!("b3:{:064x}", 1);
        let remote_id = format!("b3:{:064x}", 2);
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute("INSERT INTO releases (id, title) VALUES (1, 'Test')", [])
            .unwrap();
        db.execute("INSERT INTO tracks (title, release_id, file_path, content_id) VALUES ('One', 1, 'one.wav', ?1)", [&local_id]).unwrap();
        drop(db);

        for (key, content_id) in [
            (local_id.clone(), Some(local_id.clone())),
            (remote_id.clone(), Some(remote_id.clone())),
            ("legacy-item".into(), None),
        ] {
            let track = FedTrack {
                item_id: key,
                content_id,
                owner: String::new(),
                own: false,
                title: "Track".into(),
                artist_names: vec!["Artist".into()],
                featured_artist_names: vec![],
                release_title: None,
                year: None,
                duration_seconds: None,
                track_number: None,
                disc_number: None,
            };
            for liked in [true, false] {
                set_in_library(&library, &devices, &track, liked, &tx).unwrap();
                let event = events.try_recv().unwrap();
                if track.content_id.as_ref() == Some(&local_id) {
                    assert!(
                        matches!(event, AppEvent::LikeToggled { liked: actual, .. } if actual == liked)
                    );
                } else {
                    assert!(
                        matches!(event, AppEvent::FedLikeToggled { liked: actual, .. } if actual == liked)
                    );
                }
                set_in_library(&library, &devices, &track, liked, &tx).unwrap();
                assert!(
                    events.try_recv().is_err(),
                    "a retry must not toggle the like again"
                );
                let reopened = Library::open(&path).unwrap();
                assert_eq!(LikeIds::load(&reopened).unwrap().contains(&track), liked);
                assert_eq!(
                    reopened
                        .playlist(furumi_library::LIKES_PLAYLIST_ID)
                        .unwrap()
                        .tracks
                        .len(),
                    usize::from(liked)
                );
            }
            if track.content_id.is_none() {
                set_in_library(&library, &devices, &track, true, &tx).unwrap();
                let identified = FedTrack {
                    content_id: Some(remote_id.clone()),
                    ..track
                };
                set_in_library(&library, &devices, &identified, false, &tx).unwrap();
                assert!(!LikeIds::load(&library).unwrap().contains(&identified));
            }
        }
    }
}
