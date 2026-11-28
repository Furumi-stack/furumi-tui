//! On-demand cover resolution for local control clients. A snapshot carries
//! lookup metadata only. The first explicit request starts the work.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use tokio::sync::OnceCell;

use crate::config::settings::LibrarySourceMode;
use crate::federation::Federation;
use crate::library::Library;

#[derive(Clone, Debug, Default)]
pub(crate) struct Source {
    pub path: Option<PathBuf>,
    pub release: Option<Release>,
}

#[derive(Clone, Debug)]
pub(crate) struct Release {
    pub artist: String,
    pub title: String,
    pub owners: Vec<String>,
    pub global: bool,
    pub network_enabled: bool,
}

impl Source {
    pub fn current(state: &crate::app::state::AppState) -> Self {
        let Some(track) = &state.player.current else {
            return Self::default();
        };
        let path = track.cover_path.as_ref().map(PathBuf::from);
        let release = if track.is_podcast() || crate::devices::is_private_track_item(track) {
            None
        } else {
            let artist = track
                .artists
                .iter()
                .map(|a| a.name.trim())
                .find(|a| !a.is_empty())
                .or_else(|| track.fed.as_ref()?.artist_names.first().map(|s| s.trim()));
            let title = track.release_title.trim();
            artist
                .filter(|a| !a.is_empty() && !title.is_empty())
                .map(|artist| {
                    let global = state.global.filters.source_mode == LibrarySourceMode::Global;
                    let trusted = state
                        .federation
                        .devices
                        .as_ref()
                        .map_or(&[][..], |s| s.devices.as_slice());
                    let mut owners = Vec::new();
                    if let Some(output) = trusted.iter().find(|d| {
                        !d.revoked
                            && !d.is_self
                            && Some(&d.device_id) == state.device_playback.active_device_id.as_ref()
                    }) && !output.endpoint_id.is_empty()
                    {
                        owners.push(output.endpoint_id.clone());
                    }
                    if let Some(fed) = &track.fed
                        && !fed.owner.is_empty()
                        && !owners.contains(&fed.owner)
                        && (global
                            || trusted
                                .iter()
                                .any(|d| !d.revoked && d.endpoint_id == fed.owner))
                    {
                        owners.push(fed.owner.clone());
                    }
                    Release {
                        artist: artist.to_owned(),
                        title: title.to_owned(),
                        owners,
                        global,
                        network_enabled: state.federation.settings.enabled,
                    }
                })
        };
        Self { path, release }
    }

    pub fn id(&self, track_key: &str) -> Option<String> {
        if self.path.is_none() && self.release.is_none() {
            return None;
        }
        let mut hash = blake3::Hasher::new();
        let mut field = |value: &[u8]| {
            hash.update(&value.len().to_le_bytes());
            hash.update(value);
        };
        field(track_key.as_bytes());
        if let Some(path) = &self.path {
            field(path.as_os_str().as_encoded_bytes());
        }
        if let Some(r) = &self.release {
            field(r.artist.as_bytes());
            field(r.title.as_bytes());
            field(&[r.global as u8, r.network_enabled as u8]);
            for owner in &r.owners {
                field(owner.as_bytes());
            }
        }
        Some(hash.finalize().to_hex().to_string())
    }
}

type Resolver = dyn Fn(Source, bool) -> BoxFuture<'static, Option<String>> + Send + Sync;
struct Cached {
    id: String,
    federated: bool,
    result: Arc<OnceCell<(Instant, Option<String>)>>,
}
pub(super) struct Covers {
    resolve: Box<Resolver>,
    entries: Mutex<VecDeque<Cached>>,
}

impl Covers {
    pub(super) fn new(library: Arc<Library>, federation: Arc<Federation>) -> Arc<Self> {
        Self::with(move |source, allow| {
            let library = library.clone();
            let federation = federation.clone();
            Box::pin(async move {
                let release = source.release;
                let local = release
                    .as_ref()
                    .map(|r| (r.artist.clone(), r.title.clone()));
                let encoded = tokio::task::spawn_blocking(move || {
                    if let Some(data) = source.path.and_then(|p| super::artwork(&p).ok()) {
                        return Some(data);
                    }
                    let (artist, title) = local?;
                    let path = library.release_cover_by_names(&artist, &title).ok()??;
                    super::artwork(std::path::Path::new(&path)).ok()
                })
                .await
                .ok()
                .flatten();
                if encoded.is_some() || !allow {
                    return encoded;
                }
                let release = release.filter(|r| r.network_enabled)?;
                let path = release.fetch(&federation).await?;
                tokio::task::spawn_blocking(move || {
                    super::artwork(std::path::Path::new(&path)).ok()
                })
                .await
                .ok()
                .flatten()
            })
        })
    }

    pub(super) fn with(
        resolve: impl Fn(Source, bool) -> BoxFuture<'static, Option<String>> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            resolve: Box::new(resolve),
            entries: Mutex::new(VecDeque::new()),
        })
    }

    pub(super) async fn get(&self, id: &str, source: Source, federated: bool) -> Option<String> {
        let cell = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            entries.retain(|e| {
                !e.result.get().is_some_and(|(at, value)| {
                    value.is_none() && at.elapsed() >= Duration::from_secs(30)
                })
            });
            if let Some(entry) = entries
                .iter()
                .find(|e| e.id == id && e.federated == federated)
            {
                entry.result.clone()
            } else {
                if entries.len() == 8 {
                    entries.pop_front();
                }
                let cell = Arc::new(OnceCell::new());
                entries.push_back(Cached {
                    id: id.to_owned(),
                    federated,
                    result: cell.clone(),
                });
                cell
            }
        };
        cell.get_or_init(|| async {
            let reply =
                tokio::time::timeout(Duration::from_secs(25), (self.resolve)(source, federated))
                    .await
                    .ok()
                    .flatten();
            (Instant::now(), reply)
        })
        .await
        .1
        .clone()
    }
}

impl Release {
    async fn fetch(&self, federation: &Federation) -> Option<String> {
        if let Some(path) = federation
            .card_image(&self.owners, &self.artist, Some(&self.title))
            .await
        {
            return Some(path);
        }
        // Only global library mode uses wider artist discovery. Request art
        // from owners of this release, rather than sending its title to all peers.
        if !self.global {
            return None;
        }
        let card = federation.artist_card(&self.artist).await.ok()?;
        let title = music_dht::normalize_name(&self.title);
        let release = card
            .releases
            .iter()
            .find(|r| music_dht::normalize_name(&r.title) == title)?;
        let owners: Vec<_> = release
            .owners
            .iter()
            .filter(|o| !self.owners.contains(o) && Some(*o) != card.own_owner.as_ref())
            .take(6)
            .cloned()
            .collect();
        federation
            .card_image(&owners, &self.artist, Some(&release.title))
            .await
    }
}
