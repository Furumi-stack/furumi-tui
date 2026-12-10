use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::app::input::LineEdit;
use crate::art::ArtImage;
use crate::config::keymap::KeyContext;
use crate::library::models::{
    ArtistCard, ArtistDetail, Availability, PlaylistCard, PlaylistDetail, ReleaseDetail,
    SearchResults, TrackItem,
};

/// Remote data that a view renders: spinner, content, or error.
#[derive(Debug)]
pub enum Loadable<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// Tile geometry for the Library artist grid (kept here so selection math in
/// update() and rendering in ui::global agree). Width × height in cells,
/// including the tile border; the art area inside is 18×8 cells = 18×16 px.
pub const TILE_WIDTH: u16 = 20;
pub const TILE_HEIGHT: u16 = 12;
pub const ART_CELL_WIDTH: u16 = 18;
pub const ART_CELL_HEIGHT: u16 = 8;
/// Header artwork (artist page, release page): 24×12 cells = 24×24 px.
pub const ART_HEADER_WIDTH: u16 = 24;
pub const ART_HEADER_HEIGHT: u16 = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Tiles,
    Table,
}

impl ViewMode {
    pub fn toggle(self) -> ViewMode {
        match self {
            ViewMode::Tiles => ViewMode::Table,
            ViewMode::Table => ViewMode::Tiles,
        }
    }
}

/// Artist image in the shared art cache.
#[derive(Debug, Clone)]
pub enum ArtState {
    Loading,
    Ready(Arc<ArtImage>),
    Failed,
}

/// A drill-down view pushed on top of the Library artist grid. Cursors live
/// in the stack entry so going Back restores the previous position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalView {
    /// Linear cursor over top tracks (0..tracks) then releases in display
    /// order (tracks..tracks+releases).
    Artist {
        id: i64,
        cursor: usize,
    },
    Release {
        id: i64,
        cursor: usize,
    },
    /// Linear cursor over search results: artists, then releases, then tracks.
    Search {
        cursor: usize,
    },
    /// A federated artist card (data lives in `AppState::fed_artist_view`).
    FedArtist {
        cursor: usize,
    },
    /// One release of the open federated card: row 0 is the
    /// download-release button, rows 1..=n are its tracks.
    FedRelease {
        index: usize,
        cursor: usize,
    },
}

/// The Library tab: the whole server library of artists.
#[derive(Debug)]
pub struct GlobalTab {
    pub artists: Vec<ArtistCard>,
    pub total: i64,
    pub has_more: bool,
    pub next_page: i64,
    pub loading: bool,
    pub error: Option<String>,
    pub selected: usize,
    pub view: ViewMode,
    pub filters: crate::config::settings::LibraryFilters,
    pub stack: Vec<GlobalView>,
    /// Page size, fixed at the first request — the offset is
    /// `(page-1) * limit`, so it must not change between pages.
    pub page_limit: Option<i64>,
    /// A full atomic reload is in flight (after a library change); incoming
    /// pages of the old pagination are dropped until it lands.
    pub reloading: bool,
}

impl Default for GlobalTab {
    fn default() -> Self {
        Self {
            artists: Vec::new(),
            total: 0,
            has_more: true,
            next_page: 1,
            loading: false,
            error: None,
            selected: 0,
            view: ViewMode::default(),
            filters: crate::config::settings::LibraryFilters::default(),
            stack: Vec::new(),
            page_limit: None,
            reloading: false,
        }
    }
}

fn release_type_groups<T>(
    items: &[T],
    release_type: impl Fn(&T) -> &str,
    release_year: impl Fn(&T) -> Option<i32>,
    release_title: impl Fn(&T) -> &str,
) -> Vec<(&'static str, Vec<usize>)> {
    const GROUPS: [(&str, &str); 4] = [
        ("album", "Albums"),
        ("single", "Singles"),
        ("ep", "EPs"),
        ("compilation", "Compilations"),
    ];
    let mut groups: Vec<(&'static str, Vec<usize>)> = Vec::new();
    for (kind, label) in GROUPS {
        let mut indices: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| release_type(item).eq_ignore_ascii_case(kind))
            .map(|(i, _)| i)
            .collect();
        sort_release_indices(&mut indices, items, &release_year, &release_title);
        if !indices.is_empty() {
            groups.push((label, indices));
        }
    }
    let known: Vec<usize> = groups.iter().flat_map(|(_, v)| v.iter().copied()).collect();
    let mut other: Vec<usize> = (0..items.len()).filter(|i| !known.contains(i)).collect();
    sort_release_indices(&mut other, items, &release_year, &release_title);
    if !other.is_empty() {
        groups.push(("Other", other));
    }
    groups
}

fn sort_release_indices<T>(
    indices: &mut [usize],
    items: &[T],
    release_year: &impl Fn(&T) -> Option<i32>,
    release_title: &impl Fn(&T) -> &str,
) {
    indices.sort_by(|&left, &right| {
        release_year(&items[right])
            .unwrap_or(i32::MIN)
            .cmp(&release_year(&items[left]).unwrap_or(i32::MIN))
            .then_with(|| release_title(&items[left]).cmp(release_title(&items[right])))
    });
}

pub fn fed_release_groups(
    releases: &[crate::federation::FedRelease],
) -> Vec<(&'static str, Vec<usize>)> {
    release_type_groups(
        releases,
        |release| &release.release_type,
        |release| release.year,
        |release| &release.title,
    )
}

/// Flattened display order of federated releases (concatenated groups).
pub fn fed_release_display_order(releases: &[crate::federation::FedRelease]) -> Vec<usize> {
    fed_release_groups(releases)
        .into_iter()
        .flat_map(|(_, indices)| indices)
        .collect()
}

/// Visual tile-grid rows of the federated releases section.
pub fn fed_release_rows(
    releases: &[crate::federation::FedRelease],
    columns: usize,
) -> Vec<Vec<usize>> {
    grouped_release_rows(fed_release_groups(releases), columns)
}

#[derive(Debug, Clone)]
pub struct ArtistReleaseSlot {
    pub title: String,
    pub release_type: String,
    pub year: Option<i32>,
    pub cover_path: Option<String>,
    pub local_index: Option<usize>,
    pub fed_index: Option<usize>,
    pub local_track_count: usize,
    pub total_track_count: usize,
    pub availability: Availability,
}

pub fn artist_release_groups(releases: &[ArtistReleaseSlot]) -> Vec<(&'static str, Vec<usize>)> {
    release_type_groups(
        releases,
        |release| &release.release_type,
        |release| release.year,
        |release| &release.title,
    )
}

pub fn artist_release_display_order(releases: &[ArtistReleaseSlot]) -> Vec<usize> {
    artist_release_groups(releases)
        .into_iter()
        .flat_map(|(_, indices)| indices)
        .collect()
}

pub fn artist_release_rows(releases: &[ArtistReleaseSlot], columns: usize) -> Vec<Vec<usize>> {
    grouped_release_rows(artist_release_groups(releases), columns)
}

