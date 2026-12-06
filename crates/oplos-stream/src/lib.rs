pub mod platform;
pub mod range_source;
pub mod ytdlp;

pub use platform::{
    detect_platform, is_supported_smart_paste_url, looks_like_playlist, looks_like_url,
    validate_stream_url,
};
pub use range_source::{fetch_small_bytes, HttpRangeSource, ReResolveFn};
pub use ytdlp::{
    classify_ytdlp_error, extract_url_expiry_epoch, PlaylistPreview, ResolvedStream,
    StreamErrorKind, YtDlpManager,
};
