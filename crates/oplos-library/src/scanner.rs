use crate::db::LibraryDb;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::Accessor;
use oplos_core::{Availability, TrackInfo, TrackKind};
use std::path::Path;
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

const SUPPORTED_EXTS: &[&str] = &[
    "mp3", "flac", "wav", "aiff", "aif", "m4a", "aac", "ogg", "opus",
];

pub fn is_supported_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_EXTS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

pub fn parse_filename_fallback(path: &Path) -> (Option<String>, String) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Lagu Tanpa Judul");
    if let Some((artist, title)) = stem.split_once(" - ") {
        let a = artist.trim();
        let t = title.trim();
        if !a.is_empty() && !t.is_empty() {
            return (Some(a.to_string()), t.to_string());
        }
    }
    (None, stem.to_string())
}

pub fn read_local_metadata(path: &Path) -> Result<TrackInfo, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("gagal stat {:?}: {e}", path))?;
    let file_size = meta.len() as i64;
    let file_mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "AUDIO".to_string());

    let (fallback_artist, fallback_title) = parse_filename_fallback(path);

    let mut track = TrackInfo {
        id: 0,
        kind: TrackKind::Local,
        path: Some(path.to_string_lossy().to_string()),
        file_size: Some(file_size),
        file_mtime: Some(file_mtime),
        source_url: None,
        extractor: None,
        remote_id: None,
        thumb_url: None,
        title: fallback_title,
        artist: fallback_artist,
        album: None,
        album_artist: None,
        track_no: None,
        disc_no: None,
        year: None,
        genre: None,
        duration_ms: None,
        format: Some(ext),
        sample_rate: None,
        channels: None,
        bit_depth: None,
        bitrate_kbps: None,
        availability: Availability::Ok,
        unavailable_reason: None,
        trim_end_ms: None,
        play_count: 0,
    };

    if let Ok(probe) = Probe::open(path) {
        if let Ok(tagged) = probe.read() {
            let props = tagged.properties();
            let dur_ms = props.duration().as_millis() as i64;
            if dur_ms > 0 {
                track.duration_ms = Some(dur_ms);
            }
            track.sample_rate = props.sample_rate().map(|v| v as i32);
            track.channels = props.channels().map(|v| v as i32);
            track.bit_depth = props.bit_depth().map(|v| v as i32);
            track.bitrate_kbps = props.audio_bitrate().map(|v| v as i32);

            if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
                if let Some(title) = tag.title().filter(|s| !s.trim().is_empty()) {
                    track.title = title.trim().to_string();
                }
                if let Some(artist) = tag.artist().filter(|s| !s.trim().is_empty()) {
                    track.artist = Some(artist.trim().to_string());
                }
                if let Some(album) = tag.album().filter(|s| !s.trim().is_empty()) {
                    track.album = Some(album.trim().to_string());
                }
                if let Some(genre) = tag.genre().filter(|s| !s.trim().is_empty()) {
                    track.genre = Some(genre.trim().to_string());
                }
                track.track_no = tag.track().map(|v| v as i32);
                track.disc_no = tag.disk().map(|v| v as i32);
                track.year = tag.date().map(|d| d.year as i32);
            }
        }
    }

    Ok(track)
}

pub fn scan_folders(db: &LibraryDb, folders: &[String]) -> Result<(usize, usize), String> {
    let mut added_or_updated = 0usize;
    let mut seen_paths = Vec::new();

    for folder in folders {
        let root = Path::new(folder);
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root).follow_links(false).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !is_supported_audio_file(path) {
                continue;
            }
            let path_str = path.to_string_lossy().to_string();
            seen_paths.push(path_str.clone());

            let Ok(meta) = entry.metadata() else { continue };
            let file_size = meta.len() as i64;
            let file_mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);

            if let Ok(Some((_, old_size, old_mtime))) = db.get_local_stat(&path_str) {
                if old_size == file_size && old_mtime == file_mtime {
                    continue;
                }
            }

            if let Ok(track) = read_local_metadata(path) {
                if db.upsert_local_track(&track).is_ok() {
                    added_or_updated += 1;
                }
            }
        }
    }

    let removed = db.remove_missing_local_tracks_in_folders(&seen_paths)?;
    Ok((added_or_updated, removed))
}