fn grouped_release_rows(
    groups: Vec<(&'static str, Vec<usize>)>,
    columns: usize,
) -> Vec<Vec<usize>> {
    let columns = columns.max(1);
    let mut rows = Vec::new();
    let mut position = 0;
    for (_, group) in groups {
        for chunk in group.chunks(columns) {
            rows.push((position..position + chunk.len()).collect());
            position += chunk.len();
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(title: &str, release_type: &str, year: Option<i32>) -> ArtistReleaseSlot {
        ArtistReleaseSlot {
            title: title.to_string(),
            release_type: release_type.to_string(),
            year,
            cover_path: None,
            local_index: None,
            fed_index: None,
            local_track_count: 1,
            total_track_count: 1,
            availability: crate::library::models::Availability::Local,
        }
    }

    fn fed_release(
        title: &str,
        release_type: &str,
        year: Option<i32>,
    ) -> crate::federation::FedRelease {
        crate::federation::FedRelease {
            title: title.to_string(),
            release_type: release_type.to_string(),
            year,
            ..Default::default()
        }
    }

    #[test]
    fn release_display_order_is_newest_first_within_each_type() {
        let releases = vec![
            release("Old Album", "album", Some(1991)),
            release("New Single", "single", Some(2024)),
            release("New Album", "album", Some(2020)),
            release("Undated Album", "album", None),
            release("Old Single", "single", Some(1999)),
        ];

        assert_eq!(artist_release_display_order(&releases), vec![2, 0, 3, 1, 4]);
    }

    #[test]
    fn fed_release_display_order_is_newest_first_within_each_type() {
        let releases = vec![
            fed_release("Old Album", "album", Some(1991)),
            fed_release("New Single", "single", Some(2024)),
            fed_release("New Album", "album", Some(2020)),
            fed_release("Undated Album", "album", None),
            fed_release("Old Single", "single", Some(1999)),
        ];

        assert_eq!(fed_release_display_order(&releases), vec![2, 0, 3, 1, 4]);
    }

    #[test]
    fn release_tracks_adds_remote_rows_without_duplicating_local_content() {
        let local_content =
            "b3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        let detail = ReleaseDetail {
            id: 7,
            title: "Album".to_string(),
            release_type: "album".to_string(),
            year: Some(2024),
            cover_path: None,
            artists: vec![crate::library::models::ArtistRef {
                id: 3,
                name: "Artist".to_string(),
            }],
            tracks: vec![TrackItem {
                id: 1,
                title: "Local".to_string(),
                track_number: Some(1),
                disc_number: None,
                duration_seconds: 120.0,
                artists: Vec::new(),
                featured_artists: Vec::new(),
                release_id: 7,
                release_title: "Album".to_string(),
                release_year: Some(2024),
                file_path: "/music/local.mp3".to_string(),
                content_id: Some(local_content.clone()),
                cover_path: None,
                audio_format: Some("mp3".to_string()),
                audio_bitrate: Some(320),
                audio_sample_rate: None,
                audio_bit_depth: None,
                file_size_bytes: None,
                play_count: 0,
                fed: None,
                podcast: None,
            }],
        };
        let mut state = AppState::default();
        state.release_fed_views.insert(
            detail.id,
            Loadable::Ready(crate::federation::FedRelease {
                title: "Album".to_string(),
                tracks: vec![
                    crate::federation::FedCardTrack {
                        title: "Local".to_string(),
                        track_number: Some(1),
                        content_id: Some(local_content),
                        sources: vec![("peer".to_string(), "local-item".to_string())],
                        ..Default::default()
                    },
                    crate::federation::FedCardTrack {
                        title: "Remote".to_string(),
                        track_number: Some(3),
                        sources: vec![("peer".to_string(), "remote-item".to_string())],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
        );

        let tracks = release_tracks(&state, detail.id, &detail);

        assert_eq!(
            tracks
                .iter()
                .map(|track| track.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Local", "Remote"]
        );
        assert!(tracks[1].is_fed_pending());
    }

    #[test]
    fn artist_merged_releases_marks_partially_local_federated_release() {
        let local_id = "b3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let remote_id = "b3:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let detail = ArtistDetail {
            id: 7,
            name: "Artist".to_string(),
            image_path: None,
            total_track_count: 1,
            total_play_count: 0,
            top_tracks: Vec::new(),
            releases: vec![crate::library::models::ReleaseCard {
                id: 11,
                title: "Album".to_string(),
                release_type: "album".to_string(),
                year: Some(2024),
                cover_path: None,
                track_count: 1,
                availability: Availability::Local,
            }],
            featured_tracks: Vec::new(),
        };
        let mut state = AppState::default();
        state.global.filters.source_mode = crate::config::settings::LibrarySourceMode::My;
        state.local_content_ids.insert(local_id.to_string());
        state.artist_fed_views.insert(
            detail.id,
            Loadable::Ready(crate::federation::FedArtistCard {
                name: detail.name.clone(),
                own_owner: None,
                peers: 1,
                owners: vec!["peer".to_string()],
                image_path: None,
                releases: vec![crate::federation::FedRelease {
                    title: "Album".to_string(),
                    release_type: "album".to_string(),
                    year: Some(2024),
                    tracks: vec![
                        crate::federation::FedCardTrack {
                            title: "Local".to_string(),
                            content_id: Some(local_id.to_string()),
                            ..Default::default()
                        },
                        crate::federation::FedCardTrack {
                            title: "Remote".to_string(),
                            content_id: Some(remote_id.to_string()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                appears_on: Vec::new(),
            }),
        );

        let merged = artist_merged_releases(&state, detail.id, &detail);

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].local_track_count, 1);
        assert_eq!(merged[0].total_track_count, 2);
        assert_eq!(merged[0].availability, Availability::Mixed);
        assert_eq!(merged[0].local_index, Some(0));
        assert_eq!(merged[0].fed_index, Some(0));
    }

    #[test]
    fn artist_merged_releases_ignores_federation_in_local_filter() {
        let detail = ArtistDetail {
            id: 7,
            name: "Artist".to_string(),
            image_path: None,
            total_track_count: 1,
            total_play_count: 0,
            top_tracks: Vec::new(),
            releases: vec![crate::library::models::ReleaseCard {
                id: 11,
                title: "Album".to_string(),
                release_type: "album".to_string(),
                year: Some(2024),
                cover_path: None,
                track_count: 1,
                availability: Availability::Local,
            }],
            featured_tracks: Vec::new(),
        };
        let mut state = AppState::default();
        state.global.filters.source_mode = crate::config::settings::LibrarySourceMode::Local;
        state.artist_fed_views.insert(
            detail.id,
            Loadable::Ready(crate::federation::FedArtistCard {
                name: detail.name.clone(),
                peers: 1,
                releases: vec![crate::federation::FedRelease {
                    title: "Album".to_string(),
                    release_type: "album".to_string(),
                    tracks: vec![crate::federation::FedCardTrack {
                        title: "Remote".to_string(),
                        content_id: Some(
                            "b3:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                                .to_string(),
                        ),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }),
        );

        let merged = artist_merged_releases(&state, detail.id, &detail);

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].total_track_count, 1);
        assert_eq!(merged[0].availability, Availability::Local);
        assert_eq!(merged[0].fed_index, None);
    }

    #[test]
    fn artist_cursor_anchor_restores_release_after_federation_enrichment() {
        let detail = ArtistDetail {
            id: 7,
            name: "Artist".to_string(),
            image_path: None,
            total_track_count: 1,
            total_play_count: 0,
            top_tracks: Vec::new(),
            releases: vec![crate::library::models::ReleaseCard {
                id: 11,
                title: "Old Local".to_string(),
                release_type: "album".to_string(),
                year: Some(2001),
                cover_path: None,
                track_count: 1,
                availability: Availability::Local,
            }],
            featured_tracks: Vec::new(),
        };
        let mut state = AppState::default();
        state.global.filters.source_mode = crate::config::settings::LibrarySourceMode::My;
        let artist_id = detail.id;
        let artist_name = detail.name.clone();
        state
            .artist_views
            .insert(artist_id, Loadable::Ready(detail));
        state.global.stack.push(GlobalView::Artist {
            id: artist_id,
            cursor: 0,
        });

        let anchor = artist_cursor_anchor(&state, artist_id);
        state.artist_fed_views.insert(
            artist_id,
            Loadable::Ready(crate::federation::FedArtistCard {
                name: artist_name,
                peers: 1,
                releases: vec![crate::federation::FedRelease {
                    title: "New Remote".to_string(),
                    release_type: "album".to_string(),
                    year: Some(2024),
                    owners: vec!["peer".to_string()],
                    ..Default::default()
                }],
                ..Default::default()
            }),
        );
        restore_artist_cursor_anchor(&mut state, artist_id, anchor);

        assert!(matches!(
            state.global.stack.last(),
            Some(GlobalView::Artist { cursor: 1, .. })
        ));
    }
}

/// The virtual Likes playlist id (`kind == "likes"`).
pub use crate::library::LIKES_PLAYLIST_ID;

#[derive(Debug, Clone, Copy)]
pub struct OpenedPlaylist {
    pub id: i64,
    pub cursor: usize,
}

/// The Playlists tab. The server list includes the virtual "Likes"
/// playlist (id = -1), rendered with a ♥ marker.
#[derive(Debug, Default)]
pub struct PlaylistsTab {
    pub list: Option<Loadable<Vec<PlaylistCard>>>,
    pub selected: usize,
    pub opened: Option<OpenedPlaylist>,
}

/// The Queue tab's own cursor — independent from the playing position, so
/// the user can browse and pick tracks while something else plays.
#[derive(Debug, Default)]
pub struct QueueTab {
    pub cursor: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackSelectionScope {
    ArtistTop(i64),
    ArtistFeatured(i64),
    Release(i64),
    Playlist(i64),
    Queue,
    /// The unified local + federated similar-track result list.
    SimilaritySearch,
    LocalSearch,
    /// The federated section of the search results (its tracks).
    FedSearch,
    /// The tracklist of the open federated release view.
    FedRelease(usize),
    /// The appears-on track list of the open federated artist card.
    FedAppearsOn,
}

/// Marked rows plus an optional range extended by cursor movement.
#[derive(Debug, Clone, Default)]
pub struct TrackSelection {
    pub scope: Option<TrackSelectionScope>,
    range: Option<(usize, usize)>,
    marked: std::collections::BTreeSet<usize>,
}

impl TrackSelection {
    pub fn is_active(&self) -> bool {
        self.scope.is_some()
    }

    pub fn is_active_for(&self, scope: &TrackSelectionScope) -> bool {
        self.scope.as_ref() == Some(scope)
    }

    pub fn start(&mut self, scope: TrackSelectionScope, cursor: usize) {
        if !self.is_active_for(&scope) {
            self.clear();
        }
        self.scope = Some(scope);
        self.range = Some((cursor, cursor));
    }

    pub fn extending(&self) -> bool {
        self.range.is_some()
    }

    pub fn toggle_row(&mut self, scope: TrackSelectionScope, cursor: usize) {
        if !self.is_active_for(&scope) {
            self.clear();
        }
        self.scope = Some(scope);
        if let Some((a, b)) = self.range.take() {
            self.marked.extend(a.min(b)..=a.max(b));
        }
        if !self.marked.insert(cursor) {
            self.marked.remove(&cursor);
        }
        if self.marked.is_empty() {
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn set_cursor(&mut self, scope: TrackSelectionScope, cursor: usize) {
        if self.is_active_for(&scope)
            && let Some((_, end)) = &mut self.range
        {
            *end = cursor;
        }
    }

    pub fn shift(&mut self, up: bool) {
        let shift = |i: usize| if up { i.saturating_sub(1) } else { i + 1 };
        self.range = self.range.map(|(a, b)| (shift(a), shift(b)));
        self.marked = self.marked.iter().copied().map(shift).collect();
    }

    pub fn contains(&self, scope: &TrackSelectionScope, index: usize) -> bool {
        self.is_active_for(scope)
            && (self.marked.contains(&index)
                || self
                    .range
                    .is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&index)))
    }

    pub fn indices(&self, scope: &TrackSelectionScope, len: usize) -> Option<Vec<usize>> {
        if !self.is_active_for(scope) || len == 0 {
            return None;
        }
        let mut rows: std::collections::BTreeSet<_> = self.marked.range(..len).copied().collect();
        if let Some((a, b)) = self.range {
            rows.extend(a.min(b)..=a.max(b).min(len - 1));
        }
        Some(rows.into_iter().collect())
    }
}

/// Severity steps for the Logs tab filter, cycled with the view-toggle key.
pub const LOG_LEVELS: [tracing::Level; 5] = [
    tracing::Level::ERROR,
    tracing::Level::WARN,
    tracing::Level::INFO,
    tracing::Level::DEBUG,
    tracing::Level::TRACE,
];

/// The Logs tab: a live view over the in-memory ring buffer.
#[derive(Debug)]
pub struct LogsTab {
    /// Index into LOG_LEVELS; entries more verbose than this are hidden.
    pub level_index: usize,
    /// Stick to the newest entries as they arrive.
    pub follow: bool,
    /// Cursor anchored to a specific entry's seq; appends never move it.
    /// None = newest (follow mode).
    pub selected_seq: Option<u64>,
}

impl Default for LogsTab {
    fn default() -> Self {
        Self {
            level_index: 2,
            follow: true,
            selected_seq: None,
        }
    }
}

/// What an open edit form writes to when saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditTarget {
    Track(i64),
    Release(i64),
    Artist(i64),
    Playlist(i64),
}

/// What a confirmed delete removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteTarget {
    Track(i64),
    Release(i64),
    Artist(i64),
    Playlist(i64),
}

/// One text field of an edit form.
#[derive(Debug, Clone)]
pub struct EditField {
    pub label: &'static str,
    pub value: LineEdit,
}

impl EditField {
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: LineEdit::new(value),
        }
    }
}

/// What an add-to-playlist flow adds: local library tracks directly (including
/// already-materialized federation placeholders), or federated search/card
/// tracks that are downloaded into the library first.
#[derive(Debug, Clone)]
pub enum PlaylistAddTarget {
    Local(Vec<TrackItem>),
    Fed(Vec<crate::federation::FedTrack>),
}

impl PlaylistAddTarget {
    /// Short description for popup titles.
    pub fn label(&self) -> String {
        match self {
            PlaylistAddTarget::Local(tracks) if tracks.len() == 1 => tracks[0].title.clone(),
            PlaylistAddTarget::Fed(tracks) if tracks.len() == 1 => {
                format!("{} (federation)", tracks[0].title)
            }
            PlaylistAddTarget::Local(tracks) => format!("{} tracks", tracks.len()),
            PlaylistAddTarget::Fed(tracks) => format!("{} tracks (federation)", tracks.len()),
        }
    }
}

/// Modal dialog over the main screen.
#[derive(Debug)]
pub enum Popup {
    Lyrics(super::lyrics::Reader),
    LyricsEditor(Box<super::lyrics::Editor>),
    /// Pick one of the playlists (last row = "create new"); the target is
    /// added on Enter (federated tracks are downloaded first).
    AddToPlaylist {
        target: PlaylistAddTarget,
        cursor: usize,
    },
    /// Name input for a new playlist; when `for_target` is set, it is
    /// added to the playlist right after creation.
    NewPlaylist {
        for_target: Option<PlaylistAddTarget>,
        input: LineEdit,
        busy: bool,
    },
    /// Metadata edit form for a track, release, artist or playlist.
    Edit {
        target: EditTarget,
        title: String,
        fields: Vec<EditField>,
        focus: usize,
        error: Option<String>,
    },
    /// Delete confirmation; Enter/y deletes, Esc/n cancels.
    ConfirmDelete {
        target: DeleteTarget,
        label: String,
    },
    /// Unsubscribe confirmation; progress and history are kept.
    ConfirmPodcastUnsubscribe {
        podcast_id: music_dht::podcast::PodcastId,
        title: String,
    },
    /// Sharing a podcast whose feed URL looks private: the user confirms
    /// publishing exactly `urls`. Enter/y publishes, Esc/n cancels; when the
    /// podcast is already shared (publication held back on this device),
    /// `x` turns sharing off.
    ConfirmPodcastShare {
        podcast_id: music_dht::podcast::PodcastId,
        title: String,
        urls: crate::podcasts::publication::ConfirmedUrls,
        /// Russian descriptions of the privacy warnings.
        warnings: Vec<String>,
        already_shared: bool,
    },
    /// A public podcast card from the search results: its claims, an
    /// optional episode preview read from the feed, and "Подписаться" (or
    /// "Уже подписан" when this device is subscribed under any of its ids).
    PodcastCard {
        hit: Box<crate::podcasts::discovery::PodcastHit>,
        /// `None` until the user asks for the episodes (`e`).
        preview: Option<Loadable<crate::podcasts::discovery::FeedPreview>>,
        /// First body line shown.
        scroll: u16,
        /// Largest useful `scroll` at the last draw (the wrapped body
        /// height minus the visible rows); scroll keys stop there.
        /// `u16::MAX` until the card was drawn.
        max_scroll: std::cell::Cell<u16>,
    },
    /// Enabling network similarity reveals an embedding query to peers.
    SimilarityPrivacyConsent {
        enable_federation: bool,
    },
    /// Derived data is safe to recreate but potentially expensive.
    ConfirmClearEmbeddings,
    /// Library-home filters. Cursor is kept for the next filters added here.
    LibraryFilters {
        cursor: usize,
    },
    /// Track metadata viewer; left/right switch between selected tracks.
    TrackInfo {
        tracks: Vec<TrackItem>,
        cursor: usize,
        scroll: usize,
    },
    /// Artist picker over the info popup ('a' with several artists):
    /// Enter jumps to the chosen artist's page, Esc returns to the info.
    TrackArtists {
        tracks: Vec<TrackItem>,
        cursor: usize,
        scroll: usize,
        selected: usize,
    },
    /// Full, wrapped view of one log entry (Enter on the Logs tab).
    LogDetail(crate::config::logging::LogEntry),
    /// One-line text entry on the Federation tab (network id, peer ticket).
    FedInput {
        field: FedInputField,
        input: LineEdit,
    },
    /// Wrapped read-only text (this peer's connection ticket).
    FedText {
        title: String,
        text: String,
    },
    /// Wrapped text that can be copied to the system clipboard.
    FedCopyText {
        title: String,
        text: String,
        help: String,
        cursor: usize,
    },
    /// A copy-friendly terminal screen containing exactly one logical line.
    /// The app loop temporarily leaves the alternate screen while this is
    /// active so terminal selection does not acquire TUI borders or hard
    /// line breaks.
    PlainText {
        text: String,
    },
    /// The destination is already write-tested; Enter/y migrates managed
    /// files, while n changes only the destination for future downloads.
    ConfirmMusicDirectory {
        path: std::path::PathBuf,
    },
    /// Incoming trusted-device pairing request.
    DevicePairing {
        request_id: String,
        device_id: String,
        name: String,
        client_version: String,
        requester_group_id: Option<String>,
        requester_group_active_devices: usize,
    },
    /// Confirmation before revoking a trusted device.
    ConfirmDeviceRevoke {
        device_id: String,
        name: String,
    },
    /// Confirmation before this device leaves the trusted-device group.
    ConfirmDeviceLeave,
    /// Connected playback devices and their current role/status.
    ConnectedDevices {
        cursor: usize,
    },
    /// Qualified listening history from every trusted device.
    ListenHistory {
        cursor: usize,
    },
    /// Full federation, transport and device status details.
    FederationStatusDetails {
        focus: StatusDetailFocus,
        status_cursor: usize,
        devices_scroll: usize,
        logs_scroll: usize,
    },
    /// Full text opened from the full federation status dashboard.
    FederationStatusText {
        parent: FederationStatusPopupState,
        title: String,
        text: String,
        scroll: usize,
    },
    /// Full connection log opened from the full federation status dashboard.
    FederationStatusLog {
        parent: FederationStatusPopupState,
        scroll: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FederationStatusPopupState {
    pub focus: StatusDetailFocus,
    pub status_cursor: usize,
    pub devices_scroll: usize,
    pub logs_scroll: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusDetailFocus {
    Status,
    Devices,
    Logs,
}

impl From<FederationStatusPopupState> for Popup {
    fn from(value: FederationStatusPopupState) -> Self {
        Popup::FederationStatusDetails {
            focus: value.focus,
            status_cursor: value.status_cursor,
            devices_scroll: value.devices_scroll,
            logs_scroll: value.logs_scroll,
        }
    }
}

impl StatusDetailFocus {
    pub fn next(self) -> Self {
        match self {
            StatusDetailFocus::Status => StatusDetailFocus::Devices,
            StatusDetailFocus::Devices => StatusDetailFocus::Logs,
            StatusDetailFocus::Logs => StatusDetailFocus::Status,
        }
    }

    pub fn previous(self) -> Self {
        match self {
            StatusDetailFocus::Status => StatusDetailFocus::Logs,
            StatusDetailFocus::Devices => StatusDetailFocus::Status,
            StatusDetailFocus::Logs => StatusDetailFocus::Devices,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FedInputField {
    MusicDirectory,
    PodcastRetention,
    SimilarityWorkers,
    SimilarityMinimumScore,
    SimilarityMaxTracksPerArtist,
    NetworkId,
    ConnectTicket,
    DeviceName,
    ConnectInvite,
    JamInvite,
    /// Podcasts: RSS/Atom feed URL of a new subscription.
    PodcastFeedUrl,
    /// Podcasts: live search in the opened episode list.
    PodcastSearch,
}

impl FedInputField {
    pub fn title(self) -> &'static str {
        match self {
            FedInputField::PodcastRetention => "Keep podcast downloads (days)",
            FedInputField::MusicDirectory => "Music save directory",
            FedInputField::SimilarityWorkers => "Similarity background workers",
            FedInputField::SimilarityMinimumScore => "Minimum similarity score",
            FedInputField::SimilarityMaxTracksPerArtist => "Tracks per artist",
            FedInputField::NetworkId => "Network ID",
            FedInputField::ConnectTicket => "Connect to peer (paste ticket)",
            FedInputField::DeviceName => "Device name",
            FedInputField::ConnectInvite => "Connect device (paste frid://i invite)",
            FedInputField::JamInvite => "Join Jam (paste frid://j invite)",
            FedInputField::PodcastFeedUrl => "Add podcast (RSS feed URL)",
            FedInputField::PodcastSearch => "Search episodes",
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            FedInputField::PodcastRetention => {
                "Enter 1–36500 days. Downloads expire from the time they finish. Default: 30 days. Only this device is affected."
            }
            FedInputField::MusicDirectory => {
                "Federated tracks saved to your library use this directory. The directory is checked for write access before anything changes."
            }
            FedInputField::SimilarityWorkers => {
                "Enter the maximum number of tracks processed in parallel, from 1 to 16. The change takes effect immediately."
            }
            FedInputField::SimilarityMinimumScore => {
                "Enter the minimum cosine similarity from 0.00 to 1.00. Lower values show broader matches; higher values hide weak matches. Embeddings are not recalculated."
            }
            FedInputField::SimilarityMaxTracksPerArtist => {
                "Enter how many tracks by one primary artist may appear in similarity results, from 1 to 50. Embeddings are not recalculated."
            }
            FedInputField::NetworkId => {
                "A unique network id. It must match exactly on every client that should see and connect to the same peers."
            }
            FedInputField::ConnectTicket => {
                "Paste a connection ticket generated by another client to connect to that peer directly."
            }
            FedInputField::DeviceName => {
                "A friendly nickname for this device, used only to make connected-device management easier."
            }
            FedInputField::ConnectInvite => {
                "Paste a frid:// invite generated by another client to add this device to its sync group."
            }
            FedInputField::JamInvite => {
                "Paste a frid://j capability to control the host player for this Jam only."
            }
            FedInputField::PodcastFeedUrl => {
                "Paste the podcast's RSS or Atom feed URL. Only episode information is stored; audio streams from the publisher when you play. New subscriptions are private."
            }
            FedInputField::PodcastSearch => {
                "Words from episode titles or descriptions; the list updates as you type. Enter keeps the search, Esc clears it."
            }
        }
    }
}

/// Rows of the federation block inside Settings, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FedRow {
    Toggle,
    NetworkId,
    SaveOnListen,
    SyncNow,
    ShowTicket,
    Connect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimilarityRow {
    Toggle,
    Model,
    Profile,
    MinimumScore,
    MaxTracksPerArtist,
    Workers,
    Clear,
}

impl SimilarityRow {
    pub const ALL: [SimilarityRow; 7] = [
        SimilarityRow::Toggle,
        SimilarityRow::Model,
        SimilarityRow::Profile,
        SimilarityRow::MinimumScore,
        SimilarityRow::MaxTracksPerArtist,
        SimilarityRow::Workers,
        SimilarityRow::Clear,
    ];
}

impl FedRow {
    pub const ALL: [FedRow; 6] = [
        FedRow::Toggle,
        FedRow::NetworkId,
        FedRow::SaveOnListen,
        FedRow::SyncNow,
        FedRow::ShowTicket,
        FedRow::Connect,
    ];
}

/// Rows of the Settings tab, in display order. Federation rows are fixed;
/// visualization script rows are derived from the scripts currently found in
/// the config directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsRow {
    AdditionalSettings,
    CheckUpdate,
    InstallUpdate,
    MusicDirectory,
    PodcastRetention,
    Similarity(SimilarityRow),
    Federation(FedRow),
    StatusDetails,
    DeviceName,
    DeviceInvite,
    DeviceConnect,
    DeviceSyncNow,
    DeviceLeaveGroup,
    Device(usize),
    VisualizationClock,
    VisualizationScript(usize),
    VisualizationNew,
    VisualizationEdit,
}

pub const DEVICE_ONLINE_TTL_MS: i64 = 45_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePresenceSection {
    Online,
    Offline,
    Revoked,
}

impl DevicePresenceSection {
    pub fn title(self) -> &'static str {
        match self {
            DevicePresenceSection::Online => "Online devices",
            DevicePresenceSection::Offline => "Offline devices",
            DevicePresenceSection::Revoked => "Revoked devices",
        }
    }

    fn sort_rank(self) -> u8 {
        match self {
            DevicePresenceSection::Online => 0,
            DevicePresenceSection::Offline => 1,
            DevicePresenceSection::Revoked => 2,
        }
    }
}

pub fn unix_time_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn device_display_name(device: &crate::devices::DeviceStatusRow) -> String {
    if device.name.trim().is_empty() {
        device.device_id.chars().take(10).collect()
    } else {
        device.name.clone()
    }
}

pub fn device_status_active(state: &AppState, device_id: &str) -> bool {
    state
        .device_playback
        .active_device_id
        .as_deref()
        .is_some_and(|active| active == device_id)
        || state
            .device_playback
            .remote
            .get(device_id)
            .is_some_and(|snapshot| snapshot.active)
}

pub fn device_status_online(
    state: &AppState,
    device: &crate::devices::DeviceStatusRow,
    now_ms: i64,
) -> bool {
    device.is_self
        || device.device_id == state.device_playback.self_device_id
        || device
            .last_seen_ms
            .is_some_and(|seen| now_ms.saturating_sub(seen) <= DEVICE_ONLINE_TTL_MS)
        || state
            .device_playback
            .remote
            .get(&device.device_id)
            .is_some_and(|snapshot| {
                now_ms.saturating_sub(snapshot.updated_at_ms) <= DEVICE_ONLINE_TTL_MS
            })
}

pub fn device_presence_section(
    state: &AppState,
    device: &crate::devices::DeviceStatusRow,
    now_ms: i64,
) -> DevicePresenceSection {
    if device.revoked {
        DevicePresenceSection::Revoked
    } else if device_status_online(state, device, now_ms) {
        DevicePresenceSection::Online
    } else {
        DevicePresenceSection::Offline
    }
}

pub fn device_status_order(state: &AppState) -> Vec<usize> {
    let Some(status) = &state.federation.devices else {
        return Vec::new();
    };
    let now = unix_time_ms();
    let mut indices: Vec<usize> = status
        .devices
        .iter()
        .enumerate()
        .filter_map(|(index, device)| (!device.revoked).then_some(index))
        .collect();
    indices.sort_by(|left, right| {
        let left_device = &status.devices[*left];
        let right_device = &status.devices[*right];
        let left_section = device_presence_section(state, left_device, now).sort_rank();
        let right_section = device_presence_section(state, right_device, now).sort_rank();
        (
            left_section,
            !device_status_active(state, &left_device.device_id),
            !left_device.is_self,
            device_display_name(left_device).to_ascii_lowercase(),
            left_device.device_id.as_str(),
        )
            .cmp(&(
                right_section,
                !device_status_active(state, &right_device.device_id),
                !right_device.is_self,
                device_display_name(right_device).to_ascii_lowercase(),
                right_device.device_id.as_str(),
            ))
    });
    indices
}

/// Secondary settings share actions but have independent navigation.
pub fn additional_settings_rows(state: &AppState) -> Vec<SettingsRow> {
    let mut rows = vec![
        SettingsRow::MusicDirectory,
        SettingsRow::PodcastRetention,
        SettingsRow::CheckUpdate,
        SettingsRow::InstallUpdate,
    ];
    rows.push(SettingsRow::VisualizationClock);
    rows.extend(
        state
            .visualizer
            .scripts
            .iter()
            .enumerate()
            .map(|(index, _)| SettingsRow::VisualizationScript(index)),
    );
    rows.push(SettingsRow::VisualizationNew);
    if !state.visualizer.scripts.is_empty() {
        rows.push(SettingsRow::VisualizationEdit);
    }
    rows
}

pub fn settings_rows(state: &AppState) -> Vec<SettingsRow> {
    let mut rows = vec![SettingsRow::AdditionalSettings, SettingsRow::StatusDetails];
    rows.extend(FedRow::ALL.into_iter().map(SettingsRow::Federation));
    rows.push(SettingsRow::DeviceName);
    rows.push(SettingsRow::DeviceInvite);
    rows.push(SettingsRow::DeviceConnect);
    rows.push(SettingsRow::DeviceSyncNow);
    rows.push(SettingsRow::DeviceLeaveGroup);
    rows.extend(
        device_status_order(state)
            .into_iter()
            .map(SettingsRow::Device),
    );
    rows.extend(SimilarityRow::ALL.into_iter().map(SettingsRow::Similarity));
    rows
}

/// Federation settings mirror + the latest status snapshot for Settings.
#[derive(Debug, Default)]
pub struct FederationTab {
    pub settings: crate::federation::FedSettings,
    pub status: Option<crate::federation::FedStatus>,
    pub devices: Option<crate::devices::DeviceSyncStatus>,
    pub publishing: bool,
    pub device_syncing: bool,
}

#[derive(Debug, Default)]
pub struct SimilarityTab {
    pub settings: crate::config::settings::SimilaritySettings,
    pub status: crate::similarity::SimilarityStatus,
}

/// Playlists eligible as add-targets (the virtual Likes playlist is managed
/// through likes, not direct adds).
pub fn addable_playlists(state: &AppState) -> Vec<(i64, String)> {
    match &state.playlists.list {
        Some(Loadable::Ready(list)) => list
            .iter()
            .filter(|p| p.kind != "likes")
            .map(|p| (p.id, p.title.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Command line (`:`), vim-style. Lives on the Main screen status bar.
#[derive(Debug, Default)]
pub struct Cmdline {
    pub active: bool,
    pub input: LineEdit,
    /// A live command (search) applied effects during this session; Esc
    /// undoes them, Enter keeps them.
    pub live: bool,
    /// Commands committed during this process, oldest first.
    pub history: Vec<String>,
    /// Entry currently recalled with Up/Down. `None` is the editable draft
    /// after the newest history entry.
    history_index: Option<usize>,
    history_draft: String,
}

impl Cmdline {
    const HISTORY_LIMIT: usize = 100;

    pub fn begin_history_navigation(&mut self) {
        self.history_index = None;
        self.history_draft.clear();
    }

    pub fn remember(&mut self, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        if self.history.last().is_none_or(|last| last != value) {
            self.history.push(value.to_string());
            if self.history.len() > Self::HISTORY_LIMIT {
                self.history.remove(0);
            }
        }
        self.begin_history_navigation();
    }

    pub fn history_previous(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        let index = match self.history_index {
            Some(index) => index.saturating_sub(1),
            None => {
                self.history_draft = self.input.as_str().to_string();
                self.history.len() - 1
            }
        };
        self.history_index = Some(index);
        self.input = LineEdit::new(self.history[index].clone());
        true
    }

    pub fn history_next(&mut self) -> bool {
        let Some(index) = self.history_index else {
            return false;
        };
        if index + 1 < self.history.len() {
            self.history_index = Some(index + 1);
            self.input = LineEdit::new(self.history[index + 1].clone());
        } else {
            self.history_index = None;
            self.input = LineEdit::new(std::mem::take(&mut self.history_draft));
        }
        true
    }
}

#[cfg(test)]
mod cmdline_history_tests {
    use super::Cmdline;
    use crate::app::input::LineEdit;

    #[test]
    fn history_walks_oldest_and_restores_the_draft() {
        let mut cmdline = Cmdline::default();
        cmdline.remember("volume 20");
        cmdline.remember("/ambient");
        cmdline.input = LineEdit::new("unfinished");

        assert!(cmdline.history_previous());
        assert_eq!(cmdline.input.as_str(), "/ambient");
        assert!(cmdline.history_previous());
        assert_eq!(cmdline.input.as_str(), "volume 20");
        assert!(cmdline.history_previous());
        assert_eq!(cmdline.input.as_str(), "volume 20");
        assert!(cmdline.history_next());
        assert_eq!(cmdline.input.as_str(), "/ambient");
        assert!(cmdline.history_next());
        assert_eq!(cmdline.input.as_str(), "unfinished");
    }

    #[test]
    fn history_deduplicates_consecutive_commands() {
        let mut cmdline = Cmdline::default();
        cmdline.remember("q");
        cmdline.remember(" q ");
        assert_eq!(cmdline.history, vec!["q"]);
    }
}

/// Live search state driven by the `:/query` command.
#[derive(Debug, Clone)]
pub enum SimilaritySearchHit {
    Local {
        track: TrackItem,
        score: f32,
        embedding_signature: [u8; music_dht::similarity::SIMILARITY_SIGNATURE_BYTES],
    },
    Federated {
        track: crate::federation::FedTrack,
        score: f32,
        embedding_signature: Option<[u8; music_dht::similarity::SIMILARITY_SIGNATURE_BYTES]>,
    },
}

impl SimilaritySearchHit {
    pub fn score(&self) -> f32 {
        match self {
            Self::Local { score, .. } | Self::Federated { score, .. } => *score,
        }
    }

    pub fn embedding_signature(
        &self,
    ) -> Option<[u8; music_dht::similarity::SIMILARITY_SIGNATURE_BYTES]> {
        match self {
            Self::Local {
                embedding_signature,
                ..
            } => Some(*embedding_signature),
            Self::Federated {
                embedding_signature,
                ..
            } => *embedding_signature,
        }
    }

    pub fn track_item(&self) -> TrackItem {
        match self {
            Self::Local { track, .. } => track.clone(),
            Self::Federated { track, .. } => crate::federation::pending_track(track),
        }
    }

    pub fn federated_track(&self) -> Option<&crate::federation::FedTrack> {
        match self {
            Self::Federated { track, .. } => Some(track),
            Self::Local { .. } => None,
        }
    }

    pub fn primary_artist_key(&self) -> String {
        match self {
            Self::Local { track, .. } => track
                .artists
                .first()
                .map(|artist| music_dht::normalize_name(&artist.name))
                .unwrap_or_default(),
            Self::Federated { track, .. } => track
                .artist_names
                .first()
                .map(|artist| music_dht::normalize_name(artist))
                .unwrap_or_default(),
        }
    }

    pub fn content_key(&self) -> String {
        match self {
            Self::Local { track, .. } => track
                .content_id
                .clone()
                .unwrap_or_else(|| track.key().to_string()),
            Self::Federated { track, .. } => track
                .content_id
                .clone()
                .unwrap_or_else(|| format!("remote:{}:{}", track.owner, track.item_id)),
        }
    }
}

#[derive(Debug, Default)]
pub struct SearchState {
    pub query: String,
    pub loading: bool,
    pub results: Option<SearchResults>,
    /// Tracks found on the federated network (empty while federation is
    /// off); rendered as a separate, marked section.
    pub fed_tracks: Vec<crate::federation::FedTrack>,
    /// Artists a federated card can be opened for — from artist records and
    /// from the artist names of matching tracks.
    pub fed_artists: Vec<crate::federation::FedArtistHit>,
    /// Public podcast cards (type `podcast`), listed after the federated
    /// tracks; Enter opens the card.
    pub fed_podcasts: Vec<crate::podcasts::discovery::PodcastHit>,
    /// The federated music search is running.
    pub fed_loading: bool,
    /// The podcast search in the discovery overlay is running (separately,
    /// so the music results never wait for it).
    pub fed_podcasts_loading: bool,
    /// Seeds pinned above the local and federated matches.
    pub similarity_sources: Vec<TrackItem>,
    pub similarity_tracks: Vec<SimilaritySearchHit>,
    pub similarity_stats: Option<crate::federation::SimilaritySearchStats>,
    pub similarity_error: Option<String>,
}

impl SearchState {
    /// Rows the cursor can reach in a text search: local artists, releases
    /// and tracks, then federated artists, tracks and podcasts.
    pub fn total_len(&self) -> usize {
        self.results.as_ref().map_or(0, SearchResults::len)
            + self.fed_artists.len()
            + self.fed_tracks.len()
            + self.fed_podcasts.len()
    }

    /// Something federated is shown (or still loading).
    pub fn has_federated(&self) -> bool {
        !self.fed_tracks.is_empty()
            || !self.fed_artists.is_empty()
            || !self.fed_podcasts.is_empty()
            || self.fed_loading
            || self.fed_podcasts_loading
    }

    pub fn similarity_len(&self) -> usize {
        self.similarity_sources.len() + self.similarity_tracks.len()
    }

    pub fn similarity_track(&self, index: usize) -> Option<TrackItem> {
        if let Some(track) = self.similarity_sources.get(index) {
            return Some(track.clone());
        }
        self.similarity_tracks
            .get(index.checked_sub(self.similarity_sources.len())?)
            .map(SimilaritySearchHit::track_item)
    }

    pub fn similarity_fed_track(&self, index: usize) -> Option<&crate::federation::FedTrack> {
        self.similarity_tracks
            .get(index.checked_sub(self.similarity_sources.len())?)?
            .federated_track()
    }

    pub fn similarity_key(&self, index: usize) -> Option<String> {
        if let Some(track) = self.similarity_sources.get(index) {
            return Some(format!("source:{}", track.key()));
        }
        self.similarity_tracks
            .get(index.checked_sub(self.similarity_sources.len())?)
            .map(SimilaritySearchHit::content_key)
    }

    pub fn similarity_index_for_key(&self, key: &str) -> Option<usize> {
        if let Some(source) = key.strip_prefix("source:") {
            return self
                .similarity_sources
                .iter()
                .position(|t| t.key().to_string() == source);
        }
        self.similarity_tracks
            .iter()
            .position(|hit| hit.content_key() == key)
            .map(|i| i + self.similarity_sources.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Global,
    Playlists,
    Queue,
    Podcasts,
    Federation,
    Logs,
}

impl Tab {
    /// Display, Tab/Shift+Tab and `GoToTab` index order (`1`..`6`). Changing
    /// it changes what `GoToTab(n)` means in users' keymap files: bump
    /// `config::keymap::KEYMAP_VERSION` and remap older files in memory.
    pub const ALL: [Tab; 6] = [
        Tab::Global,
        Tab::Playlists,
        Tab::Queue,
        Tab::Podcasts,
        Tab::Federation,
        Tab::Logs,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Global => "Library",
            Tab::Playlists => "Playlists",
            Tab::Queue => "Queue",
            Tab::Podcasts => "Podcasts",
            Tab::Federation => "Settings",
            Tab::Logs => "Logs",
        }
    }

    /// Abbreviated title for the tab bar on narrow terminals.
    pub fn short_title(self) -> &'static str {
        match self {
            Tab::Global => "Lib",
            Tab::Playlists => "Lists",
            Tab::Queue => "Queue",
            Tab::Podcasts => "Pods",
            Tab::Federation => "Set",
            Tab::Logs => "Logs",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap()
    }

    pub fn from_index(index: usize) -> Option<Tab> {
        Self::ALL.get(index).copied()
    }

    pub fn next(self) -> Tab {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Tab {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    pub fn key_context(self) -> KeyContext {
        match self {
            Tab::Global => KeyContext::Library,
            Tab::Playlists => KeyContext::Playlists,
            Tab::Queue => KeyContext::Queue,
            Tab::Podcasts => KeyContext::Podcasts,
            Tab::Federation => KeyContext::Federation,
            Tab::Logs => KeyContext::Logs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    One,
    All,
}

impl RepeatMode {
    pub fn label(self) -> &'static str {
        match self {
            RepeatMode::Off => "off",
            RepeatMode::One => "one",
            RepeatMode::All => "all",
        }
    }

    pub fn next(self) -> RepeatMode {
        match self {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        }
    }
}

/// Playback state mirrored for the UI: the queue, the loaded track and the
/// position polled from the audio thread on every tick.
#[derive(Debug, Clone)]
pub struct PlayerBar {
    pub queue: Vec<TrackItem>,
    pub queue_pos: usize,
    /// Exclusive end of the contiguous "play next" block built by
    /// sequential `a` actions. New `a` additions are inserted here.
    pub play_next_end: Option<usize>,
    pub current: Option<TrackItem>,
    /// A track is loaded (playing or paused); false = stopped.
    pub playing: bool,
    pub paused: bool,
    pub position_secs: f64,
    pub audio_analysis: crate::player::AudioAnalysisSnapshot,
    /// Epoch seconds when the current track started (for history reports).
    pub track_started_at: Option<i64>,
    /// Stable id reused for every report of the current playback session.
    pub listen_id: Option<String>,
    /// Queue index already enqueued in the audio thread for gapless play.
    pub prefetched_pos: Option<usize>,
    pub volume: u8,
    pub shuffle: bool,
    /// Stable track keys in pre-shuffle order; restores the queue when
    /// shuffle is turned off.
    pub original_order: Option<Vec<String>>,
    pub repeat: RepeatMode,
}

impl Default for PlayerBar {
    fn default() -> Self {
        Self {
            queue: Vec::new(),
            queue_pos: 0,
            play_next_end: None,
            current: None,
            playing: false,
            paused: false,
            position_secs: 0.0,
            audio_analysis: crate::player::AudioAnalysisSnapshot::default(),
            track_started_at: None,
            listen_id: None,
            prefetched_pos: None,
            original_order: None,
            volume: 80,
            shuffle: false,
            repeat: RepeatMode::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DevicePlaybackRole {
    #[default]
    Active,
    Control,
    Jam,
}

impl DevicePlaybackRole {
    pub fn label(self) -> &'static str {
        match self {
            DevicePlaybackRole::Active => "active",
            DevicePlaybackRole::Control => "control",
            DevicePlaybackRole::Jam => "jam",
        }
    }
}

#[derive(Debug, Default)]
pub struct DevicePlaybackState {
    pub(crate) control: super::remote_playback::RemotePlayback,
    pub config: music_dht::playback::Config,
    pub role: DevicePlaybackRole,
    pub self_device_id: String,
    pub self_device_name: String,
    pub active_device_id: Option<String>,
    pub active_device_name: Option<String>,
    pub online_devices: usize,
    pub local_idle_since_ms: Option<i64>,
    pub remote: BTreeMap<String, crate::devices::PlaybackSnapshot>,
    pub last_remote_snapshot: Option<crate::devices::PlaybackSnapshot>,
    pub jam_host: bool,
}

impl DevicePlaybackState {
    pub fn is_control(&self) -> bool {
        self.role == DevicePlaybackRole::Control
            || (self.role == DevicePlaybackRole::Jam && !self.jam_host)
    }

    pub fn is_audio_owner(&self) -> bool {
        self.role == DevicePlaybackRole::Active
            || (self.role == DevicePlaybackRole::Jam && self.jam_host)
    }

    pub fn active_label(&self) -> String {
        self.active_device_name
            .clone()
            .or_else(|| self.active_device_id.clone())
            .unwrap_or_else(|| "this device".to_string())
    }
}

// ---------------------------------------------------------------------------
// Podcasts tab
// ---------------------------------------------------------------------------

/// Episodes loaded per page; the next page loads when the cursor nears the end.
pub const PODCAST_EPISODE_PAGE: usize = 500;
/// "Add podcast" and "Check all" rows above the subscriptions.
pub const PODCAST_ACTION_ROWS: usize = 2;

/// State of the podcast store (`podcasts.sqlite3`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PodcastStoreStatus {
    #[default]
    Opening,
    Ready,
    /// The store could not be opened (newer schema, foreign file, I/O). The
    /// file was left unchanged; only the Podcasts tab is unavailable.
    Failed(String),
}

/// A subscribed podcast with its local fetch state.
#[derive(Debug, Clone, PartialEq)]
pub struct PodcastRow {
    pub summary: furumi_library::podcasts::PodcastSummary,
    pub fetch: furumi_library::podcasts::FetchState,
}

impl PodcastRow {
    pub fn id(&self) -> &music_dht::podcast::PodcastId {
        &self.summary.podcast_id
    }

    pub fn title(&self) -> &str {
        &self.summary.meta.title
    }
}

/// One row of the subscriptions list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PodcastListRow {
    Add,
    RefreshAll,
    /// Index into the loaded podcasts.
    Podcast(usize),
}

/// One row of a podcast's season list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeasonRow {
    All,
    /// Index into the loaded seasons.
    Group(usize),
}

/// The podcast opened from the list: its season list (when the feed has
/// seasons) and the episode list of the chosen group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedPodcast {
    pub podcast_id: music_dht::podcast::PodcastId,
    /// Season list cursor; `None` when the podcast has no seasons and its
    /// episodes open directly.
    pub season_cursor: Option<usize>,
    /// The episode group shown; `None` while the season list is shown.
    pub season: Option<furumi_library::podcasts::SeasonFilter>,
    pub episode_cursor: usize,
}

/// The episode list of the opened group, loaded page by page.
#[derive(Debug, Clone)]
pub struct EpisodeList {
    /// Request sequence: results of older requests are dropped.
    pub seq: u64,
    /// Query of the first page (`offset` 0, `limit` one page).
    pub query: furumi_library::podcasts::EpisodeQuery,
    pub items: Vec<furumi_library::podcasts::EpisodeListItem>,
    /// The first page of `query` is in flight (`items` may still hold the
    /// previous result, so the list does not flash empty).
    pub loading: bool,
    pub loading_more: bool,
    /// Every matching episode is loaded.
    pub complete: bool,
    pub error: Option<String>,
    /// Episode to keep the cursor on when the first page arrives.
    pub focus: Option<music_dht::podcast::EpisodeId>,
}

/// Podcasts tab: subscriptions, seasons and episodes from the podcast store.
/// Nothing here touches SQLite or the network; see `app::podcast_runtime`.
#[derive(Debug, Default)]
pub struct PodcastsTab {
    pub store: PodcastStoreStatus,
    /// Subscribed podcasts; `None` until the first load.
    pub list: Option<Loadable<Vec<PodcastRow>>>,
    /// Cursor over [`PodcastsTab::list_rows`] (action rows first).
    pub selected: usize,
    pub opened: Option<OpenedPodcast>,
    /// Season groups of the opened podcast.
    pub seasons: Option<(
        music_dht::podcast::PodcastId,
        Loadable<Vec<furumi_library::podcasts::SeasonSummary>>,
    )>,
    pub episodes: Option<EpisodeList>,
    /// Episode search text (titles and descriptions).
    pub search: String,
    pub played: furumi_library::podcasts::PlayedFilter,
    pub sort: furumi_library::podcasts::EpisodeSort,
    /// Feeds with a refresh in flight (spinner and request de-duplication).
    pub refreshing: HashSet<music_dht::podcast::PodcastId>,
    pub subscribing: bool,
    /// Podcast to select once the reloaded list arrives.
    pub pending_select: Option<music_dht::podcast::PodcastId>,
    /// Last episode request sequence handed out.
    pub episode_seq: u64,
    /// This device's public discovery publications (last reconciler pass).
    pub publication: crate::podcasts::publication::PublicationReport,
    /// A share check or share decision is being written.
    pub share_busy: HashSet<music_dht::podcast::PodcastId>,
}

impl PodcastsTab {
    pub fn podcasts(&self) -> &[PodcastRow] {
        match &self.list {
            Some(Loadable::Ready(list)) => list,
            _ => &[],
        }
    }

    pub fn podcast(&self, id: &music_dht::podcast::PodcastId) -> Option<&PodcastRow> {
        self.podcasts().iter().find(|row| row.id() == id)
    }

    /// This device is subscribed to the podcast of a public card: under the
    /// card's id or under the id its origin URL resolves to here (a feed
    /// alias of a podcast subscribed earlier).
    pub fn subscribed_to(&self, hit: &crate::podcasts::discovery::PodcastHit) -> bool {
        hit.ids().into_iter().any(|id| self.podcast(id).is_some())
    }

    pub fn list_rows(&self) -> Vec<PodcastListRow> {
        let mut rows = vec![PodcastListRow::Add, PodcastListRow::RefreshAll];
        rows.extend((0..self.podcasts().len()).map(PodcastListRow::Podcast));
        rows
    }

    /// The opened podcast, or the one under the list cursor.
    pub fn current_podcast(&self) -> Option<&PodcastRow> {
        if let Some(opened) = &self.opened {
            return self.podcast(&opened.podcast_id);
        }
        match self.list_rows().get(self.selected)? {
            PodcastListRow::Podcast(index) => self.podcasts().get(*index),
            _ => None,
        }
    }

    /// Season groups of the opened podcast, when loaded.
    pub fn opened_seasons(&self) -> Option<&[furumi_library::podcasts::SeasonSummary]> {
        let opened = self.opened.as_ref()?;
        match &self.seasons {
            Some((id, Loadable::Ready(seasons))) if *id == opened.podcast_id => Some(seasons),
            _ => None,
        }
    }

    pub fn season_rows(&self) -> Vec<SeasonRow> {
        let mut rows = vec![SeasonRow::All];
        rows.extend((0..self.opened_seasons().map_or(0, <[_]>::len)).map(SeasonRow::Group));
        rows
    }

    /// Whether the episode list (rather than the season list) is shown.
    pub fn showing_episodes(&self) -> bool {
        self.opened
            .as_ref()
            .is_some_and(|opened| opened.season.is_some())
    }

    /// Episodes of the opened group, when they belong to it.
    pub fn opened_episodes(&self) -> Option<&EpisodeList> {
        let opened = self.opened.as_ref()?;
        let season = opened.season?;
        self.episodes.as_ref().filter(|list| {
            list.query.podcast_id == opened.podcast_id && list.query.season == season
        })
    }

    pub fn selected_episode(&self) -> Option<&furumi_library::podcasts::EpisodeListItem> {
        let opened = self.opened.as_ref()?;
        let list = self.opened_episodes()?;
        list.items.get(opened.episode_cursor)
    }

    /// The selected episode as a queue item (explicit podcast source).
    pub fn selected_episode_track(&self) -> Option<TrackItem> {
        let item = self.selected_episode()?;
        let row = self.podcast(&item.episode.podcast_id)?;
        let mut episode = item.episode.to_ref(&row.summary.meta);
        episode.progress_generation = item.progress.as_ref().map(|record| record.generation);
        Some(TrackItem::podcast_episode(episode))
    }
}

/// Single source of truth for the UI. Mutated only by `update()` and the
/// event handlers in the main loop; views render from `&AppState`.
#[derive(Debug, Default)]
pub struct AppState {
    pub updater: crate::updater::State,
    pub active_tab: Tab,
    pub should_quit: bool,
    pub shutting_down: bool,
    /// Double-press quit confirmation: set by the first Quit press, expires
    /// after a short window (any other action also cancels it).
    pub quit_armed_until: Option<std::time::Instant>,
    pub help_visible: bool,
    pub pending_keys: Option<String>,
    pub status_message: Option<String>,
    pub spinner_frame: usize,
    pub settings_cursor: usize,
    /// Kept open underneath child dialogs and asynchronous confirmations.
    pub additional_settings_open: bool,
    pub additional_settings_cursor: usize,
    /// Root for music permanently downloaded from federation peers.
    pub music_dir: std::path::PathBuf,
    pub music_dir_changing: bool,
    pub podcast_retention_days: u32,
    pub podcast_downloads: std::collections::HashSet<String>,
    pub podcast_downloading: std::collections::HashSet<String>,
    pub player: PlayerBar,
    pub(crate) lyrics: super::lyrics::Playback,
    pub device_playback: DevicePlaybackState,
    pub jam: crate::jam::JamStatus,
    pub visualizer: crate::visualizer::VisualizerState,
    pub status_visualizer: crate::visualizer::status::State,
    pub global: GlobalTab,
    pub artist_views: HashMap<i64, Loadable<ArtistDetail>>,
    /// Federated card data that enriches a local artist page in-place.
    pub artist_fed_views: HashMap<i64, Loadable<crate::federation::FedArtistCard>>,
    pub release_views: HashMap<i64, Loadable<ReleaseDetail>>,
    /// Federated tracks that enrich an already-open local release view.
    pub release_fed_views: HashMap<i64, Loadable<crate::federation::FedRelease>>,
    pub(super) card_enrichment: super::enrichment::RefreshState,
    pub playlists: PlaylistsTab,
    pub playlist_views: HashMap<i64, Loadable<PlaylistDetail>>,
    /// Liked local-library content ids, for the ♥ markers everywhere tracks are shown.
    pub likes: HashSet<String>,
    /// Liked federated tracks (DHT item ids and content ids) — likes that
    /// reference peers' tracks without downloading them.
    pub fed_likes: HashSet<String>,
    /// Content ids that currently have a local playable file.
    pub local_content_ids: HashSet<String>,
    pub likes_loaded: bool,
    /// The local and federated markers have both loaded successfully at least once.
    pub(super) likes_ready: bool,
    pub local_content_ids_loaded: bool,
    pub local_library_stats: Option<Loadable<crate::library::LocalLibraryStats>>,
    pub listen_history: Option<Loadable<Vec<crate::library::ListenHistoryEntry>>>,
    pub logs: LogsTab,
    pub queue_tab: QueueTab,
    pub federation: FederationTab,
    pub similarity: SimilarityTab,
    pub(super) radio: super::radio::Radio,
    pub podcasts: PodcastsTab,
    /// The one federated artist card being viewed (name + loading state);
    /// opening another card replaces it.
    pub fed_artist_view: Option<(String, Loadable<crate::federation::FedArtistCard>)>,
    pub track_selection: TrackSelection,
    /// Shift-J jump in flight: focus this (release, track) once the release
    /// view finishes loading.
    pub pending_release_focus: Option<(i64, i64)>,
    /// Where a Shift-J jump came from (tab, stack depth of the pushed
    /// view): Esc from that view returns to the origin tab instead of
    /// unwinding the Global stack.
    pub jump_origin: Option<(Tab, usize)>,
    pub popup: Option<Popup>,
    pub cmdline: Cmdline,
    pub search: SearchState,
    /// Shared image cache keyed by `art::cache_key(url, w, h)`; reused by
    /// every view that shows artwork.
    pub art: HashMap<String, ArtState>,
}

impl AppState {
    pub fn artist_federation_loading(&self, id: i64) -> bool {
        self.card_enrichment
            .is_loading(super::enrichment::Card::Artist(id))
            || matches!(self.artist_fed_views.get(&id), Some(Loadable::Loading))
    }

    pub fn release_federation_loading(&self, id: i64) -> bool {
        self.card_enrichment
            .is_loading(super::enrichment::Card::Release(id))
            || matches!(self.release_fed_views.get(&id), Some(Loadable::Loading))
    }

    pub fn advance_spinner(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
    }

    pub fn spinner(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_frame % FRAMES.len()]
    }

    pub fn connected_devices_enabled(&self) -> bool {
        self.federation.settings.enabled && !self.federation.settings.network_id.trim().is_empty()
    }

    pub fn fed_track_liked(&self, fed: &crate::federation::FedTrack) -> bool {
        self.fed_likes.contains(&fed.item_id)
            || fed
                .content_id
                .as_deref()
                .and_then(music_dht::normalize_content_id)
                .is_some_and(|content_id| {
                    self.likes.contains(&content_id) || self.fed_likes.contains(&content_id)
                })
    }

    pub fn fed_card_track_liked(&self, track: &crate::federation::FedCardTrack) -> bool {
        track
            .content_id
            .as_deref()
            .and_then(music_dht::normalize_content_id)
            .is_some_and(|content_id| {
                self.likes.contains(&content_id) || self.fed_likes.contains(&content_id)
            })
            || track
                .sources
                .iter()
                .any(|(_, item_id)| self.fed_likes.contains(item_id))
    }

    pub fn content_id_local(&self, content_id: &str) -> bool {
        music_dht::normalize_content_id(content_id)
            .is_some_and(|content_id| self.local_content_ids.contains(&content_id))
    }

    pub fn fed_track_local(&self, track: &crate::federation::FedTrack) -> bool {
        track
            .content_id
            .as_deref()
            .is_some_and(|content_id| self.content_id_local(content_id))
    }

    pub fn fed_card_track_local(&self, track: &crate::federation::FedCardTrack) -> bool {
        track
            .content_id
            .as_deref()
            .is_some_and(|content_id| self.content_id_local(content_id))
    }

    pub fn track_content_local(&self, track: &TrackItem) -> bool {
        track_content_id(track)
            .is_some_and(|content_id| self.local_content_ids.contains(&content_id))
    }

    pub fn track_liked(&self, track: &TrackItem) -> bool {
        track_content_id(track)
            .is_some_and(|id| self.likes.contains(&id) || self.fed_likes.contains(&id))
            || track
                .fed
                .as_ref()
                .is_some_and(|fed| self.fed_likes.contains(&fed.item_id))
    }
}

pub fn artist_fed_card(state: &AppState, id: i64) -> Option<&crate::federation::FedArtistCard> {
    match state.artist_fed_views.get(&id) {
        Some(Loadable::Ready(card)) => Some(card),
        _ => None,
    }
}

/// The tracklist rendered and played by an opened release. When federation
/// has supplied a matching release, local rows remain authoritative and only
/// tracks that are not already present locally are appended.
pub fn release_tracks(state: &AppState, id: i64, detail: &ReleaseDetail) -> Vec<TrackItem> {
    let mut tracks = detail.tracks.clone();
    if !state.global.filters.source_mode.includes_network() {
        return tracks;
    }
    let Some(Loadable::Ready(fed_release)) = state.release_fed_views.get(&id) else {
        return tracks;
    };
    for fed in &fed_release.tracks {
        let Some((owner, item_id)) = fed.sources.first().cloned() else {
            continue;
        };
        let fed_content_id = fed
            .content_id
            .as_deref()
            .and_then(music_dht::normalize_content_id);
        let already_local = tracks.iter().any(|local| {
            let same_content = fed_content_id.is_some()
                && track_content_id(local).as_deref() == fed_content_id.as_deref();
            let same_position = local.track_number == fed.track_number
                || local.track_number.is_none()
                || fed.track_number.is_none();
            same_content
                || (music_dht::normalize_name(&local.title)
                    == music_dht::normalize_name(&fed.title)
                    && same_position)
        });
        if already_local {
            continue;
        }
        let names = if fed.artists.is_empty() {
            detail
                .artists
                .iter()
                .map(|artist| artist.name.clone())
                .collect()
        } else {
            fed.artists.clone()
        };
        let featured_artists = fed.featured_artists.clone();
        tracks.push(crate::federation::pending_track(
            &crate::federation::FedTrack {
                item_id,
                owner,
                own: false,
                title: fed.title.clone(),
                artist_names: names,
                featured_artist_names: featured_artists,
                year: fed_release.year.or(detail.year),
                duration_seconds: fed.duration_seconds.map(|seconds| seconds.round() as i64),
                content_id: fed.content_id.clone(),
                release_title: Some(detail.title.clone()),
                track_number: fed.track_number,
                disc_number: fed.disc_number,
            },
        ));
    }
    tracks.sort_by_key(|track| {
        (
            track.disc_number.unwrap_or(1),
            track.track_number.unwrap_or(i32::MAX),
        )
    });
    tracks
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtistCursorAnchor {
    TopTrack(i64),
    Release {
        local_id: Option<i64>,
        title_key: String,
    },
    FeaturedTrack(i64),
}

pub fn artist_cursor_anchor(state: &AppState, id: i64) -> Option<ArtistCursorAnchor> {
    let Some(GlobalView::Artist {
        id: current_id,
        cursor,
    }) = state.global.stack.last()
    else {
        return None;
    };
    if *current_id != id {
        return None;
    }
    let Some(Loadable::Ready(detail)) = state.artist_views.get(&id) else {
        return None;
    };
    if *cursor < detail.top_tracks.len() {
        return detail
            .top_tracks
            .get(*cursor)
            .map(|track| ArtistCursorAnchor::TopTrack(track.id));
    }

    let releases = artist_merged_releases(state, id, detail);
    let release_order = artist_release_display_order(&releases);
    let release_position = cursor.checked_sub(detail.top_tracks.len())?;
    if let Some(&slot_index) = release_order.get(release_position) {
        let slot = &releases[slot_index];
        let local_id = slot
            .local_index
            .and_then(|index| detail.releases.get(index))
            .map(|release| release.id);
        return Some(ArtistCursorAnchor::Release {
            local_id,
            title_key: release_merge_key(&slot.title),
        });
    }

    let featured_position = cursor.checked_sub(detail.top_tracks.len() + release_order.len())?;
    detail
        .featured_tracks
        .get(featured_position)
        .map(|track| ArtistCursorAnchor::FeaturedTrack(track.id))
}

pub fn restore_artist_cursor_anchor(
    state: &mut AppState,
    id: i64,
    anchor: Option<ArtistCursorAnchor>,
) {
    let Some(anchor) = anchor else {
        return;
    };
    let Some(Loadable::Ready(detail)) = state.artist_views.get(&id) else {
        return;
    };
    let releases = artist_merged_releases(state, id, detail);
    let release_order = artist_release_display_order(&releases);
    let next_cursor = match anchor {
        ArtistCursorAnchor::TopTrack(track_id) => detail
            .top_tracks
            .iter()
            .position(|track| track.id == track_id),
        ArtistCursorAnchor::Release {
            local_id,
            title_key,
        } => release_order
            .iter()
            .position(|&slot_index| {
                let slot = &releases[slot_index];
                if let Some(wanted_id) = local_id {
                    let local_matches = slot
                        .local_index
                        .and_then(|index| detail.releases.get(index))
                        .is_some_and(|release| release.id == wanted_id);
                    if local_matches {
                        return true;
                    }
                }
                release_merge_key(&slot.title) == title_key
            })
            .map(|position| detail.top_tracks.len() + position),
        ArtistCursorAnchor::FeaturedTrack(track_id) => detail
            .featured_tracks
            .iter()
            .position(|track| track.id == track_id)
            .map(|position| detail.top_tracks.len() + release_order.len() + position),
    };
    let Some(next_cursor) = next_cursor else {
        return;
    };
    if let Some(GlobalView::Artist {
        id: current_id,
        cursor,
    }) = state.global.stack.last_mut()
        && *current_id == id
    {
        *cursor = next_cursor;
    }
}

pub fn artist_merged_releases(
    state: &AppState,
    id: i64,
    detail: &ArtistDetail,
) -> Vec<ArtistReleaseSlot> {
    let mut slots: Vec<ArtistReleaseSlot> = detail
        .releases
        .iter()
        .enumerate()
        .map(|(index, release)| ArtistReleaseSlot {
            title: release.title.clone(),
            release_type: release.release_type.clone(),
            year: release.year,
            cover_path: release.cover_path.clone(),
            local_index: Some(index),
            fed_index: None,
            local_track_count: release.track_count.max(0) as usize,
            total_track_count: release.track_count.max(0) as usize,
            availability: release.availability,
        })
        .collect();

    if !state.global.filters.source_mode.includes_network() {
        return slots;
    }

    let mut by_key: HashMap<String, usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(slot_index, release)| {
            let key = release_merge_key(&release.title);
            (!key.is_empty()).then_some((key, slot_index))
        })
        .collect();

    let Some(card) = artist_fed_card(state, id) else {
        return slots;
    };
    for (fed_index, release) in card.releases.iter().enumerate() {
        let key = release_merge_key(&release.title);
        let existing = by_key.get(&key).copied();
        let local_from_fed = release
            .tracks
            .iter()
            .filter(|track| state.fed_card_track_local(track))
            .count();
        let fed_total = release.tracks.len();
        let local_count = existing
            .and_then(|slot_index| slots.get(slot_index))
            .map(|slot| slot.local_track_count)
            .unwrap_or(0)
            .max(local_from_fed);
        let availability =
            fed_release_slot_availability(local_count, fed_total, existing.is_some());
        match existing {
            Some(slot_index) => {
                let slot = &mut slots[slot_index];
                slot.fed_index = Some(fed_index);
                slot.release_type = prefer_text(&slot.release_type, &release.release_type);
                slot.year = slot.year.or(release.year);
                if slot.cover_path.is_none() {
                    slot.cover_path = release.cover_path.clone();
                }
                slot.total_track_count = slot.total_track_count.max(fed_total);
                slot.local_track_count = slot.local_track_count.max(local_from_fed);
                slot.availability = availability;
            }
            None => {
                by_key.insert(key, slots.len());
                slots.push(ArtistReleaseSlot {
                    title: release.title.clone(),
                    release_type: release.release_type.clone(),
                    year: release.year,
                    cover_path: release.cover_path.clone(),
                    local_index: None,
                    fed_index: Some(fed_index),
                    local_track_count: local_from_fed,
                    total_track_count: fed_total,
                    availability,
                });
            }
        }
    }
    slots
}

pub fn fed_card_track_visible(state: &AppState, track: &crate::federation::FedCardTrack) -> bool {
    state.global.filters.source_mode.includes_network() || state.fed_card_track_local(track)
}

pub fn fed_release_visible_track_indices(
    state: &AppState,
    release: &crate::federation::FedRelease,
) -> Vec<usize> {
    release
        .tracks
        .iter()
        .enumerate()
        .filter_map(|(index, track)| fed_card_track_visible(state, track).then_some(index))
        .collect()
}

pub fn fed_release_visible(state: &AppState, release: &crate::federation::FedRelease) -> bool {
    state.global.filters.source_mode.includes_network()
        || release
            .tracks
            .iter()
            .any(|track| state.fed_card_track_local(track))
}

pub fn fed_appearance_visible(
    state: &AppState,
    appearance: &crate::federation::FedAppearsOn,
) -> bool {
    fed_card_track_visible(state, &appearance.track)
}

pub fn fed_artist_visible_release_indices(
    state: &AppState,
    card: &crate::federation::FedArtistCard,
) -> Vec<usize> {
    card.releases
        .iter()
        .enumerate()
        .filter_map(|(index, release)| fed_release_visible(state, release).then_some(index))
        .collect()
}

pub fn fed_artist_visible_appearance_indices(
    state: &AppState,
    card: &crate::federation::FedArtistCard,
) -> Vec<usize> {
    card.appears_on
        .iter()
        .enumerate()
        .filter_map(|(index, appearance)| {
            fed_appearance_visible(state, appearance).then_some(index)
        })
        .collect()
}

fn release_merge_key(title: &str) -> String {
    music_dht::normalize_name(title)
}

fn prefer_text(left: &str, right: &str) -> String {
    if left.trim().is_empty() {
        right.to_string()
    } else {
        left.to_string()
    }
}

fn fed_release_slot_availability(
    local: usize,
    total: usize,
    has_local_release: bool,
) -> Availability {
    if total == 0 {
        return if has_local_release {
            Availability::Local
        } else {
            Availability::Remote
        };
    }
    if local == 0 {
        Availability::Remote
    } else if local >= total {
        Availability::Local
    } else {
        Availability::Mixed
    }
}

/// Audio content id of a music track (library or federated). Podcast
/// episodes have none: they are never content-addressed, resolved by hash
/// or fetched from peers.
pub fn track_content_id(track: &TrackItem) -> Option<String> {
    if track.is_podcast() {
        return None;
    }
    track
        .content_id
        .as_deref()
        .and_then(music_dht::normalize_content_id)
        .or_else(|| {
            track
                .fed
                .as_ref()
                .and_then(|fed| fed.content_id.as_deref())
                .and_then(music_dht::normalize_content_id)
        })
}

/// Identity of a queue item for matching it across queue edits, shuffle,
/// resolution and playback state.
///
/// Podcast episodes are keyed by their episode id only (`ep:…`, from
/// `TrackItem::key`): all of them share the sentinel numeric id, which must
/// never identify anything. Music is keyed content-first (a pending
/// federated item and its library copy are the same track), then by its
/// federated source, then by `TrackItem::key` (`lib:<row id>` for library
/// rows, `tmp:<id>` for process-local placeholders).
pub fn track_key(track: &TrackItem) -> String {
    if track.is_podcast() {
        return track.key().to_string();
    }
    if let Some(content_id) = track_content_id(track) {
        return format!("content:{content_id}");
    }
    if let Some(fed) = &track.fed {
        return format!("fed:{}:{}", fed.owner, fed.item_id);
    }
    track.key().to_string()
}
