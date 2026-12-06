use crate::config::AppConfig;
use crate::error::AppError;
use crate::types::{
    DeviceInfo, DeviceProfile, DeviceSel, EqPreset, EqState, FolderFilterEntry, LibraryFilter,
    Lyrics, PlayState, PlaylistId, PlaylistInfo, RepeatMode, StreamHealthState, ToastKind, TrackId,
    TrackInfo,
};
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum PlaylistOp {
    Create(String),
    Rename { id: PlaylistId, name: String },
    Delete(PlaylistId),
    AddTracks { id: PlaylistId, track_ids: Vec<TrackId> },
    RemoveTrack { id: PlaylistId, position: usize },
    Reorder { id: PlaylistId, from: usize, to: usize },
    ImportM3u { path: String, name: Option<String> },
    ExportM3u { id: PlaylistId, path: String },
}

#[derive(Debug, Clone)]
pub enum Command {
    PlayTrack(TrackId),
    PlayTracksFromList { tracks: Vec<TrackId>, start_index: usize },
    TogglePause,
    Stop,
    Next,
    Prev,
    Seek(Duration),
    SetVolume(f32),
    ToggleMute,
    SetShuffle(bool),
    CycleRepeat,
    SetDevice(DeviceSel),
    SetDevicePreferences { remember_profiles: bool, auto_switch: bool },
    AddToQueue(Vec<TrackId>),
    PlayNext(Vec<TrackId>),
    ReorderQueue { from: usize, to: usize },
    RemoveFromQueue(usize),
    ClearQueue,
    PlayQueueIndex(usize),

    // Library & playlists
    AddFolder(String),
    RemoveFolder(String),
    ScanLibrary,
    SetSearchQuery(String),
    SetLibraryFilter(LibraryFilter),
    SelectFolderFilter(Option<String>),
    SelectPlaylist(Option<PlaylistId>),
    PlaylistOp(PlaylistOp),
    AddTrackToPlaylist { track_id: TrackId, playlist_id: PlaylistId },
    RemoveTrackFromPlaylist { playlist_id: PlaylistId, track_id: TrackId, position_hint: Option<usize> },
    DeleteTrack(TrackId),

    // Streaming
    AddLink(String),
    ConfirmAddPlaylistLinks { name: String, urls: Vec<String> },
    RecheckTrack(TrackId),
    UpdateYtDlp,

    // Audio DSP & EQ
    SetEq(EqState),
    SelectEqPreset(String),
    SaveEqPreset { name: String },
    SetCrossfade(Duration),
    SetSilenceTrim { enabled: bool, threshold_db: f32, min_silence_ms: u64 },

    // Lyrics
    SetLyricsOffset { track_id: TrackId, offset_ms: i64 },
    FetchLyricsManual(TrackId),
    SetLyricsConfig { auto_fetch: bool, save_sidecar: bool },

    // UI & extras
    SetTheme(String),
    SetVisualizerEnabled(bool),
    SetSleepTimer(Option<u32>), // minutes, None = cancel
    SetUiVisible(bool),
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum YtDlpStatus {
    Ready { version: String, js_runtime: String },
    Checking,
    Downloading { progress: f32, detail: String },
    Updating,
    Error(String),
}

#[derive(Debug, Clone)]
pub enum Event {
    PositionChanged { position_ms: i64, duration_ms: i64 },
    TrackChanged { track: Option<TrackInfo>, cover_rgba: Option<(u32, u32, Vec<u8>)> },
    StateChanged(PlayState),
    VolumeChanged { volume: f32, muted: bool },
    PlaybackModesChanged { shuffle: bool, repeat: RepeatMode },
    CrossfadeChanged(u32),
    EqChanged { state: EqState, presets: Vec<EqPreset> },
    QueueChanged { items: Vec<TrackInfo>, current_index: Option<usize> },
    DevicesChanged(Vec<DeviceInfo>),
    DeviceSwitched { active: Option<DeviceInfo>, sel: DeviceSel, switching: bool },
    DeviceProfileUpdated(DeviceProfile),
    LibrarySnapshot {
        tracks: Vec<TrackInfo>,
        folders: Vec<String>,
        folder_filters: Vec<FolderFilterEntry>,
        active_filter: LibraryFilter,
        selected_folder: Option<String>,
        counts: (usize, usize, usize),
    },
    PlaylistsSnapshot(Vec<PlaylistInfo>),
    PlaylistTracksLoaded { playlist_id: Option<PlaylistId>, tracks: Vec<TrackInfo> },
    StreamResolving(String),
    PendingPlaylistConfirmation { title: String, urls: Vec<String> },
    TrackSkipped { id: TrackId, title: String, reason: String },
    StreamHealthChanged { state: StreamHealthState, message: Option<String> },
    LyricsReady { track_id: TrackId, lyrics: Option<Lyrics>, status: String },
    LyricsActiveLine(Option<usize>),
    YtDlpStatus(YtDlpStatus),
    SleepTimerTick { remaining_secs: Option<u64> },
    ConfigChanged(AppConfig),
    Toast(ToastKind, String),
    Error(AppError),
}
