use oplos_core::{LyricLine, Lyrics, LyricsKind, LyricsSource};

pub fn decode_lrc_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            // Windows-1252 fallback for western bytes
            bytes.iter().map(|&b| windows_1252_to_char(b)).collect()
        }
    }
}

fn windows_1252_to_char(b: u8) -> char {
    match b {
        0x80 => '€', 0x82 => '‚', 0x83 => 'ƒ', 0x84 => '„', 0x85 => '…',
        0x86 => '†', 0x87 => '‡', 0x88 => 'ˆ', 0x89 => '‰', 0x8A => 'Š',
        0x8B => '‹', 0x8C => 'Œ', 0x8E => 'Ž', 0x91 => '‘', 0x92 => '’',
        0x93 => '“', 0x94 => '”', 0x95 => '•', 0x96 => '–', 0x97 => '—',
        0x98 => '˜', 0x99 => '™', 0x9A => 'š', 0x9B => '›', 0x9C => 'œ',
        0x9E => 'ž', 0x9F => 'Ÿ',
        other => other as char,
    }
}

pub fn parse_lrc(raw: &str, source: LyricsSource, user_offset_ms: i64) -> Lyrics {
    let mut lines: Vec<LyricLine> = Vec::new();
    let mut file_offset_ms: i64 = 0;

    for raw_line in raw.lines() {
        let mut rest = raw_line.trim();
        if rest.is_empty() {
            continue;
        }
        let mut timestamps: Vec<i64> = Vec::new();

        while rest.starts_with('[') {
            let Some(close) = rest.find(']') else {
                break;
            };
            let tag = &rest[1..close];
            if let Some(ts) = parse_timestamp_ms(tag) {
                timestamps.push(ts);
                rest = &rest[close + 1..];
            } else if let Some(val) = tag.strip_prefix("offset:") {
                if let Ok(off) = val.trim().parse::<i64>() {
                    file_offset_ms = off;
                }
                rest = &rest[close + 1..];
            } else if is_metadata_tag(tag) {
                rest = &rest[close + 1..];
            } else {
                break;
            }
        }

        if !timestamps.is_empty() {
            let cleaned = strip_enhanced_tags(rest.trim());
            for ts in timestamps {
                lines.push(LyricLine {
                    t_ms: ts,
                    text: cleaned.clone(),
                });
            }
        }
    }

    if lines.is_empty() {
        let plain_lines: Vec<LyricLine> = raw
            .lines()
            .map(|l| LyricLine {
                t_ms: 0,
                text: l.trim().to_string(),
            })
            .collect();
        return Lyrics {
            kind: LyricsKind::Plain,
            source,
            lines: plain_lines,
            raw_text: raw.to_string(),
            offset_ms: user_offset_ms,
        };
    }

    lines.sort_by_key(|l| l.t_ms);
    Lyrics {
        kind: LyricsKind::Synced,
        source,
        lines,
        raw_text: raw.to_string(),
        offset_ms: file_offset_ms + user_offset_ms,
    }
}

fn is_metadata_tag(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    lower.starts_with("ar:")
        || lower.starts_with("ti:")
        || lower.starts_with("al:")
        || lower.starts_with("au:")
        || lower.starts_with("by:")
        || lower.starts_with("length:")
        || lower.starts_with("re:")
        || lower.starts_with("ve:")
}

fn parse_timestamp_ms(tag: &str) -> Option<i64> {
    let (min_s, sec_part) = tag.trim().split_once(':')?;
    let mins: i64 = min_s.trim().parse().ok()?;
    if mins < 0 {
        return None;
    }
    let (sec_s, frac_s) = match sec_part.split_once('.').or_else(|| sec_part.split_once(':')) {
        Some((s, f)) => (s, Some(f)),
        None => (sec_part, None),
    };
    let secs: i64 = sec_s.trim().parse().ok()?;
    let ms: i64 = match frac_s {
        Some(f) => {
            let digits: String = f.chars().take_while(|c| c.is_ascii_digit()).collect();
            match digits.len() {
                0 => 0,
                1 => digits.parse::<i64>().ok()? * 100,
                2 => digits.parse::<i64>().ok()? * 10,
                _ => digits[..3].parse::<i64>().ok()?,
            }
        }
        None => 0,
    };
    Some((mins * 60 + secs) * 1000 + ms)
}

fn strip_enhanced_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            let mut buf = String::new();
            let mut closed = false;
            for nc in chars.by_ref() {
                if nc == '>' {
                    closed = true;
                    break;
                }
                buf.push(nc);
            }
            if !closed {
                out.push('<');
                out.push_str(&buf);
            } else if parse_timestamp_ms(&buf).is_none() {
                out.push('<');
                out.push_str(&buf);
                out.push('>');
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn active_line_index(lyrics: &Lyrics, position_ms: i64) -> Option<usize> {
    if lyrics.kind != LyricsKind::Synced || lyrics.lines.is_empty() {
        return None;
    }
    let target = position_ms + lyrics.offset_ms;
    let idx = lyrics.lines.partition_point(|l| l.t_ms <= target);
    if idx == 0 {
        None
    } else {
        Some(idx - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_timestamp_and_offset() {
        let raw = "[ti:Test]\n[offset:-250]\n[00:10.50][00:25.123]Baris <00:11.00>satu\n[00:15.00]\n";
        let lyr = parse_lrc(raw, LyricsSource::Sidecar, 100);
        assert_eq!(lyr.kind, LyricsKind::Synced);
        assert_eq!(lyr.offset_ms, -150);
        assert_eq!(lyr.lines.len(), 3);
        assert_eq!(lyr.lines[0].t_ms, 10500);
        assert_eq!(lyr.lines[0].text, "Baris satu");
        assert_eq!(lyr.lines[1].t_ms, 15000);
        assert_eq!(lyr.lines[1].text, "");
        assert_eq!(lyr.lines[2].t_ms, 25123);
        assert_eq!(active_line_index(&lyr, 10700), Some(0));
        assert_eq!(active_line_index(&lyr, 16000), Some(1));
    }
}
