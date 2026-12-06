use oplos_core::StreamPlatform;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlValidationError {
    InvalidScheme,
    SpotifyDrm,
}

impl std::fmt::Display for UrlValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidScheme => write!(f, "Hanya tautan http:// atau https:// yang didukung."),
            Self::SpotifyDrm => write!(
                f,
                "Tautan Spotify tidak didukung (terlindung DRM). Gunakan file lokal atau tautan YouTube/SoundCloud/Bandcamp."
            ),
        }
    }
}

pub fn validate_stream_url(raw: &str) -> Result<String, UrlValidationError> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(UrlValidationError::InvalidScheme);
    }
    if lower.contains("open.spotify.com") || lower.contains("spotify.link") {
        return Err(UrlValidationError::SpotifyDrm);
    }
    Ok(trimmed.to_string())
}

pub fn looks_like_url(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

pub fn is_supported_smart_paste_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    lower.contains("youtube.com")
        || lower.contains("youtu.be")
        || lower.contains("music.youtube.com")
        || lower.contains("soundcloud.com")
        || lower.contains("bandcamp.com")
        || lower.contains("open.spotify.com")
}

pub fn detect_platform(url: &str, extractor: Option<&str>) -> StreamPlatform {
    StreamPlatform::from_extractor_and_url(extractor, url)
}

pub fn looks_like_playlist(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("list=") || lower.contains("/playlist") || lower.contains("/sets/")
}
