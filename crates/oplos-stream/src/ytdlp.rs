use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const YTDLP_RELEASE_API: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";

#[derive(Debug, Clone)]
pub struct ResolvedStream {
    pub page_url: String,
    pub direct_url: String,
    pub headers: HashMap<String, String>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub extractor: Option<String>,
    pub remote_id: Option<String>,
    pub thumb_url: Option<String>,
    pub duration_ms: Option<i64>,
    pub ext: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlaylistPreview {
    pub title: String,
    pub entries: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamErrorKind {
    UnavailablePermanent(String),
    Transient(String),
    Ambiguous(String),
    ToolBroken(String),
}

impl std::fmt::Display for StreamErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnavailablePermanent(m)
            | Self::Transient(m)
            | Self::Ambiguous(m)
            | Self::ToolBroken(m) => write!(f, "{m}"),
        }
    }
}

#[derive(Clone)]
pub struct YtDlpManager {
    bin_dir: PathBuf,
    cache_dir: Option<PathBuf>,
    js_runtime_pref: String,
    resolve_lock: Arc<RwLock<()>>,
    last_force_update: Arc<Mutex<Option<Instant>>>,
    etag: Arc<Mutex<Option<String>>>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct YtDlpJson {
    id: Option<String>,
    title: Option<String>,
    track: Option<String>,
    artist: Option<String>,
    uploader: Option<String>,
    album: Option<String>,
    duration: Option<f64>,
    thumbnail: Option<String>,
    extractor_key: Option<String>,
    extractor: Option<String>,
    ext: Option<String>,
    url: Option<String>,
    http_headers: Option<HashMap<String, String>>,
}

#[derive(Deserialize)]
struct YtDlpPlaylistJson {
    title: Option<String>,
    entries: Option<Vec<YtDlpPlaylistEntry>>,
}

#[derive(Deserialize)]
struct YtDlpPlaylistEntry {
    url: Option<String>,
    webpage_url: Option<String>,
    id: Option<String>,
}

impl YtDlpManager {
    pub fn new(bin_dir: PathBuf, js_runtime_pref: String) -> Self {
        let _ = fs::create_dir_all(&bin_dir);
        Self {
            bin_dir,
            cache_dir: None,
            js_runtime_pref,
            resolve_lock: Arc::new(RwLock::new(())),
            last_force_update: Arc::new(Mutex::new(None)),
            etag: Arc::new(Mutex::new(None)),
        }
    }

    /// Configures a cache directory for yt-dlp's extractor/player-JS cache
    /// (does not cache audio media files).
    pub fn with_cache_dir(mut self, cache_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&cache_dir);
        self.cache_dir = Some(cache_dir);
        self
    }

    pub fn local_ytdlp_path(&self) -> PathBuf {
        self.bin_dir.join("yt-dlp.exe")
    }

    pub fn find_ytdlp(&self) -> Option<PathBuf> {
        let local = self.local_ytdlp_path();
        if local.exists() {
            return Some(local);
        }
        find_in_path("yt-dlp.exe")
    }

    pub fn find_js_runtime(&self) -> Option<(String, String)> {
        // Check bin_dir for qjs.exe / quickjs.exe first if quickjs preferred
        let qjs_local = self.bin_dir.join("qjs.exe");
        if self.js_runtime_pref == "quickjs" && qjs_local.exists() {
            return Some(("quickjs".into(), qjs_local.to_string_lossy().to_string()));
        }
        if let Some(p) = find_in_path("qjs.exe") {
            return Some(("quickjs".into(), p.to_string_lossy().to_string()));
        }
        if let Some(p) = find_in_path("node.exe") {
            return Some(("node".into(), p.to_string_lossy().to_string()));
        }
        let std_node = Path::new(r"C:\Program Files\nodejs\node.exe");
        if std_node.exists() {
            return Some(("node".into(), std_node.to_string_lossy().to_string()));
        }
        if let Some(p) = find_in_path("deno.exe") {
            return Some(("deno".into(), p.to_string_lossy().to_string()));
        }
        None
    }

