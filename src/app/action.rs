use serde::Deserialize;

/// Semantic commands the user can trigger. Raw key events are translated into
/// these by the keymap; views and `update()` never see raw keys.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub enum Action {
    Quit,
    NextTab,
    PrevTab,
    GoToTab(usize),
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    PageUp,
    PageDown,
    SelectFirst,
    SelectLast,
    Select,
    Back,
    PlayPause,
    NextTrack,
    PrevTrack,
    SeekForward {
        seconds: u32,
    },
    SeekBackward {
        seconds: u32,
    },
    VolumeUp,
    VolumeDown,
    ToggleShuffle,
    CycleRepeat,
    ToggleVisualizer,
    OpenLyrics,
    OpenCurrentLyrics,
    CycleVisualizerMode,
    ToggleLike,
    ToggleTrackSelection,
    ToggleTrackMark,
    TakePlayback,
    OpenTrackInfo,
    OpenCurrentTrackInfo,
    QueueAddNext,
    QueueAddLast,
    MoveQueueUp,
    MoveQueueDown,
    /// Download selected federated tracks, or a podcast episode for offline playback.
    DownloadSelected,
    RemoveFromQueue,
    ClearQueue,
    OpenConnectedDevices,
    OpenListenHistory,
    GoToRelease,
    AddToPlaylist,
    NewPlaylist,
    ToggleHelp,
    ToggleViewMode,
    CycleSourceMode,
    OpenLibraryFilters,
    OpenCommandLine,
    OpenSearch,
    EditSelected,
    DeleteSelected,
    /// Podcasts: subscribe to an RSS feed URL.
    AddPodcast,
    /// Podcasts: search the episodes of the opened podcast.
    SearchEpisodes,
    /// Podcasts: check the selected or opened podcast for new episodes.
    RefreshPodcast,
    /// Podcasts: check every subscription for new episodes.
    RefreshAllPodcasts,
    /// Podcasts: cycle the episode order.
    CycleEpisodeSort,
    /// Podcasts: cycle the played-state filter.
    CycleEpisodeFilter,
    /// Podcasts: mark the selected episode played / unplayed.
    ToggleEpisodePlayed,
    /// Podcasts: unsubscribe (progress and history are kept).
    UnsubscribePodcast,
    /// Podcasts: play the selected (or playing) episode from the beginning.
    RestartEpisode,
    /// Podcasts: turn "share in the federation" on or off for the selected
    /// or opened podcast (asks first when its feed URL looks private).
    TogglePodcastShare,
}

/// Help-window sections, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Playback,
    Queue,
    Library,
    Navigation,
    Podcasts,
    Search,
    System,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::Playback,
        Category::Queue,
        Category::Library,
        Category::Navigation,
        Category::Podcasts,
        Category::Search,
        Category::System,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::Playback => "Playback",
            Category::Queue => "Queue & playlists",
            Category::Library => "Library",
            Category::Navigation => "Navigation",
            Category::Podcasts => "Podcasts",
            Category::Search => "Search & commands",
            Category::System => "System",
        }
    }
}

impl Action {
    pub fn category(&self) -> Category {
        match self {
            Action::PlayPause
            | Action::NextTrack
            | Action::PrevTrack
            | Action::SeekForward { .. }
            | Action::SeekBackward { .. }
            | Action::VolumeUp
            | Action::VolumeDown
            | Action::ToggleShuffle
            | Action::CycleRepeat
            | Action::OpenLyrics
            | Action::OpenCurrentLyrics
            | Action::ToggleVisualizer
            | Action::CycleVisualizerMode
            | Action::TakePlayback
            | Action::OpenConnectedDevices
            | Action::OpenListenHistory => Category::Playback,
            Action::QueueAddNext
            | Action::QueueAddLast
            | Action::MoveQueueUp
            | Action::MoveQueueDown
            | Action::DownloadSelected
            | Action::RemoveFromQueue
            | Action::ClearQueue
            | Action::AddToPlaylist
            | Action::NewPlaylist
            | Action::ToggleLike
            | Action::ToggleTrackMark
            | Action::ToggleTrackSelection
            | Action::OpenTrackInfo
            | Action::OpenCurrentTrackInfo => Category::Queue,
            Action::MoveUp
            | Action::MoveDown
            | Action::MoveLeft
            | Action::MoveRight
            | Action::PageUp
            | Action::PageDown
            | Action::SelectFirst
            | Action::SelectLast
            | Action::Select
            | Action::Back
            | Action::NextTab
            | Action::PrevTab
            | Action::GoToTab(_)
            | Action::GoToRelease
            | Action::ToggleViewMode => Category::Navigation,
            Action::EditSelected
            | Action::DeleteSelected
            | Action::CycleSourceMode
            | Action::OpenLibraryFilters => Category::Library,
            Action::AddPodcast
            | Action::SearchEpisodes
            | Action::RefreshPodcast
            | Action::RefreshAllPodcasts
            | Action::CycleEpisodeSort
            | Action::CycleEpisodeFilter
            | Action::ToggleEpisodePlayed
            | Action::UnsubscribePodcast
            | Action::RestartEpisode
            | Action::TogglePodcastShare => Category::Podcasts,
            Action::OpenSearch | Action::OpenCommandLine => Category::Search,
            Action::ToggleHelp | Action::Quit => Category::System,
        }
    }

