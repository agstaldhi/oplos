use oplos_core::{
    builtin_eq_presets, Availability, DeviceProfile, EqPreset, Lyrics, LyricsKind, LyricsSource,
    PlaylistId, PlaylistInfo, TrackId, TrackInfo, TrackKind,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct CachedStreamUrl {
    pub track_id: TrackId,
    pub direct_url: String,
    pub headers: HashMap<String, String>,
    pub ext: Option<String>,
    pub expires_at: i64,
}

pub struct LibraryDb {
    conn: Connection,
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl LibraryDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("gagal membuat direktori DB: {e}"))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("gagal membuka SQLite: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous  = NORMAL;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|e| format!("gagal set pragma SQLite: {e}"))?;

        let db = Self { conn };
        db.migrate()?;
        db.seed_builtin_presets()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<(), String> {
        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS library_folders (
                  path TEXT PRIMARY KEY
                );

                CREATE TABLE IF NOT EXISTS tracks (
                  id              INTEGER PRIMARY KEY,
                  kind            TEXT NOT NULL CHECK (kind IN ('local','stream')),
                  path            TEXT UNIQUE,
                  file_size       INTEGER,
                  file_mtime      INTEGER,
                  source_url      TEXT UNIQUE,
                  extractor       TEXT,
                  remote_id       TEXT,
                  thumb_url       TEXT,
                  title           TEXT NOT NULL,
                  artist          TEXT,
                  album           TEXT,
                  album_artist    TEXT,
                  track_no        INTEGER,
                  disc_no         INTEGER,
                  year            INTEGER,
                  genre           TEXT,
                  duration_ms     INTEGER,
                  format          TEXT,
                  sample_rate     INTEGER,
                  channels        INTEGER,
                  bit_depth       INTEGER,
                  bitrate_kbps    INTEGER,
                  availability    TEXT NOT NULL DEFAULT 'ok'
                                  CHECK (availability IN ('ok','unavailable','unknown')),
                  unavailable_reason TEXT,
                  last_checked_at INTEGER,
                  trim_end_ms     INTEGER,
                  trim_key        TEXT,
                  added_at        INTEGER NOT NULL,
                  play_count      INTEGER NOT NULL DEFAULT 0,
                  last_played_at  INTEGER,
                  CHECK ((kind='local'  AND path IS NOT NULL) OR
                         (kind='stream' AND source_url IS NOT NULL))
                );
                CREATE INDEX IF NOT EXISTS idx_tracks_kind   ON tracks(kind);
                CREATE INDEX IF NOT EXISTS idx_tracks_artist ON tracks(artist);
                CREATE INDEX IF NOT EXISTS idx_tracks_album  ON tracks(album, disc_no, track_no);

                CREATE TABLE IF NOT EXISTS playlists (
                  id         INTEGER PRIMARY KEY,
                  name       TEXT NOT NULL,
                  created_at INTEGER NOT NULL,
                  updated_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS playlist_items (
                  playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
                  position    INTEGER NOT NULL,
                  track_id    INTEGER NOT NULL REFERENCES tracks(id)    ON DELETE CASCADE,
                  PRIMARY KEY (playlist_id, position)
                );

                CREATE TABLE IF NOT EXISTS lyrics (
                  track_id     INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
                  kind         TEXT CHECK (kind IN ('synced','plain')),
                  source       TEXT CHECK (source IN ('lrclib','manual')),
                  content      TEXT,
                  offset_ms    INTEGER NOT NULL DEFAULT 0,
                  fetched_at   INTEGER,
                  not_found_at INTEGER
                );

                CREATE TABLE IF NOT EXISTS eq_presets (
                  id       INTEGER PRIMARY KEY,
                  name     TEXT NOT NULL UNIQUE,
                  gains    TEXT NOT NULL,
                  preamp   REAL NOT NULL DEFAULT 0,
                  builtin  INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS device_profiles (
                  endpoint_id   TEXT PRIMARY KEY,
                  friendly_name TEXT,
                  eq_preset_id  INTEGER REFERENCES eq_presets(id) ON DELETE SET NULL,
                  volume        REAL,
                  auto_switch   INTEGER NOT NULL DEFAULT 0,
                  priority      INTEGER NOT NULL DEFAULT 0,
                  last_seen_at  INTEGER
                );

                CREATE TABLE IF NOT EXISTS session (
                  key   TEXT PRIMARY KEY,
                  value TEXT
                );

                CREATE TABLE IF NOT EXISTS stream_url_cache (
                  track_id     INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
                  direct_url   TEXT NOT NULL,
                  headers_json TEXT NOT NULL,
                  ext          TEXT,
                  expires_at   INTEGER NOT NULL,
                  updated_at   INTEGER NOT NULL
                );
                ",
            )
            .map_err(|e| format!("migrasi DB gagal: {e}"))
    }

    fn seed_builtin_presets(&self) -> Result<(), String> {
        for p in builtin_eq_presets() {
            let gains = serde_json::to_string(&p.gains_db).unwrap_or_else(|_| "[0,0,0,0,0,0,0,0,0,0]".into());
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO eq_presets (name, gains, preamp, builtin) VALUES (?1, ?2, ?3, 1)",
                    params![p.name, gains, p.preamp_db],
                )
                .map_err(|e| format!("gagal seed eq_presets: {e}"))?;
        }
        Ok(())
    }

    pub fn add_folder(&self, path: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO library_folders (path) VALUES (?1)",
                params![path],
            )
            .map_err(|e| format!("gagal tambah folder: {e}"))?;
        Ok(())
    }

    pub fn remove_folder(&self, path: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM library_folders WHERE path = ?1", params![path])
            .map_err(|e| format!("gagal hapus folder: {e}"))?;
        Ok(())
    }

    pub fn list_folders(&self) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM library_folders ORDER BY path")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get_local_stat(&self, path: &str) -> Result<Option<(i64, i64, i64)>, String> {
        self.conn
            .query_row(
                "SELECT id, COALESCE(file_size, 0), COALESCE(file_mtime, 0) FROM tracks WHERE path = ?1",
                params![path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn upsert_local_track(&self, t: &TrackInfo) -> Result<TrackId, String> {
        let now = now_epoch();
        self.conn
            .execute(
                "INSERT INTO tracks (
                    kind, path, file_size, file_mtime, title, artist, album, album_artist,
                    track_no, disc_no, year, genre, duration_ms, format, sample_rate,
                    channels, bit_depth, bitrate_kbps, availability, added_at
                 ) VALUES (
                    'local', ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                    ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17, 'ok', ?18
                 )
                 ON CONFLICT(path) DO UPDATE SET
                    file_size=excluded.file_size,
                    file_mtime=excluded.file_mtime,
                    title=excluded.title,
                    artist=excluded.artist,
                    album=excluded.album,
                    album_artist=excluded.album_artist,
                    track_no=excluded.track_no,
                    disc_no=excluded.disc_no,
                    year=excluded.year,
                    genre=excluded.genre,
                    duration_ms=excluded.duration_ms,
                    format=excluded.format,
                    sample_rate=excluded.sample_rate,
                    channels=excluded.channels,
                    bit_depth=excluded.bit_depth,
                    bitrate_kbps=excluded.bitrate_kbps,
                    availability='ok',
                    unavailable_reason=NULL",
                params![
                    t.path,
                    t.file_size,
                    t.file_mtime,
                    t.title,
                    t.artist,
                    t.album,
                    t.album_artist,
                    t.track_no,
                    t.disc_no,
                    t.year,
                    t.genre,
                    t.duration_ms,
                    t.format,
                    t.sample_rate,
                    t.channels,
                    t.bit_depth,
                    t.bitrate_kbps,
                    now
                ],
            )
            .map_err(|e| format!("gagal upsert track lokal: {e}"))?;

        let id = self
            .conn
            .query_row("SELECT id FROM tracks WHERE path = ?1", params![t.path], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub fn upsert_stream_track(&self, t: &TrackInfo) -> Result<TrackId, String> {
        let now = now_epoch();
        self.conn
            .execute(
                "INSERT INTO tracks (
                    kind, source_url, extractor, remote_id, thumb_url, title, artist, album,
                    duration_ms, availability, unavailable_reason, last_checked_at, added_at
                 ) VALUES (
                    'stream', ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                    ?8, ?9, ?10, ?11, ?12
                 )
                 ON CONFLICT(source_url) DO UPDATE SET
                    extractor=excluded.extractor,
                    remote_id=excluded.remote_id,
                    thumb_url=excluded.thumb_url,
                    title=excluded.title,
                    artist=excluded.artist,
                    duration_ms=COALESCE(excluded.duration_ms, tracks.duration_ms),
                    availability='ok',
                    unavailable_reason=NULL,
                    last_checked_at=excluded.last_checked_at",
                params![
                    t.source_url,
                    t.extractor,
                    t.remote_id,
                    t.thumb_url,
                    t.title,
                    t.artist,
                    t.album,
                    t.duration_ms,
                    "ok",
                    Option::<String>::None,
                    now,
                    now
                ],
            )
            .map_err(|e| format!("gagal upsert track stream: {e}"))?;

        self.conn
            .query_row(
                "SELECT id FROM tracks WHERE source_url = ?1",
                params![t.source_url],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())
    }

    pub fn set_track_availability(
        &self,
        id: TrackId,
        availability: Availability,
        reason: Option<&str>,
    ) -> Result<(), String> {
        let avail_str = match availability {
            Availability::Ok => "ok",
            Availability::Unavailable => "unavailable",
            Availability::Unknown => "unknown",
        };
        self.conn
            .execute(
                "UPDATE tracks SET availability = ?1, unavailable_reason = ?2, last_checked_at = ?3 WHERE id = ?4",
                params![avail_str, reason, now_epoch(), id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_trim_end(&self, id: TrackId, trim_end_ms: i64, trim_key: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE tracks SET trim_end_ms = ?1, trim_key = ?2 WHERE id = ?3",
                params![trim_end_ms, trim_key, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn increment_play_count(&self, id: TrackId) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE tracks SET play_count = play_count + 1, last_played_at = ?1 WHERE id = ?2",
                params![now_epoch(), id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_track(&self, id: TrackId) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM tracks WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn remove_missing_local_tracks_in_folders(&self, existing_paths: &[String]) -> Result<usize, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, path FROM tracks WHERE kind = 'local'")
            .map_err(|e| e.to_string())?;
        let rows: Vec<(i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();

        let existing: std::collections::HashSet<&str> =
            existing_paths.iter().map(String::as_str).collect();
        let mut removed = 0;
        for (id, path) in rows {
            if !existing.contains(path.as_str()) && !Path::new(&path).exists() {
                self.conn
                    .execute("DELETE FROM tracks WHERE id = ?1", params![id])
                    .map_err(|e| e.to_string())?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn list_all_tracks(&self) -> Result<Vec<TrackInfo>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, kind, path, file_size, file_mtime, source_url, extractor, remote_id,
                        thumb_url, title, artist, album, album_artist, track_no, disc_no, year,
                        genre, duration_ms, format, sample_rate, channels, bit_depth, bitrate_kbps,
                        availability, unavailable_reason, trim_end_ms, play_count
                 FROM tracks
                 ORDER BY added_at ASC, id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], map_track_row).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get_track(&self, id: TrackId) -> Result<Option<TrackInfo>, String> {
        self.conn
            .query_row(
                "SELECT id, kind, path, file_size, file_mtime, source_url, extractor, remote_id,
                        thumb_url, title, artist, album, album_artist, track_no, disc_no, year,
                        genre, duration_ms, format, sample_rate, channels, bit_depth, bitrate_kbps,
                        availability, unavailable_reason, trim_end_ms, play_count
                 FROM tracks WHERE id = ?1",
                params![id],
                map_track_row,
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn list_unavailable_streams(&self) -> Result<Vec<TrackInfo>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, kind, path, file_size, file_mtime, source_url, extractor, remote_id,
                        thumb_url, title, artist, album, album_artist, track_no, disc_no, year,
                        genre, duration_ms, format, sample_rate, channels, bit_depth, bitrate_kbps,
                        availability, unavailable_reason, trim_end_ms, play_count
                 FROM tracks WHERE kind = 'stream' AND availability = 'unavailable'",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], map_track_row).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn list_playlists(&self) -> Result<Vec<PlaylistInfo>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT p.id, p.name, COUNT(pi.track_id)
                 FROM playlists p
                 LEFT JOIN playlist_items pi ON pi.playlist_id = p.id
                 GROUP BY p.id
                 ORDER BY p.created_at ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(PlaylistInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    track_count: r.get::<_, i64>(2)? as usize,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn create_playlist(&self, name: &str) -> Result<PlaylistId, String> {
        let now = now_epoch();
        self.conn
            .execute(
                "INSERT INTO playlists (name, created_at, updated_at) VALUES (?1, ?2, ?2)",
                params![name.trim(), now],
            )
            .map_err(|e| e.to_string())?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename_playlist(&self, id: PlaylistId, name: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE playlists SET name = ?1, updated_at = ?2 WHERE id = ?3",
                params![name.trim(), now_epoch(), id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_playlist(&self, id: PlaylistId) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM playlists WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_playlist_tracks(&self, id: PlaylistId) -> Result<Vec<TrackInfo>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT t.id, t.kind, t.path, t.file_size, t.file_mtime, t.source_url, t.extractor,
                        t.remote_id, t.thumb_url, t.title, t.artist, t.album, t.album_artist,
                        t.track_no, t.disc_no, t.year, t.genre, t.duration_ms, t.format,
                        t.sample_rate, t.channels, t.bit_depth, t.bitrate_kbps, t.availability,
                        t.unavailable_reason, t.trim_end_ms, t.play_count
                 FROM playlist_items pi
                 JOIN tracks t ON t.id = pi.track_id
                 WHERE pi.playlist_id = ?1
                 ORDER BY pi.position ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![id], map_track_row).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn add_tracks_to_playlist(&self, id: PlaylistId, track_ids: &[TrackId]) -> Result<(), String> {
        let max_pos: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(position), -1) FROM playlist_items WHERE playlist_id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        let mut pos = max_pos + 1;
        for &tid in track_ids {
            self.conn
                .execute(
                    "INSERT INTO playlist_items (playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
                    params![id, pos, tid],
                )
                .map_err(|e| e.to_string())?;
            pos += 1;
        }
        self.conn
            .execute(
                "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
                params![now_epoch(), id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn remove_playlist_item(&self, id: PlaylistId, position: usize) -> Result<(), String> {
        let mut items = self.get_playlist_track_ids(id)?;
        if position < items.len() {
            items.remove(position);
            self.replace_playlist_items(id, &items)?;
        }
        Ok(())
    }

    pub fn reorder_playlist_item(&self, id: PlaylistId, from: usize, to: usize) -> Result<(), String> {
        let mut items = self.get_playlist_track_ids(id)?;
        if from < items.len() && to < items.len() && from != to {
            let item = items.remove(from);
            items.insert(to, item);
            self.replace_playlist_items(id, &items)?;
        }
        Ok(())
    }

    pub fn get_playlist_track_ids(&self, id: PlaylistId) -> Result<Vec<TrackId>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT track_id FROM playlist_items WHERE playlist_id = ?1 ORDER BY position ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    fn replace_playlist_items(&self, id: PlaylistId, track_ids: &[TrackId]) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM playlist_items WHERE playlist_id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        for (idx, &tid) in track_ids.iter().enumerate() {
            self.conn
                .execute(
                    "INSERT INTO playlist_items (playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
                    params![id, idx as i64, tid],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    // Lyrics DB cache
    pub fn get_cached_lyrics(&self, track_id: TrackId) -> Result<Option<(Option<Lyrics>, i64, Option<i64>)>, String> {
        let row: Option<(Option<String>, Option<String>, Option<String>, i64, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT kind, source, content, offset_ms, not_found_at FROM lyrics WHERE track_id = ?1",
                params![track_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let Some((kind_s, source_s, content, offset_ms, not_found_at)) = row else {
            return Ok(None);
        };
        if let Some(raw) = content {
            let kind = if kind_s.as_deref() == Some("synced") {
                LyricsKind::Synced
            } else {
                LyricsKind::Plain
            };
            let source = match source_s.as_deref() {
                Some("lrclib") => LyricsSource::Lrclib,
                _ => LyricsSource::Manual,
            };
            Ok(Some((
                Some(Lyrics {
                    kind,
                    source,
                    lines: Vec::new(),
                    raw_text: raw,
                    offset_ms,
                }),
                offset_ms,
                not_found_at,
            )))
        } else {
            Ok(Some((None, offset_ms, not_found_at)))
        }
    }

    pub fn save_lyrics_cache(
        &self,
        track_id: TrackId,
        kind: Option<LyricsKind>,
        source: LyricsSource,
        content: Option<&str>,
        offset_ms: i64,
    ) -> Result<(), String> {
        let kind_s = kind.map(|k| match k {
            LyricsKind::Synced => "synced",
            LyricsKind::Plain => "plain",
        });
        let source_s = match source {
            LyricsSource::Lrclib => Some("lrclib"),
            LyricsSource::Manual => Some("manual"),
            _ => None,
        };
        let now = now_epoch();
        let (fetched_at, not_found_at) = if content.is_some() {
            (Some(now), None)
        } else {
            (None, Some(now))
        };
        self.conn
            .execute(
                "INSERT INTO lyrics (track_id, kind, source, content, offset_ms, fetched_at, not_found_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(track_id) DO UPDATE SET
                    kind=excluded.kind,
                    source=excluded.source,
                    content=excluded.content,
                    offset_ms=COALESCE(lyrics.offset_ms, excluded.offset_ms),
                    fetched_at=excluded.fetched_at,
                    not_found_at=excluded.not_found_at",
                params![track_id, kind_s, source_s, content, offset_ms, fetched_at, not_found_at],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_lyrics_offset(&self, track_id: TrackId, offset_ms: i64) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO lyrics (track_id, offset_ms) VALUES (?1, ?2)
                 ON CONFLICT(track_id) DO UPDATE SET offset_ms = excluded.offset_ms",
                params![track_id, offset_ms],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_lyrics_offset(&self, track_id: TrackId) -> i64 {
        self.conn
            .query_row(
                "SELECT offset_ms FROM lyrics WHERE track_id = ?1",
                params![track_id],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    // EQ Presets & Device Profiles
    pub fn list_eq_presets(&self) -> Result<Vec<EqPreset>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, gains, preamp, builtin FROM eq_presets ORDER BY builtin DESC, id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let id: i64 = r.get(0)?;
                let name: String = r.get(1)?;
                let gains_s: String = r.get(2)?;
                let preamp: f32 = r.get(3)?;
                let builtin: i64 = r.get(4)?;
                let gains_vec: Vec<f32> = serde_json::from_str(&gains_s).unwrap_or_else(|_| vec![0.0; 10]);
                let mut gains_db = [0.0f32; 10];
                for (i, v) in gains_vec.into_iter().take(10).enumerate() {
                    gains_db[i] = v;
                }
                Ok(EqPreset {
                    id,
                    name,
                    gains_db,
                    preamp_db: preamp,
                    builtin: builtin != 0,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn save_eq_preset(&self, name: &str, gains: &[f32; 10], preamp: f32) -> Result<i64, String> {
        let gains_s = serde_json::to_string(gains).map_err(|e| e.to_string())?;
        self.conn
            .execute(
                "INSERT INTO eq_presets (name, gains, preamp, builtin) VALUES (?1, ?2, ?3, 0)
                 ON CONFLICT(name) DO UPDATE SET gains=excluded.gains, preamp=excluded.preamp",
                params![name.trim(), gains_s, preamp],
            )
            .map_err(|e| e.to_string())?;
        self.conn
            .query_row("SELECT id FROM eq_presets WHERE name = ?1", params![name.trim()], |r| r.get(0))
            .map_err(|e| e.to_string())
    }

    pub fn get_device_profile(&self, endpoint_id: &str) -> Result<Option<DeviceProfile>, String> {
        self.conn
            .query_row(
                "SELECT endpoint_id, COALESCE(friendly_name, ''), eq_preset_id, volume, auto_switch, priority
                 FROM device_profiles WHERE endpoint_id = ?1",
                params![endpoint_id],
                |r| {
                    Ok(DeviceProfile {
                        endpoint_id: r.get(0)?,
                        friendly_name: r.get(1)?,
                        eq_preset_id: r.get(2)?,
                        volume: r.get(3)?,
                        auto_switch: r.get::<_, i64>(4)? != 0,
                        priority: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn upsert_device_profile(&self, profile: &DeviceProfile) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO device_profiles (endpoint_id, friendly_name, eq_preset_id, volume, auto_switch, priority, last_seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(endpoint_id) DO UPDATE SET
                    friendly_name=excluded.friendly_name,
                    eq_preset_id=excluded.eq_preset_id,
                    volume=excluded.volume,
                    auto_switch=excluded.auto_switch,
                    priority=excluded.priority,
                    last_seen_at=excluded.last_seen_at",
                params![
                    profile.endpoint_id,
                    profile.friendly_name,
                    profile.eq_preset_id,
                    profile.volume,
                    if profile.auto_switch { 1 } else { 0 },
                    profile.priority,
                    now_epoch()
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_session_val(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO session (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_session_vals(&self, pairs: &[(&str, &str)]) -> Result<(), String> {
        let tx = self.conn.unchecked_transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO session (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                )
                .map_err(|e| e.to_string())?;
            for (k, v) in pairs {
                stmt.execute(params![k, v]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn get_session_val(&self, key: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row("SELECT value FROM session WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn upsert_stream_url_cache(
        &self,
        track_id: TrackId,
        direct_url: &str,
        headers: &HashMap<String, String>,
        ext: Option<&str>,
        expires_at: i64,
    ) -> Result<(), String> {
        let headers_json = serde_json::to_string(headers).unwrap_or_else(|_| "{}".into());
        self.conn
            .execute(
                "INSERT INTO stream_url_cache (track_id, direct_url, headers_json, ext, expires_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(track_id) DO UPDATE SET
                    direct_url=excluded.direct_url,
                    headers_json=excluded.headers_json,
                    ext=excluded.ext,
                    expires_at=excluded.expires_at,
                    updated_at=excluded.updated_at",
                params![track_id, direct_url, headers_json, ext, expires_at, now_epoch()],
            )
            .map_err(|e| format!("gagal simpan stream cache: {e}"))?;
        Ok(())
    }

    pub fn load_valid_stream_url_cache(&self) -> Result<Vec<CachedStreamUrl>, String> {
        let min_valid = now_epoch() + 60;
        let _ = self.conn.execute(
            "DELETE FROM stream_url_cache WHERE expires_at <= ?1",
            params![min_valid],
        );
        let mut stmt = self
            .conn
            .prepare(
                "SELECT track_id, direct_url, headers_json, ext, expires_at
                 FROM stream_url_cache
                 WHERE expires_at > ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![min_valid], |r| {
                let hdr_str: String = r.get(2)?;
                let headers: HashMap<String, String> =
                    serde_json::from_str(&hdr_str).unwrap_or_default();
                Ok(CachedStreamUrl {
                    track_id: r.get(0)?,
                    direct_url: r.get(1)?,
                    headers,
                    ext: r.get(3)?,
                    expires_at: r.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn delete_stream_url_cache(&self, track_id: TrackId) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM stream_url_cache WHERE track_id = ?1",
                params![track_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn map_track_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TrackInfo> {
    let kind_s: String = r.get(1)?;
    let avail_s: String = r.get(23)?;
    Ok(TrackInfo {
        id: r.get(0)?,
        kind: if kind_s == "stream" {
            TrackKind::Stream
        } else {
            TrackKind::Local
        },
        path: r.get(2)?,
        file_size: r.get(3)?,
        file_mtime: r.get(4)?,
        source_url: r.get(5)?,
        extractor: r.get(6)?,
        remote_id: r.get(7)?,
        thumb_url: r.get(8)?,
        title: r.get(9)?,
        artist: r.get(10)?,
        album: r.get(11)?,
        album_artist: r.get(12)?,
        track_no: r.get(13)?,
        disc_no: r.get(14)?,
        year: r.get(15)?,
        genre: r.get(16)?,
        duration_ms: r.get(17)?,
        format: r.get(18)?,
        sample_rate: r.get(19)?,
        channels: r.get(20)?,
        bit_depth: r.get(21)?,
        bitrate_kbps: r.get(22)?,
        availability: match avail_s.as_str() {
            "unavailable" => Availability::Unavailable,
            "unknown" => Availability::Unknown,
            _ => Availability::Ok,
        },
        unavailable_reason: r.get(24)?,
        trim_end_ms: r.get(25)?,
        play_count: r.get(26)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_stream_track(url: &str) -> TrackInfo {
        TrackInfo {
            id: 0,
            kind: TrackKind::Stream,
            path: None,
            file_size: None,
            file_mtime: None,
            source_url: Some(url.to_string()),
            extractor: Some("yt".to_string()),
            remote_id: Some("abc".to_string()),
            thumb_url: None,
            title: "Stream Test".to_string(),
            artist: None,
            album: None,
            album_artist: None,
            track_no: None,
            disc_no: None,
            year: None,
            genre: None,
            duration_ms: None,
            format: Some("OPUS".to_string()),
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
    fn stream_url_cache_roundtrip_and_expiry() {
        let dir = std::env::temp_dir().join(format!("oplos_db_test_{}", now_epoch()));
        let db_path = dir.join("test.db");
        let db = LibraryDb::open(&db_path).expect("open db");

        let t1 = db.upsert_stream_track(&make_stream_track("https://youtu.be/1")).unwrap();
        let t2 = db.upsert_stream_track(&make_stream_track("https://youtu.be/2")).unwrap();

        let mut hdrs = HashMap::new();
        hdrs.insert("User-Agent".into(), "TestUA".into());
        db.upsert_stream_url_cache(t1, "https://cdn/1", &hdrs, Some("webm"), now_epoch() + 3600)
            .unwrap();
        db.upsert_stream_url_cache(t2, "https://cdn/2", &hdrs, Some("webm"), now_epoch() - 10)
            .unwrap();

        let loaded = db.load_valid_stream_url_cache().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].track_id, t1);
        assert_eq!(loaded[0].direct_url, "https://cdn/1");
        assert_eq!(loaded[0].headers.get("User-Agent").map(String::as_str), Some("TestUA"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