    pub fn get_version(&self) -> Option<String> {
        let exe = self.find_ytdlp()?;
        let out = Command::new(exe)
            .arg("--version")
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    pub fn ensure_and_check_update(&self, force: bool) -> Result<(String, bool), String> {
        if force {
            let mut guard = self.last_force_update.lock().unwrap();
            if let Some(prev) = *guard {
                if prev.elapsed() < Duration::from_secs(600) {
                    return Ok((
                        self.get_version().unwrap_or_else(|| "tidak diketahui".into()),
                        false,
                    ));
                }
            }
            *guard = Some(Instant::now());
        }

        let local_exe = self.local_ytdlp_path();
        let current_ver = if local_exe.exists() {
            self.get_version()
        } else {
            None
        };

        let agent = crate::range_source::build_native_tls_agent(15);

        let mut req = agent
            .get(YTDLP_RELEASE_API)
            .header("User-Agent", "Oplos/0.1.0")
            .header("Accept", "application/vnd.github+json");
        if !force {
            if let Some(tag) = self.etag.lock().unwrap().as_deref() {
                req = req.header("If-None-Match", tag);
            }
        }

        let mut resp = req
            .call()
            .map_err(|e| format!("gagal cek rilis yt-dlp: {e}"))?;
        let status = resp.status().as_u16();
        if status == 304 {
            return Ok((current_ver.unwrap_or_default(), false));
        }
        if status != 200 {
            return Err(format!("GitHub API mengembalikan status {status}"));
        }

        if let Some(et) = resp.headers().get("etag").and_then(|v| v.to_str().ok()) {
            *self.etag.lock().unwrap() = Some(et.to_string());
        }

        let release: GhRelease = resp
            .body_mut()
            .read_json()
            .map_err(|e| format!("gagal parse JSON rilis yt-dlp: {e}"))?;

        if current_ver.as_deref() == Some(release.tag_name.as_str()) {
            return Ok((release.tag_name, false));
        }

        let exe_asset = release
            .assets
            .iter()
            .find(|a| a.name == "yt-dlp.exe")
            .ok_or("aset yt-dlp.exe tidak ditemukan di rilis terbaru")?;
        let sums_asset = release
            .assets
            .iter()
            .find(|a| a.name == "SHA2-256SUMS")
            .ok_or("berkas SHA2-256SUMS tidak ditemukan di rilis terbaru")?;

        let sums_text = agent
            .get(&sums_asset.browser_download_url)
            .header("User-Agent", "Oplos/0.1.0")
            .call()
            .map_err(|e| format!("gagal unduh SHA2-256SUMS: {e}"))?
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("gagal baca SHA2-256SUMS: {e}"))?;

        let expected_hash = sums_text
            .lines()
            .find_map(|line| {
                let mut parts = line.split_whitespace();
                let hash = parts.next()?;
                let name = parts.next()?;
                if name == "yt-dlp.exe" {
                    Some(hash.to_ascii_lowercase())
                } else {
                    None
                }
            })
            .ok_or("checksum yt-dlp.exe tidak ada di SHA2-256SUMS")?;

        let dl_agent = crate::range_source::build_native_tls_agent(120);
        let mut bin_resp = dl_agent
            .get(&exe_asset.browser_download_url)
            .header("User-Agent", "Oplos/0.1.0")
            .call()
            .map_err(|e| format!("gagal unduh yt-dlp.exe: {e}"))?;

        let mut bytes = Vec::with_capacity(20 * 1024 * 1024);
        bin_resp
            .body_mut()
            .as_reader()
            .read_to_end(&mut bytes)
            .map_err(|e| format!("gagal membaca unduhan yt-dlp.exe: {e}"))?;

        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual_hash = format!("{:x}", hasher.finalize());
        if actual_hash != expected_hash {
            return Err("verifikasi SHA-256 yt-dlp.exe gagal".into());
        }

        let new_path = self.bin_dir.join("yt-dlp.exe.new");
        let bak_path = self.bin_dir.join("yt-dlp.exe.bak");
        fs::write(&new_path, &bytes).map_err(|e| format!("gagal tulis yt-dlp.exe.new: {e}"))?;

        let _lock = self.resolve_lock.write().unwrap();
        if local_exe.exists() {
            let _ = fs::remove_file(&bak_path);
            let _ = fs::rename(&local_exe, &bak_path);
        }
        fs::rename(&new_path, &local_exe).map_err(|e| format!("gagal mengganti yt-dlp.exe: {e}"))?;

        Ok((release.tag_name, true))
    }

