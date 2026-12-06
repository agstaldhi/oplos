use crate::parser::{decode_lrc_bytes, parse_lrc};
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use oplos_core::{Lyrics, LyricsKind, LyricsSource, TrackInfo, TrackKind};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub fn find_sidecar_lrc(audio_path: &Path) -> Option<PathBuf> {
    let parent = audio_path.parent()?;
    let stem = audio_path.file_stem()?.to_str()?;
    let target_name = format!("{stem}.lrc").to_ascii_lowercase();
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .map(|n| n.to_ascii_lowercase() == target_name)
            .unwrap_or(false)
        {
            return Some(entry.path());
        }
    }
    None
}

pub fn read_sidecar_lyrics(audio_path: &Path, user_offset_ms: i64) -> Option<Lyrics> {
    let lrc_path = find_sidecar_lrc(audio_path)?;
    let bytes = std::fs::read(&lrc_path).ok()?;
    let raw = decode_lrc_bytes(&bytes);
    Some(parse_lrc(&raw, LyricsSource::Sidecar, user_offset_ms))
}

pub fn read_embedded_lyrics(audio_path: &Path, user_offset_ms: i64) -> Option<Lyrics> {
    let tagged = Probe::open(audio_path).ok()?.read().ok()?;
    for tag in tagged.tags() {
        if let Some(raw) = tag.get_string(ItemKey::Lyrics) {
            if !raw.trim().is_empty() {
                return Some(parse_lrc(raw, LyricsSource::Embedded, user_offset_ms));
            }
        }
        for item in tag.items() {
            if let Some(val) = item.value().text() {
                if !val.trim().is_empty() {
                    let key_debug = format!("{:?}", item.key()).to_ascii_uppercase();
                    if key_debug.contains("LYRICS") || key_debug.contains("USLT") || key_debug.contains("SYLT") {
                        return Some(parse_lrc(val, LyricsSource::Embedded, user_offset_ms));
                    }
                }
            }
        }
    }
    None
}

