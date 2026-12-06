use serde::{Deserialize, Serialize};

pub type TrackId = i64;
pub type PlaylistId = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Local,
    Stream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum StreamPlatform {
    Yt,
    Ytm,
    Sc,
    Bc,
    Web,
}

impl StreamPlatform {
    pub fn chip_label(self) -> &'static str {
        match self {
            Self::Yt => "YT",
            Self::Ytm => "YTM",
            Self::Sc => "SC",
            Self::Bc => "BC",
            Self::Web => "WEB",
        }
    }

    pub fn from_extractor_and_url(extractor: Option<&str>, url: &str) -> Self {
        let lower_url = url.to_ascii_lowercase();
        if lower_url.contains("music.youtube.com") {
            return Self::Ytm;
        }
        if lower_url.contains("youtube.com") || lower_url.contains("youtu.be") {
            return Self::Yt;
        }
        if lower_url.contains("soundcloud.com") {
            return Self::Sc;
        }
        if lower_url.contains("bandcamp.com") {
            return Self::Bc;
        }
        match extractor.map(|e| e.to_ascii_lowercase()).as_deref() {
            Some("youtube") => Self::Yt,
            Some("soundcloud") => Self::Sc,
            Some("bandcamp") => Self::Bc,
            _ => Self::Web,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Ok,
    Unavailable,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackInfo {
    pub id: TrackId,
    pub kind: TrackKind,
    pub path: Option<String>,
    pub file_size: Option<i64>,
    pub file_mtime: Option<i64>,
    pub source_url: Option<String>,
    pub extractor: Option<String>,
    pub remote_id: Option<String>,
    pub thumb_url: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<i32>,
    pub disc_no: Option<i32>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub duration_ms: Option<i64>,
    pub format: Option<String>,
    pub sample_rate: Option<i32>,
    pub channels: Option<i32>,
    pub bit_depth: Option<i32>,
    pub bitrate_kbps: Option<i32>,
    pub availability: Availability,
    pub unavailable_reason: Option<String>,
    pub trim_end_ms: Option<i64>,
    pub play_count: i64,
}

impl TrackInfo {
    pub fn source_chip(&self) -> String {
        match self.kind {
            TrackKind::Local => self
                .format
                .as_deref()
                .map(|f| f.to_ascii_uppercase())
                .unwrap_or_else(|| "LOKAL".to_string()),
            TrackKind::Stream => StreamPlatform::from_extractor_and_url(
                self.extractor.as_deref(),
                self.source_url.as_deref().unwrap_or_default(),
            )
            .chip_label()
            .to_string(),
        }
    }

    pub fn display_artist(&self) -> &str {
        self.artist.as_deref().filter(|s| !s.is_empty()).unwrap_or("Artis tidak diketahui")
    }

    pub fn display_album(&self) -> &str {
        self.album.as_deref().filter(|s| !s.is_empty()).unwrap_or("—")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistInfo {
    pub id: PlaylistId,
    pub name: String,
    pub track_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceFormFactor {
    Speakers,
    Headphones,
    Hdmi,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub endpoint_id: String,
    pub friendly_name: String,
    pub is_default: bool,
    pub is_active: bool,
    pub form_factor: DeviceFormFactor,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceSel {
    FollowWindowsDefault,
    Endpoint(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub endpoint_id: String,
    pub friendly_name: String,
    pub eq_preset_id: Option<i64>,
    pub volume: Option<f32>,
    pub auto_switch: bool,
    pub priority: i32,
}

pub const EQ_FREQUENCIES_HZ: [f32; 10] = [
    32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EqState {
    pub enabled: bool,
    pub preset_name: String,
    pub gains_db: [f32; 10],
    pub manual_preamp_db: f32,
    pub auto_preamp: bool,
}

impl Default for EqState {
    fn default() -> Self {
        Self {
            enabled: false,
            preset_name: "Flat".to_string(),
            gains_db: [0.0; 10],
            manual_preamp_db: 0.0,
            auto_preamp: true,
        }
    }
}

impl EqState {
    pub fn effective_preamp_db(&self) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        let max_boost = self
            .gains_db
            .iter()
            .copied()
            .fold(0.0_f32, f32::max);
        let auto = if self.auto_preamp { -max_boost } else { 0.0 };
        (self.manual_preamp_db + auto).clamp(-24.0, 12.0)
    }

    pub fn is_flat(&self) -> bool {
        !self.enabled
            || (self.gains_db.iter().all(|g| g.abs() < 0.05) && self.manual_preamp_db.abs() < 0.05)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EqPreset {
    pub id: i64,
    pub name: String,
    pub gains_db: [f32; 10],
    pub preamp_db: f32,
    pub builtin: bool,
}

pub fn builtin_eq_presets() -> Vec<EqPreset> {
    vec![
        EqPreset {
            id: 1,
            name: "Flat".into(),
            gains_db: [0.0; 10],
            preamp_db: 0.0,
            builtin: true,
        },
        EqPreset {
            id: 2,
            name: "Bass Boost".into(),
            gains_db: [5.5, 4.5, 3.0, 1.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5],
            preamp_db: 0.0,
            builtin: true,
        },
        EqPreset {
            id: 3,
            name: "Vocal".into(),
            gains_db: [-2.0, -1.5, -0.5, 1.0, 3.0, 4.0, 3.5, 2.0, 0.5, -0.5],
            preamp_db: 0.0,
            builtin: true,
        },
        EqPreset {
            id: 4,
            name: "Treble".into(),
            gains_db: [0.0, 0.0, 0.0, 0.0, 0.5, 1.5, 3.0, 4.5, 5.0, 4.5],
            preamp_db: 0.0,
            builtin: true,
        },
        EqPreset {
            id: 5,
            name: "Rock".into(),
            gains_db: [4.5, 3.5, 1.5, -1.0, -1.5, 0.5, 2.5, 3.5, 4.0, 4.0],
            preamp_db: 0.0,
            builtin: true,
        },
        EqPreset {
            id: 6,
            name: "Acoustic".into(),
            gains_db: [3.0, 2.5, 1.5, 0.5, 1.5, 2.0, 2.5, 3.0, 2.5, 1.5],
            preamp_db: 0.0,
            builtin: true,
        },
        EqPreset {
            id: 7,
            name: "Electronic".into(),
            gains_db: [5.0, 4.0, 1.5, 0.0, -1.5, 1.0, 1.5, 3.0, 4.0, 4.5],
            preamp_db: 0.0,
            builtin: true,
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayState {
    Stopped,
    Playing,
    Paused,
    Buffering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LibraryFilter {
    #[default]
    All,
    Local,
    Stream,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderFilterEntry {
    pub path: String,
    pub label: String,
    pub count: usize,
    pub is_subfolder: bool,
}

/// Normalizes a directory path into a canonical key for case-insensitive
/// comparison on Windows and separator-consistent comparison across platforms.
pub fn normalize_dir_key(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    let unified = if cfg!(windows) {
        raw.replace('/', "\\")
    } else {
        raw.replace('\\', "/")
    };
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let trimmed = if unified.len() > 1 {
        let t = unified.trim_end_matches(sep);
        // Keep trailing backslash on Windows drive roots like "C:\"
        if cfg!(windows) && t.len() == 2 && t.as_bytes()[1] == b':' {
            format!("{t}\\")
        } else if t.is_empty() {
            unified
        } else {
            t.to_string()
        }
    } else {
        unified
    };
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

/// Returns the normalized parent directory key for a local track.
pub fn track_parent_key(track: &TrackInfo) -> Option<String> {
    if track.kind != TrackKind::Local {
        return None;
    }
    let path = track.path.as_deref()?;
    let parent = std::path::Path::new(path).parent()?;
    Some(normalize_dir_key(parent))
}

/// Computes the relative path segments between `dir_key` and `root_key`,
/// returning `Some("")` when equal, `Some("sub / nested")` when `dir` is a
/// strict subdirectory of `root`, or `None` if `dir` is outside `root`.
fn relative_subfolder_display(dir_path: &std::path::Path, root_path: &std::path::Path) -> Option<String> {
    let dir_key = normalize_dir_key(dir_path);
    let root_key = normalize_dir_key(root_path);
    if dir_key == root_key {
        return Some(String::new());
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let prefix = if root_key.ends_with(sep) {
        root_key
    } else {
        format!("{root_key}{sep}")
    };
    if !dir_key.starts_with(&prefix) {
        return None;
    }
    let rel_len = dir_key.len() - prefix.len();
    let dir_str = dir_path.to_string_lossy();
    let unified_dir = if cfg!(windows) {
        dir_str.replace('/', "\\")
    } else {
        dir_str.replace('\\', "/")
    };
    let trimmed_dir = unified_dir.trim_end_matches(sep);
    if trimmed_dir.len() < rel_len {
        return None;
    }
    let rel_slice = &trimmed_dir[trimmed_dir.len() - rel_len..];
    let formatted = rel_slice
        .split(sep)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    if formatted.is_empty() {
        None
    } else {
        Some(formatted)
    }
}

/// Returns true when `dir` is equal to `root` or strictly inside `root`.
pub fn is_dir_inside_or_equal(dir: &str, root: &str) -> bool {
    let dir_p = std::path::Path::new(dir);
    let root_p = std::path::Path::new(root);
    relative_subfolder_display(dir_p, root_p).is_some()
}

/// Builds sidebar folder/subfolder filter entries whenever any imported folder
/// contains local tracks inside one or more subfolders.
pub fn build_folder_filters(folders: &[String], tracks: &[TrackInfo]) -> Vec<FolderFilterEntry> {
    use std::collections::{BTreeMap, HashSet};
    use std::path::Path;

    struct RootGroup {
        root_path: String,
        root_key: String,
        root_name: String,
        root_count: usize,
        // key: (lowercase relative label, normalized subfolder dir key) -> (display path, relative label, count)
        subfolders: BTreeMap<(String, String), (String, String, usize)>,
    }

    let mut groups: Vec<RootGroup> = Vec::with_capacity(folders.len());
    let mut any_has_subfolders = false;

    for folder in folders {
        let root_p = Path::new(folder);
        let root_key = normalize_dir_key(root_p);
        let root_name = root_p
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| folder.clone());

        let mut root_count = 0usize;
        let mut subfolders: BTreeMap<(String, String), (String, String, usize)> = BTreeMap::new();

        for t in tracks {
            if t.kind != TrackKind::Local {
                continue;
            }
            let Some(track_path) = t.path.as_deref() else { continue };
            let Some(parent) = Path::new(track_path).parent() else { continue };
            let Some(rel_label) = relative_subfolder_display(parent, root_p) else {
                continue;
            };
            if rel_label.is_empty() {
                root_count += 1;
            } else {
                any_has_subfolders = true;
                let sub_key = normalize_dir_key(parent);
                let sort_key = (rel_label.to_ascii_lowercase(), sub_key);
                subfolders
                    .entry(sort_key)
                    .and_modify(|(_, _, c)| *c += 1)
                    .or_insert_with(|| (parent.to_string_lossy().to_string(), rel_label, 1));
            }
        }

        groups.push(RootGroup {
            root_path: folder.clone(),
            root_key,
            root_name,
            root_count,
            subfolders,
        });
    }

    if !any_has_subfolders {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen_keys = HashSet::new();
    for g in groups {
        if seen_keys.insert(g.root_key.clone()) {
            let label = if g.subfolders.is_empty() {
                g.root_name
            } else {
                format!("{} (Utama)", g.root_name)
            };
            out.push(FolderFilterEntry {
                path: g.root_path,
                label,
                count: g.root_count,
                is_subfolder: false,
            });
        }
        for (_, (sub_path, rel_label, count)) in g.subfolders {
            let sub_key = normalize_dir_key(Path::new(&sub_path));
            if seen_keys.insert(sub_key) {
                out.push(FolderFilterEntry {
                    path: sub_path,
                    label: rel_label,
                    count,
                    is_subfolder: true,
                });
            }
        }
    }

    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LyricsKind {
    Synced,
    Plain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LyricsSource {
    Sidecar,
    Embedded,
    Lrclib,
    Manual,
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricLine {
    pub t_ms: i64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lyrics {
    pub kind: LyricsKind,
    pub source: LyricsSource,
    pub lines: Vec<LyricLine>,
    pub raw_text: String,
    pub offset_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamHealthState {
    Ok,
    CheckingUpdate,
    UpdatingTools,
    Degraded,
}

pub fn format_duration_ms(ms: Option<i64>) -> String {
    let Some(ms) = ms.filter(|&v| v > 0) else {
        return "--:--".to_string();
    };
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_local_track(id: TrackId, path: &str) -> TrackInfo {
        TrackInfo {
            id,
            kind: TrackKind::Local,
            path: Some(path.to_string()),
            file_size: None,
            file_mtime: None,
            source_url: None,
            extractor: None,
            remote_id: None,
            thumb_url: None,
            title: format!("Track {id}"),
            artist: None,
            album: None,
            album_artist: None,
            track_no: None,
            disc_no: None,
            year: None,
            genre: None,
            duration_ms: None,
            format: None,
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate_kbps: None,
            availability: Availability::Ok,
            unavailable_reason: None,
            trim_end_ms: None,
            play_count: 0,
        }
    }

    #[test]
    fn folder_filters_empty_without_subfolders() {
        let folders = vec![r"D:\Musik".to_string()];
        let tracks = vec![
            make_local_track(1, r"D:\Musik\lagu1.mp3"),
            make_local_track(2, r"D:\Musik\lagu2.flac"),
        ];
        assert!(build_folder_filters(&folders, &tracks).is_empty());
    }

    #[test]
    fn folder_filters_include_main_and_subfolders() {
        let folders = vec![r"D:\Musik".to_string()];
        let tracks = vec![
            make_local_track(1, r"D:\Musik\lagu1.mp3"),
            make_local_track(2, r"D:\Musik\Pop\lagu2.mp3"),
            make_local_track(3, r"D:\Musik\Rock\90s\lagu3.mp3"),
            make_local_track(4, r"D:\Musik\Pop\lagu4.mp3"),
        ];
        let filters = build_folder_filters(&folders, &tracks);
        assert_eq!(filters.len(), 3);
        assert_eq!(filters[0].label, "Musik (Utama)");
        assert_eq!(filters[0].count, 1);
        assert!(!filters[0].is_subfolder);

        assert_eq!(filters[1].label, "Pop");
        assert_eq!(filters[1].count, 2);
        assert!(filters[1].is_subfolder);

        assert_eq!(filters[2].label, "Rock / 90s");
        assert_eq!(filters[2].count, 1);
        assert!(filters[2].is_subfolder);
    }
}