    /// The command-line equivalent shown in the help window, if any.
    pub fn command_hint(&self) -> Option<&'static str> {
        match self {
            Action::Quit => Some(":q"),
            Action::EditSelected => Some(":import <path> adds files"),
            Action::PlayPause => Some(":play"),
            Action::NextTrack => Some(":next"),
            Action::PrevTrack => Some(":prev"),
            Action::SeekForward { .. } | Action::SeekBackward { .. } => Some(":seek +30 | 1:30"),
            Action::VolumeUp | Action::VolumeDown => Some(":volume 0-100"),
            Action::ToggleShuffle => Some(":shuffle"),
            Action::CycleRepeat => Some(":repeat [off|one|all]"),
            Action::ClearQueue => Some(":clear"),
            Action::OpenConnectedDevices => None,
            Action::OpenListenHistory => None,
            Action::ToggleHelp => Some(":help"),
            Action::OpenSearch => Some("/text"),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Action::Quit => "Quit".into(),
            Action::NextTab => "Next tab".into(),
            Action::PrevTab => "Previous tab".into(),
            Action::GoToTab(i) => match crate::app::state::Tab::from_index(*i) {
                Some(tab) => format!("Go to {}", tab.title()),
                None => format!("Go to tab {}", i + 1),
            },
            Action::MoveUp => "Move up".into(),
            Action::MoveDown => "Move down".into(),
            Action::MoveLeft => "Move left".into(),
            Action::MoveRight => "Move right".into(),
            Action::PageUp => "Page up".into(),
            Action::PageDown => "Page down".into(),
            Action::SelectFirst => "Jump to first item".into(),
            Action::SelectLast => "Jump to last item".into(),
            Action::Select => "Open / activate".into(),
            Action::Back => "Go back / close".into(),
            Action::PlayPause => "Play / pause".into(),
            Action::NextTrack => "Next track".into(),
            Action::PrevTrack => "Previous track".into(),
            Action::SeekForward { seconds } => format!("Seek forward {seconds}s"),
            Action::SeekBackward { seconds } => format!("Seek backward {seconds}s"),
            Action::VolumeUp => "Volume up".into(),
            Action::VolumeDown => "Volume down".into(),
            Action::ToggleShuffle => "Toggle shuffle".into(),
            Action::CycleRepeat => "Cycle repeat mode".into(),
            Action::OpenLyrics => "Show selected track lyrics".into(),
            Action::OpenCurrentLyrics => "Show now-playing lyrics".into(),
            Action::ToggleVisualizer => "Toggle fullscreen visualizer".into(),
            Action::CycleVisualizerMode => "Next visualizer display mode".into(),
            Action::ToggleLike => "Like / unlike".into(),
            Action::TakePlayback => "Take playback on this device".into(),
            Action::ToggleTrackMark => "Mark or unmark one track".into(),
            Action::ToggleTrackSelection => "Track line selection".into(),
            Action::OpenTrackInfo => "Track info".into(),
            Action::OpenCurrentTrackInfo => "Current track info".into(),
            Action::QueueAddNext => "Queue: add next".into(),
            Action::QueueAddLast => "Queue: add to end".into(),
            Action::MoveQueueUp => "Queue: move track/selection up".into(),
            Action::MoveQueueDown => "Queue: move track/selection down".into(),
            Action::DownloadSelected => "Download selected music / podcast episode".into(),
            Action::RemoveFromQueue => "Queue: remove selected".into(),
            Action::ClearQueue => "Queue: clear".into(),
            Action::OpenConnectedDevices => "Connected devices…".into(),
            Action::OpenListenHistory => "Listening history…".into(),
            Action::GoToRelease => "Open the track's release".into(),
            Action::AddToPlaylist => "Add track to a playlist…".into(),
            Action::NewPlaylist => "Create a playlist".into(),
            Action::ToggleHelp => "Show / hide keybindings".into(),
            Action::ToggleViewMode => "Toggle tiles / table view".into(),
            Action::CycleSourceMode => "Cycle source mode: Local / My / Global".into(),
            Action::OpenLibraryFilters => "Library filters…".into(),
            Action::OpenCommandLine => "Command line (:help for commands)".into(),
            Action::OpenSearch => "Search artists, releases, tracks, public podcasts".into(),
            Action::EditSelected => "Edit the selected item".into(),
            Action::DeleteSelected => "Delete the selected item".into(),
            Action::AddPodcast => "Add podcast (RSS URL)".into(),
            Action::SearchEpisodes => "Search episodes".into(),
            Action::RefreshPodcast => "Check podcast for new episodes".into(),
            Action::RefreshAllPodcasts => "Check all podcasts".into(),
            Action::CycleEpisodeSort => "Episode order".into(),
            Action::CycleEpisodeFilter => "Filter: all/unplayed/played".into(),
            Action::ToggleEpisodePlayed => "Mark played / unplayed".into(),
            Action::UnsubscribePodcast => "Unsubscribe (keeps progress)".into(),
            Action::RestartEpisode => "Play episode from the start".into(),
            Action::TogglePodcastShare => "Share podcast in the federation on/off".into(),
        }
    }
}
