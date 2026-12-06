use crate::db::LibraryDb;
use crate::scanner::read_local_metadata;
use oplos_core::{Availability, StreamPlatform, TrackId, TrackInfo, TrackKind};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub enum M3uEntry {
    Local(PathBuf),
    Stream { url: String, title: Option<String>, duration_secs: Option<i64> },
}

pub fn export_m3u8(playlist_path: &Path, tracks: &[TrackInfo]) -> Result<(), String> {
    let base_dir = playlist_path.parent().unwrap_or_else(|| Path::new("."));
    let mut out = String::from("#EXTM3U\n");

    for t in tracks {
        let secs = t.duration_ms.map(|ms| ms / 1000).unwrap_or(-1);
        let artist = t.artist.as_deref().unwrap_or("");
        let display = if artist.is_empty() {
            t.title.clone()
        } else {
            format!("{artist} - {}", t.title)
        };
        out.push_str(&format!("#EXTINF:{secs},{display}\n"));
        match t.kind {
            TrackKind::Local => {
                if let Some(p) = &t.path {
                    let line = make_relative_or_abs(base_dir, Path::new(p));
                    out.push_str(&line);
                    out.push('\n');
                }
            }
            TrackKind::Stream => {
                if let Some(url) = &t.source_url {
                    out.push_str(url);
                    out.push('\n');
                }
            }
        }
    }

    std::fs::write(playlist_path, out).map_err(|e| format!("gagal ekspor M3U8: {e}"))
}

fn make_relative_or_abs(base: &Path, target: &Path) -> String {
    let base_c: Vec<_> = base.components().collect();
    let target_c: Vec<_> = target.components().collect();
    let mut common = 0;
    while common < base_c.len() && common < target_c.len() && base_c[common] == target_c[common] {
        common += 1;
    }
    if common == 0 {
        return target.to_string_lossy().to_string();
    }
    let mut rel = PathBuf::new();
    for c in &base_c[common..] {
        if matches!(c, Component::Normal(_)) {
            rel.push("..");
        }
    }
    for c in &target_c[common..] {
        rel.push(c.as_os_str());
    }
    rel.to_string_lossy().to_string()
}

pub fn parse_m3u8(playlist_path: &Path) -> Result<Vec<M3uEntry>, String> {
    let content = std::fs::read_to_string(playlist_path)
        .map_err(|e| format!("gagal baca file M3U8: {e}"))?;
    let base_dir = playlist_path
        .parent()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let mut entries = Vec::new();
    let mut pending_title: Option<String> = None;
    let mut pending_dur: Option<i64> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            if let Some((dur_part, title_part)) = info.split_once(',') {
                pending_dur = dur_part.trim().parse::<i64>().ok().filter(|&d| d > 0);
                let t = title_part.trim();
                pending_title = if t.is_empty() { None } else { Some(t.to_string()) };
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if line.starts_with("http://") || line.starts_with("https://") {
            entries.push(M3uEntry::Stream {
                url: line.to_string(),
                title: pending_title.take(),
                duration_secs: pending_dur.take(),
            });
        } else {
            pending_title = None;
            pending_dur = None;
            if let Some(resolved) = safe_resolve_local_path(&base_dir, line) {
                entries.push(M3uEntry::Local(resolved));
            }
        }
    }

    Ok(entries)
}