    pub fn resolve_single(&self, page_url: &str) -> Result<ResolvedStream, StreamErrorKind> {
        match self.resolve_single_once(page_url) {
            Ok(res) => Ok(res),
            Err(StreamErrorKind::Ambiguous(msg)) => {
                if let Ok((_, true)) = self.ensure_and_check_update(true) {
                    self.resolve_single_once(page_url)
                } else {
                    Err(StreamErrorKind::Ambiguous(msg))
                }
            }
            Err(e) => Err(e),
        }
    }

    fn apply_cache_args(&self, cmd: &mut Command) {
        if let Some(ref dir) = self.cache_dir {
            cmd.arg("--cache-dir").arg(dir);
        } else {
            cmd.arg("--no-cache-dir");
        }
    }

    fn resolve_single_once(&self, page_url: &str) -> Result<ResolvedStream, StreamErrorKind> {
        let exe = self
            .find_ytdlp()
            .ok_or_else(|| StreamErrorKind::ToolBroken("yt-dlp.exe tidak ditemukan".into()))?;

        let mut cmd = Command::new(exe);
        cmd.args([
            "--ignore-config",
            "--no-warnings",
            "--no-playlist",
            "--socket-timeout",
            "10",
        ]);
        self.apply_cache_args(&mut cmd);
        if let Some((rt, rt_path)) = self.find_js_runtime() {
            cmd.args(["--js-runtimes", &format!("{rt}:{rt_path}")]);
        }
        cmd.args([
            "-f",
            "bestaudio[acodec=opus][protocol=https]/bestaudio[protocol=https]/bestaudio[acodec=opus]/bestaudio",
            "-J",
            "--",
            page_url,
        ]);
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);

        let _guard = self.resolve_lock.read().unwrap();
        let out = cmd
            .output()
            .map_err(|e| StreamErrorKind::ToolBroken(format!("gagal menjalankan yt-dlp: {e}")))?;
        drop(_guard);

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            return Err(classify_ytdlp_error(&stderr));
        }

        let parsed: YtDlpJson = serde_json::from_slice(&out.stdout).map_err(|e| {
            StreamErrorKind::ToolBroken(format!("output JSON yt-dlp tidak valid: {e}"))
        })?;

        let direct_url = parsed.url.ok_or_else(|| {
            StreamErrorKind::UnavailablePermanent("stream audio tidak ditemukan".into())
        })?;
        let title = parsed
            .track
            .clone()
            .or(parsed.title.clone())
            .unwrap_or_else(|| page_url.to_string());
        let artist = parsed.artist.or(parsed.uploader);

        Ok(ResolvedStream {
            page_url: page_url.to_string(),
            direct_url,
            headers: parsed.http_headers.unwrap_or_default(),
            title,
            artist,
            album: parsed.album,
            extractor: parsed.extractor_key.or(parsed.extractor),
            remote_id: parsed.id,
            thumb_url: parsed.thumbnail,
            duration_ms: parsed.duration.map(|d| (d * 1000.0).round() as i64),
            ext: parsed.ext,
        })
    }

    pub fn resolve_playlist(&self, playlist_url: &str) -> Result<PlaylistPreview, StreamErrorKind> {
        let exe = self
            .find_ytdlp()
            .ok_or_else(|| StreamErrorKind::ToolBroken("yt-dlp.exe tidak ditemukan".into()))?;

        let mut cmd = Command::new(exe);
        cmd.args([
            "--ignore-config",
            "--no-warnings",
            "--flat-playlist",
            "--socket-timeout",
            "10",
        ]);
        self.apply_cache_args(&mut cmd);
        cmd.args(["-J", "--", playlist_url]);
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);

        let _guard = self.resolve_lock.read().unwrap();
        let out = cmd
            .output()
            .map_err(|e| StreamErrorKind::ToolBroken(format!("gagal menjalankan yt-dlp: {e}")))?;
        drop(_guard);
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            return Err(classify_ytdlp_error(&stderr));
        }

        let parsed: YtDlpPlaylistJson = serde_json::from_slice(&out.stdout).map_err(|e| {
            StreamErrorKind::ToolBroken(format!("JSON playlist yt-dlp tidak valid: {e}"))
        })?;

        let mut urls = Vec::new();
        for entry in parsed.entries.unwrap_or_default() {
            if let Some(u) = entry.webpage_url.or(entry.url) {
                if u.starts_with("http://") || u.starts_with("https://") {
                    urls.push(u);
                } else if let Some(id) = entry.id {
                    urls.push(format!("https://www.youtube.com/watch?v={id}"));
                }
            }
        }
        Ok(PlaylistPreview {
            title: parsed.title.unwrap_or_else(|| "Playlist Stream".into()),
            entries: urls,
        })
    }
}