pub fn clean_stream_title_artist(track: &TrackInfo) -> (String, String) {
    let mut title = track.title.clone();
    let mut artist = track.artist.clone().unwrap_or_default();

    for noise in [
        "(Official Video)",
        "(Official Music Video)",
        "(Official Audio)",
        "(Lyric Video)",
        "(Lyrics)",
        "[Official Video]",
        "[Official Audio]",
        "[MV]",
        "(MV)",
        "(Audio)",
    ] {
        title = replace_case_insensitive(&title, noise, "");
    }
    title = title.trim().to_string();

    if artist.ends_with("- Topic") {
        artist = artist.trim_end_matches("- Topic").trim().to_string();
    }

    if let Some((left, right)) = title.split_once(" - ") {
        if artist.is_empty() || track.kind == TrackKind::Stream {
            let l = left.trim();
            let r = right.trim();
            if !l.is_empty() && !r.is_empty() {
                return (r.to_string(), l.to_string());
            }
        }
    }

    (title, artist)
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    let lower_h = haystack.to_ascii_lowercase();
    let lower_n = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0;
    while let Some(pos) = lower_h[i..].find(&lower_n) {
        out.push_str(&haystack[i..i + pos]);
        out.push_str(replacement);
        i += pos + needle.len();
    }
    out.push_str(&haystack[i..]);
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibEntry {
    track_name: Option<String>,
    artist_name: Option<String>,
    duration: Option<f64>,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
    instrumental: Option<bool>,
}

pub fn fetch_lrclib(track: &TrackInfo, user_offset_ms: i64) -> Result<Option<Lyrics>, String> {
    let (title, artist) = if track.kind == TrackKind::Stream {
        clean_stream_title_artist(track)
    } else {
        (
            track.title.clone(),
            track.artist.clone().unwrap_or_default(),
        )
    };
    if title.is_empty() {
        return Ok(None);
    }

    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .new_agent();

    let dur_secs = track.duration_ms.map(|ms| (ms as f64 / 1000.0).round() as i64);

    // 1. /api/get if artist + duration available
    if !artist.is_empty() {
        let mut req = agent
            .get("https://lrclib.net/api/get")
            .header("User-Agent", "Oplos/0.1.0")
            .query("track_name", &title)
            .query("artist_name", &artist);
        if let Some(album) = track.album.as_deref().filter(|s| !s.is_empty()) {
            req = req.query("album_name", album);
        }
        if let Some(d) = dur_secs.filter(|&v| v > 0) {
            req = req.query("duration", &d.to_string());
        }
        if let Ok(mut resp) = req.call() {
            if resp.status().as_u16() == 200 {
                if let Ok(entry) = resp.body_mut().read_json::<LrclibEntry>() {
                    if let Some(lyr) = entry_to_lyrics(&entry, user_offset_ms) {
                        return Ok(Some(lyr));
                    }
                }
            }
        }
    }

    // 2. /api/search fallback
    let mut search_req = agent
        .get("https://lrclib.net/api/search")
        .header("User-Agent", "Oplos/0.1.0")
        .query("track_name", &title);
    if !artist.is_empty() {
        search_req = search_req.query("artist_name", &artist);
    }

    let mut resp = search_req
        .call()
        .map_err(|e| format!("LRCLIB tidak dapat dijangkau: {e}"))?;
    if resp.status().as_u16() != 200 {
        return Ok(None);
    }
    let list: Vec<LrclibEntry> = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("gagal parse respons LRCLIB: {e}"))?;

    let target_dur = track.duration_ms.map(|ms| ms as f64 / 1000.0);
    let mut best: Option<&LrclibEntry> = None;
    let mut best_score = i32::MIN;

    for item in &list {
        if item.instrumental.unwrap_or(false) {
            continue;
        }
        if item.synced_lyrics.is_none() && item.plain_lyrics.is_none() {
            continue;
        }
        if let (Some(td), Some(cd)) = (target_dur, item.duration) {
            if (td - cd).abs() > 3.0 {
                continue;
            }
        }
        let mut score = 0;
        if item.synced_lyrics.is_some() {
            score += 100;
        }
        if item
            .track_name
            .as_deref()
            .map(|n| n.eq_ignore_ascii_case(&title))
            .unwrap_or(false)
        {
            score += 40;
        }
        if !artist.is_empty()
            && item
                .artist_name
                .as_deref()
                .map(|a| a.to_ascii_lowercase().contains(&artist.to_ascii_lowercase()))
                .unwrap_or(false)
        {
            score += 30;
        }
        if score > best_score {
            best_score = score;
            best = Some(item);
        }
    }

    Ok(best.and_then(|e| entry_to_lyrics(e, user_offset_ms)))
}

fn entry_to_lyrics(entry: &LrclibEntry, user_offset_ms: i64) -> Option<Lyrics> {
    if let Some(synced) = entry.synced_lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
        return Some(parse_lrc(synced, LyricsSource::Lrclib, user_offset_ms));
    }
    if let Some(plain) = entry.plain_lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
        let mut lyr = parse_lrc(plain, LyricsSource::Lrclib, user_offset_ms);
        lyr.kind = LyricsKind::Plain;
        return Some(lyr);
    }
    None
}

pub fn save_sidecar_lrc(audio_path: &Path, raw: &str) -> Result<(), String> {
    let lrc_path = audio_path.with_extension("lrc");
    std::fs::write(&lrc_path, raw).map_err(|e| format!("gagal simpan .lrc: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oplos_core::Availability;

    #[test]
    fn cleans_stream_title_properly() {
        let t = TrackInfo {
            id: 1,
            kind: TrackKind::Stream,
            path: None,
            file_size: None,
            file_mtime: None,
            source_url: Some("https://youtube.com/watch?v=123".into()),
            extractor: Some("youtube".into()),
            remote_id: None,
            thumb_url: None,
            title: "Tulus - Monokrom (Official Music Video)".into(),
            artist: Some("Tulus - Topic".into()),
            album: None,
            album_artist: None,
            track_no: None,
            disc_no: None,
            year: None,
            genre: None,
            duration_ms: Some(215_000),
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
        let (title, artist) = clean_stream_title_artist(&t);
        assert_eq!(title, "Monokrom");
        assert_eq!(artist, "Tulus");
    }
}