fn safe_resolve_local_path(base_dir: &Path, raw: &str) -> Option<PathBuf> {
    let candidate = Path::new(raw);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        // Prevent excessive traversal escaping drive root
        let joined = base_dir.join(candidate);
        let norm = normalize_path(&joined);
        if norm.components().any(|c| matches!(c, Component::ParentDir)) {
            return None;
        }
        norm
    };
    Some(joined)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn import_m3u8_to_playlist(
    db: &LibraryDb,
    playlist_path: &Path,
    name: Option<&str>,
) -> Result<(i64, Vec<TrackId>), String> {
    let entries = parse_m3u8(playlist_path)?;
    let pl_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            playlist_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Playlist Impor")
                .to_string()
        });
    let playlist_id = db.create_playlist(&pl_name)?;
    let mut track_ids = Vec::new();

    for entry in entries {
        match entry {
            M3uEntry::Local(p) => {
                let p_str = p.to_string_lossy().to_string();
                if let Some((id, _, _)) = db.get_local_stat(&p_str)? {
                    track_ids.push(id);
                } else if p.exists() {
                    if let Ok(t) = read_local_metadata(&p) {
                        if let Ok(id) = db.upsert_local_track(&t) {
                            track_ids.push(id);
                        }
                    }
                }
            }
            M3uEntry::Stream {
                url,
                title,
                duration_secs,
            } => {
                if url.to_ascii_lowercase().contains("open.spotify.com") {
                    continue;
                }
                let platform = StreamPlatform::from_extractor_and_url(None, &url);
                let track = TrackInfo {
                    id: 0,
                    kind: TrackKind::Stream,
                    path: None,
                    file_size: None,
                    file_mtime: None,
                    source_url: Some(url.clone()),
                    extractor: Some(platform.chip_label().to_ascii_lowercase()),
                    remote_id: None,
                    thumb_url: None,
                    title: title.unwrap_or_else(|| url.clone()),
                    artist: None,
                    album: None,
                    album_artist: None,
                    track_no: None,
                    disc_no: None,
                    year: None,
                    genre: None,
                    duration_ms: duration_secs.map(|s| s * 1000),
                    format: None,
                    sample_rate: None,
                    channels: None,
                    bit_depth: None,
                    bitrate_kbps: None,
                    availability: Availability::Ok,
                    unavailable_reason: None,
                    trim_end_ms: None,
                    play_count: 0,
                };
                if let Ok(id) = db.upsert_stream_track(&track) {
                    track_ids.push(id);
                }
            }
        }
    }

    db.add_tracks_to_playlist(playlist_id, &track_ids)?;
    Ok((playlist_id, track_ids))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m3u8_round_trip_mixed_local_and_stream() {
        let dir = std::env::temp_dir().join("oplos_m3u_test");
        let _ = std::fs::create_dir_all(&dir);
        let m3u_path = dir.join("test.m3u8");

        let tracks = vec![
            TrackInfo {
                id: 1,
                kind: TrackKind::Local,
                path: Some(dir.join("lagu.flac").to_string_lossy().to_string()),
                file_size: None,
                file_mtime: None,
                source_url: None,
                extractor: None,
                remote_id: None,
                thumb_url: None,
                title: "Lagu Lokal".into(),
                artist: Some("Artis A".into()),
                album: None,
                album_artist: None,
                track_no: None,
                disc_no: None,
                year: None,
                genre: None,
                duration_ms: Some(180_000),
                format: Some("FLAC".into()),
                sample_rate: None,
                channels: None,
                bit_depth: None,
                bitrate_kbps: None,
                availability: Availability::Ok,
                unavailable_reason: None,
                trim_end_ms: None,
                play_count: 0,
            },
            TrackInfo {
                id: 2,
                kind: TrackKind::Stream,
                path: None,
                file_size: None,
                file_mtime: None,
                source_url: Some("https://www.youtube.com/watch?v=abc".into()),
                extractor: Some("yt".into()),
                remote_id: None,
                thumb_url: None,
                title: "Lagu Stream".into(),
                artist: Some("Artis B".into()),
                album: None,
                album_artist: None,
                track_no: None,
                disc_no: None,
                year: None,
                genre: None,
                duration_ms: Some(210_000),
                format: None,
                sample_rate: None,
                channels: None,
                bit_depth: None,
                bitrate_kbps: None,
                availability: Availability::Ok,
                unavailable_reason: None,
                trim_end_ms: None,
                play_count: 0,
            },
        ];

        export_m3u8(&m3u_path, &tracks).expect("export m3u8");
        let parsed = parse_m3u8(&m3u_path).expect("parse m3u8");
        assert_eq!(parsed.len(), 2);
        assert!(matches!(&parsed[0], M3uEntry::Local(p) if p.ends_with("lagu.flac")));
        assert!(matches!(&parsed[1], M3uEntry::Stream { url, .. } if url == "https://www.youtube.com/watch?v=abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
