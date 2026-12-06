pub mod parser;
pub mod provider;

pub use parser::{active_line_index, decode_lrc_bytes, parse_lrc};
pub use provider::{
    clean_stream_title_artist, fetch_lrclib, find_sidecar_lrc, read_embedded_lyrics,
    read_sidecar_lyrics, save_sidecar_lrc,
};