pub fn classify_ytdlp_error(stderr: &str) -> StreamErrorKind {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("video unavailable")
        || lower.contains("has been removed")
        || lower.contains("private video")
        || lower.contains("copyright")
        || lower.contains("account associated with this video has been terminated")
        || lower.contains("sign in to confirm your age")
        || lower.contains("this video is unavailable")
    {
        let reason = if lower.contains("private") {
            "video privat"
        } else if lower.contains("copyright") {
            "diblokir hak cipta"
        } else if lower.contains("age") {
            "terbatas usia"
        } else {
            "video dihapus atau tidak tersedia"
        };
        return StreamErrorKind::UnavailablePermanent(reason.into());
    }

    if lower.contains("http error 403")
        || lower.contains("signature")
        || lower.contains("challenge")
    {
        return StreamErrorKind::Ambiguous("gagal verifikasi stream (403/JS)".into());
    }

    if lower.contains("timed out")
        || lower.contains("unable to download")
        || lower.contains("getaddrinfo")
        || lower.contains("network is unreachable")
        || lower.contains("http error 429")
        || lower.contains("http error 5")
    {
        return StreamErrorKind::Transient("jaringan offline atau timeout".into());
    }

    StreamErrorKind::Ambiguous(
        stderr
            .lines()
            .last()
            .unwrap_or("gagal mengambil info stream")
            .trim()
            .to_string(),
    )
}

/// Extracts the Unix timestamp from the `expire=` query parameter of a direct CDN URL.
pub fn extract_url_expiry_epoch(direct_url: &str) -> Option<i64> {
    let query = direct_url.split('?').nth(1)?;
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("expire=") {
            if let Ok(ts) = val.parse::<i64>() {
                if ts > 0 {
                    return Some(ts);
                }
            }
        }
    }
    None
}

fn find_in_path(exe_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_ytdlp_errors() {
        assert!(matches!(
            classify_ytdlp_error("ERROR: [youtube] abc: Video unavailable. This video has been removed by the uploader"),
            StreamErrorKind::UnavailablePermanent(_)
        ));
        assert!(matches!(
            classify_ytdlp_error("ERROR: Unable to download webpage: <urlopen error timed out>"),
            StreamErrorKind::Transient(_)
        ));
        assert!(matches!(
            classify_ytdlp_error("ERROR: unable to download video data: HTTP Error 403: Forbidden"),
            StreamErrorKind::Ambiguous(_)
        ));
    }

    #[test]
    fn parses_url_expiry_param() {
        assert_eq!(
            extract_url_expiry_epoch("https://rr1.googlevideo.com/videoplayback?expire=1799999999&itag=251"),
            Some(1799999999)
        );
        assert_eq!(
            extract_url_expiry_epoch("https://example.com/audio.mp3"),
            None
        );
    }
}
