# Oplos — Design Document

| | |
|---|---|
| **Versi dokumen** | 0.1 (Draft) |
| **Tanggal** | 2 Desember 2026 |
| **Dokumen terkait** | [`PRD.md`](./PRD.md) |
| **Catatan** | Versi crate dan detail API harus diverifikasi saat implementasi (Fase 0). Dokumen ini menetapkan arah dan keputusan, bukan kunci versi. |

---

## 1. Prinsip Desain

1. **Hemat di setiap lapisan:** tanpa async runtime berat, tanpa webview, tanpa dependensi yang tidak perlu.
2. **Thread audio sakral:** tidak ada alokasi, lock, I/O, atau logging di jalur real-time.
3. **UI tidak pernah menunggu:** semua kerja lambat berada di thread lain; UI hanya menerima event.
4. **Nol redraw saat idle:** tidak ada timer atau animasi yang jalan ketika tidak perlu.
5. **Gagal dengan anggun:** perangkat dicabut, jaringan putus, yt-dlp rusak, file korup, semuanya punya jalur pemulihan.
6. **Tanpa cache audio ke disk** untuk stream (hard constraint).

## 2. Arsitektur Tingkat Tinggi

```
                          +---------------------------+
                          |        UI (Slint)         |   thread UI
                          |  main window, lyrics, EQ  |
                          +-----------+---------------+
                       Command (mpsc) |  ^ Event (invoke_from_event_loop)
                                      v  |
                          +---------------------------+
                          |       Core Controller     |   thread kontrol
                          |  state machine, queue,    |
                          |  sesi, device profile     |
                          +--+------+-------+------+--+
                             |      |       |      |
        +--------------------+      |       |      +----------------------+
        v                           v       v                             v
+---------------+        +----------------+  +----------------+   +----------------+
|   Library     |        |  Audio Engine  |  |   Streaming    |   |    Lyrics      |
| SQLite, scan, |        |  (lihat §5)    |  | yt-dlp mgr,    |   | LRC parser,    |
| tags, M3U     |        |                |  | resolver, HTTP |   | LRCLIB client  |
+---------------+        +-------+--------+  +--------+-------+   +----------------+
                                 |                    |
                                 v                    |
        +------------------------------------------+  |
        |  Deck A / Deck B  (decoder -> resampler) |<-+  PcmSource (file / HTTP range)
        |        -> Mixer (crossfade, EQ,          |
        |           limiter, gain) -> Output Bus   |
        +--------------------+---------------------+
                             |  ring buffer lock-free (SPSC)
                             v
                  +----------------------+
                  | Sink (WASAPI, MMCSS) |   thread audio real-time
                  +----------------------+
                             |
                       Perangkat output
```

## 3. Tech Stack

| Lapisan | Pilihan | Alasan | Alternatif |
|---|---|---|---|
| Bahasa | Rust (stable), target `x86_64-pc-windows-msvc` | Sesuai kebutuhan | — |
| UI | **Slint** (backend winit, **software renderer**) | Ringan, deklaratif, RAM kecil; software renderer menghindari konteks GPU/driver | Slint + femtovg (OpenGL); egui; Win32 murni (`windows` crate) bila Slint gagal target RAM |
| Dekode | **symphonia** (MP3, FLAC, WAV, AIFF, AAC-LC, ALAC, Vorbis, OGG, MP4, MKV/WebM) | Pure Rust, tanpa DLL | FFmpeg (terlalu besar) |
| Opus | libopus statis via crate binding (`opus`/`audiopus`) | Symphonia belum memiliki decoder Opus pada saat dokumen ini ditulis; **verifikasi di spike** | Decoder Opus pure Rust bila matang |
| Resampling | **rubato** (sinc) | Kualitas tinggi, pure Rust | SRC bawaan Windows (kualitas lebih rendah) |
| Output audio | **WASAPI langsung** via crate `windows` (shared, event-driven, MMCSS) | Kontrol penuh atas handoff perangkat dan `IMMNotificationClient` | `cpal` (lebih sederhana, kontrol handoff terbatas) sebagai prototipe |
| Ring buffer | `rtrb` (SPSC lock-free) | Aman untuk thread real-time | `ringbuf` |
| Tag/metadata | **lofty** | Pure Rust, semua format utama, cover art, USLT/SYLT | `symphonia-metadata` (lebih terbatas) |
| Database | **rusqlite** (bundled SQLite, fitur minimal) | Playlist, lirik, profil, sesi; ±1 MB | File JSON (kurang andal untuk relasi) |
| HTTP | **ureq** (blocking) + TLS bawaan Windows (SChannel) bila memungkinkan | Tanpa tokio, ukuran kecil | `reqwest` (berat), WinHTTP langsung |
| JSON/Config | `serde`, `serde_json`, `toml` | Standar | — |
| Gambar cover | decoder ringan (`zune-jpeg`, `png`) + downscale manual ≤ 256 px | Hindari crate `image` penuh | `image` bila ukuran biner masih aman |
| File watcher | `notify` (ReadDirectoryChangesW) | Ringan | Scan ulang manual saja |
| Sistem Windows | `windows` crate (fitur minimal): MMDevice, WASAPI, SMTC, RegisterHotKey, tray | Hanya API yang dipakai | — |
| Logging | `log` + penulis file sederhana (level default `warn`, rotasi) | Ringan | `tracing` (lebih berat) |
| Proses eksternal | `std::process::Command` dengan `CREATE_NO_WINDOW` | Tanpa kilatan jendela konsol | — |

**Tidak dipakai:** tokio/async-std, reqwest, Electron/WebView, FFmpeg, crate GUI besar tambahan.

## 4. Struktur Workspace

```
oplos/
├─ Cargo.toml                  # workspace + profil release
├─ crates/
│  ├─ oplos-app/               # binary: main(), wiring, file .slint
│  │  ├─ src/
│  │  └─ ui/                   # main.slint, components/*.slint, theme.slint
│  ├─ oplos-core/              # tipe domain, Command/Event, state machine, antrean
│  ├─ oplos-audio/             # decode, resample, deck, mixer, crossfade, EQ, limiter,
│  │                           #   silence detector, output bus, sink WASAPI
│  ├─ oplos-stream/            # ytdlp manager, resolver, HttpRangeSource, deteksi platform
│  ├─ oplos-library/           # schema + migrasi DB, scanner, tag reader, playlist, M3U
│  ├─ oplos-lyrics/            # parser LRC, provider (sidecar/tag/LRCLIB), pencocokan
│  └─ oplos-platform/          # enumerasi perangkat, notifikasi, SMTC, hotkey, tray
├─ assets/                     # ikon app (.ico), preset EQ bawaan
└─ docs/                       # PRD.md, DESIGN.md
```

Aturan dependensi: `oplos-core` tidak bergantung pada crate berat; `oplos-audio` tidak mengenal UI maupun DB; `oplos-app` adalah satu-satunya tempat yang menyambungkan semuanya.

## 5. Audio Engine

### 5.1 Model Thread

| Thread | Tugas | Catatan |
|---|---|---|
| UI | Event loop Slint | Tidak ada pekerjaan berat |
| Core | Menerima `Command`, memegang state, mengirim `Event` | Satu thread, `std::sync::mpsc` |
| Decoder A / B | Satu per deck: baca sumber → decode → resample ke 48 kHz → isi ring buffer deck | Prioritas normal |
| Mixer | Menarik dari deck, crossfade, EQ, limiter, gain → ring buffer output | Prioritas tinggi; tanpa alokasi di loop |
| Sink | Callback WASAPI event-driven, hanya menyalin dari ring buffer output | **MMCSS "Pro Audio"**, tanpa lock/alokasi |
| Network | Pembaca HTTP range untuk deck stream | Terbatas, buffer bounded |
| Worker (2) | Scan library, analisis silence, fetch lirik, update yt-dlp, thumbnail | Prioritas rendah |

### 5.2 Aliran Data

```
Sumber (file / HTTP range)
   -> Demux + Decode (symphonia / libopus)       f32, sample rate asli
   -> Resample ke 48 kHz (hanya bila beda)       rubato
   -> Ring buffer Deck (±2 dtk)                  SPSC
   -> Mixer:  gain deck x crossfade curve
              -> EQ 10-band (biquad x 10) + preamp
              -> Limiter (look-ahead singkat)
              -> Volume (smoothing)
   -> Output Bus -> Ring buffer Sink (±200 ms)
   -> [Resampler sink, hanya bila perangkat != 48 kHz] -> WASAPI
```

**Keputusan:** format internal tetap **f32 stereo 48 kHz**. Ini menyederhanakan crossfade (dua lagu beda sample rate), koefisien EQ, dan handoff perangkat. Biayanya resampling ganda hanya terjadi bila perangkat berjalan di 44,1 kHz, dan rubato sinc bersifat transparan secara pendengaran. Opsi masa depan: internal rate mengikuti perangkat.

Format mix perangkat selalu diambil dari `GetMixFormat()` (shared mode). Bila bukan stereo, di-*downmix*/di-*upmix* di Output Bus.

### 5.3 Estimasi Memori Audio

| Buffer | Ukuran |
|---|---|
| Ring Deck (2 dtk × 48000 × 2 ch × 4 B) | ±768 KB per deck → 1,5 MB (2 deck) |
| Ring Sink (200 ms) | ±77 KB |
| Buffer HTTP stream (jendela terbatas) | maks 2 MB per deck stream |
| Total audio saat crossfade stream | < 8 MB |

### 5.4 Crossfade dan Gapless

- Mixer punya dua deck. **Effective end** lagu = `min(durasi, trim_end_ms)`.
- Saat sisa waktu ≤ `crossfade_ms`, deck berikutnya dimulai. Gain: `out = cos(t·π/2)`, `in = sin(t·π/2)` (equal-power), `t ∈ [0,1]`.
- `crossfade_ms = 0` → **gapless**: deck berikutnya sudah ter-*prefill* dan dimulai tepat di batas sampel. Gunakan informasi gapless dari decoder (encoder delay/padding) agar tidak ada celah MP3/AAC.
- Crossfade dilewati bila lagu berikutnya adalah track berurutan di album yang sama (hindari merusak album gapless/live).
- Persiapan deck berikutnya: lokal dibuka ~5 dtk sebelum akhir; stream di-*pre-resolve* ~20 dtk sebelum akhir (URL + buffer awal, di RAM).
- Seek memakai fade 5–10 ms untuk menghindari klik.

### 5.5 Equalizer

- 10 band peaking biquad (RBJ cookbook), pusat: 32, 64, 125, 250, 500, 1k, 2k, 4k, 8k, 16k Hz, Q ≈ 1,41, gain ±12 dB.
- Koefisien dihitung ulang di thread kontrol, dikirim ke mixer lewat slot atomik (*double buffer*); transisi dihaluskan (interpolasi koefisien/crossfade 10 ms) agar tidak ada klik.
- **Auto-preamp:** preamp = −(gain positif maksimum di respons gabungan) agar tidak clipping; limiter sebagai jaring pengaman terakhir.
- Bypass total (Flat) = lewati blok EQ sepenuhnya (0 CPU).
- Preset disimpan di DB; preset aktif dapat terikat ke **Device Profile**.

### 5.6 Trim Silence

**Parameter (config):** `threshold_db = -50`, `min_silence_ms = 4000`, `tail_pad_ms = 500`, `fade_ms = 300`.

**Lagu lokal (analisis di depan):**
1. Worker menganalisis ekor lagu: seek ke `durasi − 120 s` (atau awal bila lebih pendek), decode ke akhir, hitung RMS per jendela 50 ms.
2. Cari jendela **terakhir** di atas ambang → `last_audio_ms`.
3. Bila `durasi − last_audio_ms ≥ min_silence_ms` → `trim_end_ms = last_audio_ms + tail_pad_ms`; selain itu `trim_end_ms = durasi`.
4. Bila seluruh jendela hening, mundurkan jendela analisis bertahap sampai ketemu suara.
5. Hasil disimpan di `tracks.trim_end_ms` dengan kunci (ukuran + mtime); dianalisis ulang bila file berubah.
6. Karena yang dicari adalah suara **terakhir**, lagu dengan *hidden track* setelah hening **tidak** terpotong.

**Lagu stream (deteksi real-time):** karena audio tidak boleh disimpan ke disk, deteksi dilakukan sambil memutar: bila posisi ≥ 50% durasi dan level mixer < ambang selama ≥ `min_silence_ms` berturut-turut, deck dipindah ke lagu berikutnya dengan fade `fade_ms`. Keterbatasan: *hidden track* pada stream bisa terlewat (didokumentasikan; ada toggle).

Opsi P2: analisis ekor stream lewat HTTP range tanpa menulis ke disk.

### 5.7 Pergantian Perangkat Tanpa Jeda

Dekode dan mixer **tidak bergantung pada perangkat** (hanya Sink yang berubah), sehingga pergantian cukup memindahkan konsumen ring buffer.

```
UI        Core         SinkManager            Output Bus        Sink A     Sink B
 | Switch(B) |               |                     |              |          |
 |---------->|  prepare(B)   |                     |              |          |
 |           |-------------->| init IAudioClient(B, shared,       |          |
 |           |               | event-driven), GetMixFormat,       |          |
 |           |               | siapkan resampler bila != 48 kHz   |          |
 |           |               | (A tetap memutar)   |              |          |
 |           |               |-- ready ----------->| mulai dual-write ke A+B  |
 |           |               |                     |------------->|--------->| prefill >= 40 ms
 |           |               | hitung dL = latensi(B) - latensi(A) |          |
 |           |               | tentukan sampel batas S_switch      |          |
 |           |               |-- start B pada S_switch ------------------------>|
 |           |               |                     | A: fade-out 10 ms, drain |
 |           |               |                     | B: fade-in 10 ms         |
 |           |  Event: DeviceChanged(B)            | stop dual-write, tutup A |
 |<----------|               |                     |              |          |
```

Catatan penting:
- Posisi lagu **tidak berubah** karena sumber waktu adalah indeks sampel mixer, bukan perangkat.
- Inisialisasi perangkat baru (puluhan hingga ratusan ms) terjadi **sementara A masih memutar**, jadi tidak ada jeda akibat inisialisasi.
- Latensi antar perangkat berbeda (dikompensasi lewat `GetStreamLatency`). Pada perangkat kabel sisa celah/tumpang-tindih < 30 ms; pada **Bluetooth** latensi aktual bisa lebih besar dari yang dilaporkan sehingga celah/tumpang-tindih kecil mungkin terdengar. Diperlakukan sebagai best-effort dan diukur pada spike S3.
- Perangkat dicabut: `IMMNotificationClient` memberi sinyal → alur yang sama menuju perangkat default Windows.
- Perubahan default device Windows diikuti hanya bila opsi "Ikuti default Windows" aktif.

### 5.8 Volume

Volume adalah **software gain f32** di mixer (dengan smoothing ~10 ms), bukan volume sesi Windows, supaya konsisten antar perangkat dan bisa diingat per Device Profile.

## 6. Subsistem Streaming

### 6.1 Komponen yt-dlp

| Item | Lokasi |
|---|---|
| `yt-dlp.exe` | `%LOCALAPPDATA%\Oplos\bin\yt-dlp.exe` (rilis resmi, executable resmi menyertakan komponen yt-dlp-ejs) |
| Runtime JS (QuickJS-ng) | `%LOCALAPPDATA%\Oplos\bin\` — diberikan ke yt-dlp lewat `--js-runtimes` |
| Cache yt-dlp | Dimatikan (`--no-cache-dir`) |

**Pemanggilan (semua argumen sebagai array, tanpa shell):**
```
yt-dlp --ignore-config --no-cache-dir --no-warnings --no-playlist
       --socket-timeout 10
       --js-runtimes quickjs:<path-runtime>
       -f "bestaudio[acodec=opus]/bestaudio"
       -J -- <URL>
```
- `-J` menghasilkan JSON: `title`, `artist`/`track`/`album` (bila ada), `uploader`, `duration`, `thumbnail`, `extractor`, `id`, `url` (URL langsung format terpilih), `http_headers`.
- Link playlist: `--flat-playlist -J` untuk daftar entri ringan.
- Hanya `http`/`https` yang diterima; `--` memastikan URL tidak ditafsirkan sebagai opsi.

### 6.2 Update Check (setiap aplikasi dibuka)

```
Aplikasi dibuka -> jendela tampil -> [thread worker, non-blocking]:
  1. Jalankan `yt-dlp --version` -> versi lokal (di-cache di memori)
  2. GET releases/latest dari GitHub (conditional request dengan ETag)
  3. Bandingkan tag terbaru vs versi lokal
  4. Jika lebih baru:
       a. Unduh yt-dlp.exe ke yt-dlp.exe.new
       b. Verifikasi SHA-256 dari berkas checksum rilis
       c. Tunggu hingga tidak ada proses yt-dlp aktif (mutex resolver)
       d. Ganti secara atomik (MoveFileEx REPLACE_EXISTING); simpan versi lama sebagai .bak
  5. Jika gagal di langkah apa pun: pakai binary lama, catat log, jangan ganggu pengguna
Pemicu tambahan:
  - Sebelum resolve stream pertama di sesi (menunggu hasil maks. 3 dtk)
  - Setelah kegagalan resolve yang ambigu (force update, maks. 1x per 10 menit)
```
First-run: bila `yt-dlp.exe` atau runtime JS belum ada, unduh dengan indikator progres; lagu lokal tetap bisa dipakai selama itu.

### 6.3 Resolve dan Pemutaran Tanpa Cache

```
URL halaman  --(yt-dlp -J)-->  direct URL + headers + durasi
                                        |
                              HttpRangeSource  (implements Read + Seek)
                                        |
                   buffer RAM terbatas (≤ 2 MB), refill berbasis Range:
                   permintaan potongan ±1 MiB (menghindari throttling per koneksi)
                                        |
                                 Demux + Decode -> Deck
```
- **Tidak ada file sementara.** Buffer hanya di RAM dan dibuang saat lagu selesai.
- **Seek:** menghitung offset via indeks container (Cues/sidx), lalu Range ke offset baru.
- **URL kedaluwarsa / 403 di tengah lagu:** resolve ulang, lanjut dari offset byte yang sama, tidak terdengar oleh pengguna bila buffer mencukupi.
- `http_headers` dari yt-dlp diteruskan pada setiap request.
- URL langsung **tidak pernah disimpan** di DB (hanya URL halaman asli); dianggap valid ±5 jam di memori.
- Thumbnail disimpan **hanya di memori** (LRU kecil), bukan di disk.

### 6.4 Klasifikasi Error dan Perilaku

| Kelas | Contoh | Perilaku |
|---|---|---|
| **Tidak tersedia (permanen)** | video dihapus, privat, diblokir hak cipta, akun dihentikan, terbatas usia tanpa login | Tandai `availability='unavailable'` + alasan, **lewati**, toast ringkas |
| **Sementara** | offline, timeout, HTTP 429/5xx | Jangan menandai; jeda dan tampilkan "Offline/coba lagi" (bila jaringan mati) |
| **Ambigu** | 403, "not available" yang janggal, kegagalan challenge JS | Force update yt-dlp (sesuai batas) → retry **satu kali** → jika tetap gagal baru diklasifikasikan |
| **Alat rusak** | yt-dlp/runtime hilang atau crash | Banner "Streaming bermasalah" + tombol Perbarui; **tidak** menandai lagu |

**Circuit breaker:** 3 kegagalan ambigu/alat berturut-turut → hentikan auto-skip, tampilkan banner. Ini mencegah seluruh playlist tertandai "tidak tersedia" hanya karena yt-dlp ketinggalan.

Alur lagu tidak tersedia:
```
Next track = stream -> resolve
   gagal -> klasifikasi
      permanen -> UPDATE tracks SET availability='unavailable', reason=... 
                  -> Event: TrackSkipped(id, alasan) -> UI: ikon (!) + toast "Dilewati: <judul>"
                  -> langsung coba track berikutnya (batas 10 lompatan berturut-turut)
```

### 6.5 Deteksi Platform

| Host | Chip | `extractor` |
|---|---|---|
| `youtube.com`, `youtu.be` | `YT` | youtube |
| `music.youtube.com` | `YTM` | youtube (music) |
| `soundcloud.com` | `SC` | soundcloud |
| `*.bandcamp.com` | `BC` | bandcamp |
| `open.spotify.com` | — | **ditolak** (DRM) dengan pesan jelas |
| lainnya | `WEB` | dicoba best-effort lewat yt-dlp |

## 7. Library, Metadata, dan Database

### 7.1 Scan

- Pemindai: `walkdir` → untuk file berekstensi didukung, bandingkan `(size, mtime)` dengan DB → baca tag dengan `lofty` hanya bila berubah/baru.
- Untuk ±100 lagu pemindaian awal selesai dalam hitungan detik dan berjalan di worker; hasil dikirim ke UI bertahap.
- Watcher (`notify`) memicu pemindaian ulang inkremental file yang berubah (P1).
- Cover art: dibaca on-demand untuk lagu yang sedang tampil/diputar, di-downscale ≤ 256 px, disimpan di LRU memori kecil (maks ±20 item).

### 7.2 Skema SQLite

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous  = NORMAL;
PRAGMA foreign_keys = ON;

CREATE TABLE library_folders (
  path TEXT PRIMARY KEY
);

CREATE TABLE tracks (
  id              INTEGER PRIMARY KEY,
  kind            TEXT NOT NULL CHECK (kind IN ('local','stream')),

  -- lokal
  path            TEXT UNIQUE,
  file_size       INTEGER,
  file_mtime      INTEGER,

  -- stream (URL halaman asli, BUKAN direct URL)
  source_url      TEXT UNIQUE,
  extractor       TEXT,                 -- youtube, soundcloud, bandcamp, ...
  remote_id       TEXT,
  thumb_url       TEXT,

  -- metadata
  title           TEXT NOT NULL,
  artist          TEXT,
  album           TEXT,
  album_artist    TEXT,
  track_no        INTEGER,
  disc_no         INTEGER,
  year            INTEGER,
  genre           TEXT,
  duration_ms     INTEGER,

  -- info teknis (lokal)
  format          TEXT,
  sample_rate     INTEGER,
  channels        INTEGER,
  bit_depth       INTEGER,
  bitrate_kbps    INTEGER,

  -- ketersediaan (stream)
  availability    TEXT NOT NULL DEFAULT 'ok'
                  CHECK (availability IN ('ok','unavailable','unknown')),
  unavailable_reason TEXT,
  last_checked_at INTEGER,

  -- trim silence (lokal)
  trim_end_ms     INTEGER,              -- NULL = belum dianalisis
  trim_key        TEXT,                 -- "size:mtime" saat dianalisis

  added_at        INTEGER NOT NULL,
  play_count      INTEGER NOT NULL DEFAULT 0,
  last_played_at  INTEGER,

  CHECK ((kind='local'  AND path IS NOT NULL) OR
         (kind='stream' AND source_url IS NOT NULL))
);
CREATE INDEX idx_tracks_kind   ON tracks(kind);
CREATE INDEX idx_tracks_artist ON tracks(artist);
CREATE INDEX idx_tracks_album  ON tracks(album, disc_no, track_no);

CREATE TABLE playlists (
  id         INTEGER PRIMARY KEY,
  name       TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE playlist_items (
  playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
  position    INTEGER NOT NULL,
  track_id    INTEGER NOT NULL REFERENCES tracks(id)    ON DELETE CASCADE,
  PRIMARY KEY (playlist_id, position)
);

-- Hanya untuk lirik hasil fetch/manual. Lirik sidecar/tertanam dibaca langsung dari file.
CREATE TABLE lyrics (
  track_id     INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
  kind         TEXT CHECK (kind IN ('synced','plain')),
  source       TEXT CHECK (source IN ('lrclib','manual')),
  content      TEXT,                    -- NULL bila not_found
  offset_ms    INTEGER NOT NULL DEFAULT 0,
  fetched_at   INTEGER,
  not_found_at INTEGER                  -- negative cache; coba lagi setelah 30 hari
);

CREATE TABLE eq_presets (
  id       INTEGER PRIMARY KEY,
  name     TEXT NOT NULL UNIQUE,
  gains    TEXT NOT NULL,               -- JSON: 10 angka dB
  preamp   REAL NOT NULL DEFAULT 0,
  builtin  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE device_profiles (
  endpoint_id   TEXT PRIMARY KEY,       -- ID endpoint WASAPI
  friendly_name TEXT,
  eq_preset_id  INTEGER REFERENCES eq_presets(id) ON DELETE SET NULL,
  volume        REAL,                   -- 0.0 - 1.0
  auto_switch   INTEGER NOT NULL DEFAULT 0,
  priority      INTEGER NOT NULL DEFAULT 0,
  last_seen_at  INTEGER
);

CREATE TABLE session (
  key   TEXT PRIMARY KEY,               -- queue, position_ms, current_track, ...
  value TEXT
);
```

## 8. Lirik

### 8.1 Sumber dan Urutan
1. **Sidecar** `NamaFile.lrc` (nama sama, folder sama; cocokkan tanpa peduli huruf besar/kecil).
2. **Tag tertanam:** USLT/SYLT (ID3), `LYRICS`/`UNSYNCEDLYRICS` (Vorbis), `©lyr` (MP4).
3. **DB:** hasil fetch/manual.
4. **LRCLIB** (online, dapat dimatikan).

### 8.2 Parser LRC
- Mendukung `[mm:ss.xx]`, `[mm:ss.xxx]`, banyak timestamp per baris, tag `[offset:±ms]`, `[ar:]`, `[ti:]`, `[al:]`, `[length:]`; baris kosong sebagai jeda instrumental; kata-demi-kata `<mm:ss.xx>` diabaikan di v1 (dibaca sebagai teks biasa tanpa tag).
- Output: `Vec<LyricLine { t_ms: i64, text: String }>` terurut.
- Encoding: UTF-8, dengan fallback UTF-16 (BOM) dan Windows-1252.

### 8.3 Sinkronisasi dan Sorotan
- Indeks baris aktif dicari dengan **binary search** pada `posisi + offset_global + offset_lagu`.
- UI hanya diperbarui **saat baris aktif berubah** (bukan setiap frame), dan hanya jika panel lirik terlihat. Animasi gulir hanya berjalan selama transisi.
- Klik baris → `Seek(t_ms)` (P1).

### 8.4 Pengambilan Otomatis (LRCLIB)
```
Lagu mulai diputar & tidak ada lirik lokal & fetch aktif & bukan negative-cache aktif:
  1. GET /api/get?track_name=&artist_name=&album_name=&duration=(detik)
       -> 200: pakai syncedLyrics (jika ada), kalau tidak plainLyrics
  2. 404 -> GET /api/search?track_name=&artist_name=
       -> pilih kandidat dengan selisih durasi <= 3 dtk dan kecocokan judul/artis terbaik
  3. Simpan ke tabel lyrics; bila tidak ada, catat not_found_at
```
- Kirim header `User-Agent: Oplos/<versi>` (LRCLIB meminta identifikasi klien).
- **Lagu stream:** gunakan field `track`/`artist` dari yt-dlp bila ada (mis. YouTube Music); jika tidak, bersihkan judul: buang `(Official Video)`, `[MV]`, `(Lyric Video)`, `- Topic`, dan pecah pola `Artis - Judul`. Durasi dari metadata dipakai untuk pencocokan.
- Privasi: hanya judul, artis, album, durasi yang dikirim; ada toggle di Pengaturan.

## 9. Playlist dan M3U

- Playlist menyimpan `track_id` (lokal maupun stream) → mudah dicampur.
- **Export M3U8:** `#EXTM3U`, `#EXTINF:<detik>,<Artis> - <Judul>`; lokal sebagai **path relatif** terhadap file playlist bila mungkin, stream sebagai **URL halaman asli**.
- **Import M3U8:** baris path → cocokkan/tambah ke library; baris `http(s)://` → buat track stream dengan metadata di-resolve malas (lazy) lewat yt-dlp.
- Lagu stream yang tidak tersedia di playlist tetap tampil dengan penanda dan dilewati saat pemutaran (lihat §6.4).

## 10. Desain UI

### 10.1 Layout Jendela Utama
Ukuran awal 1000×640, minimum 720×480.

```
+----------------------------------------------------------------------------------------------+
| OPLOS  [ Cari lagu...        ]  [ Tempel link (Ctrl+V) ]            Output: [ Speaker Realtek v ]|
+--------------+---------------------------------------------------------+---------------------+
| PERPUSTAKAAN | #  Judul / Artis                Album        Sumber  Dur | SEDANG DIPUTAR      |
|  Semua  (103)| 1  Judul Lagu A                 Album X      FLAC   3:42 |  +---------------+  |
|  Lokal   (98)|    Artis A                                               |  |               |  |
|  Stream   (5)| 2  Judul Lagu B                 -            [YT]   4:01 |  |  cover art    |  |
|              |    Channel B                                             |  |               |  |
| PLAYLIST     | 3  Judul Lagu C   (!) Tidak tersedia        [YT]   --:-- |  +---------------+  |
|  Santai      |    Channel C      (video dihapus)                        |  Judul Lagu A       |
|  Kerja       | 4  Judul Lagu D                 Album Y      MP3    3:15 |  Artis A - Album X  |
|  + Baru      | ...                                                      |  [Lirik][Antrean]   |
|              |                                                          |                     |
+--------------+---------------------------------------------------------+---------------------+
| [cov] Judul Lagu A         |<   [ > ]   >|    0:42 ====o---------- 3:42    Vol --o-  [EQ][XF]|
|       Artis A              shuffle  repeat                                                    |
+----------------------------------------------------------------------------------------------+
```

- **Bar atas:** pencarian, input link, dan **pemilih output audio** di kanan atas (selalu terlihat).
- **Sidebar kiri:** Perpustakaan (Semua/Lokal/Stream) dan daftar Playlist.
- **Tengah:** daftar lagu virtual (hanya baris terlihat yang di-render).
- **Panel kanan (dapat disembunyikan):** Sedang Diputar / Lirik / Antrean.
- **Bar pemutar bawah:** kontrol, seek, volume, tombol EQ, indikator crossfade.

### 10.2 Penanda Sumber Lagu

| Jenis | Tampilan di kolom "Sumber" |
|---|---|
| Lokal | Chip abu-abu halus berisi format: `FLAC`, `MP3`, `M4A`, `OPUS`, ... |
| Stream | Chip berwarna aksen berisi platform: `YT`, `YTM`, `SC`, `BC`, `WEB` |
| Tidak tersedia | Baris diredupkan + ikon `(!)` + alasan singkat di bawah judul; chip tetap tampil |

### 10.3 Pemilih Output Audio (popup)

```
Output: [ Speaker Realtek v ]
          +-----------------------------------------+
          |  Output Audio                           |
          |  ( ) Ikuti default Windows              |
          |  (o) Speaker (Realtek Audio)     aktif  |
          |  ( ) Headphone (WH-1000XM5)             |
          |  ( ) HDMI (Monitor)                     |
          |  ---------------------------------------|
          |  [x] Ingat EQ & volume per perangkat    |
          |  [ ] Auto-switch saat tersambung        |
          +-----------------------------------------+
```
- Klik tombol → popup → klik perangkat: **maksimal 2 klik**, `Ctrl+D` membuka popup, panah + Enter memilih.
- Ikon mengikuti *form factor* endpoint (speaker/headphone/HDMI). Daftar ter-update otomatis saat perangkat dicolok/dicabut.
- Saat perpindahan, tombol menampilkan indikator singkat "Beralih..." (≤ ~300 ms), pemutaran tidak berhenti.

### 10.4 Panel Lirik

```
+-------------------------------+
|  LIRIK                  [+/-] |
|                               |
|   baris sebelumnya (redup)    |
|   baris sebelumnya (redup)    |
|  >> BARIS AKTIF (tersorot) << |
|   baris berikutnya            |
|   baris berikutnya            |
|                               |
|  Sumber: LRCLIB · tersinkron  |
+-------------------------------+
```
- Baris aktif: ukuran/kontras lebih besar, otomatis di tengah; gulir halus hanya saat berpindah baris.
- Lirik tanpa timestamp: tampil statis, tanpa sorotan, bisa di-scroll.
- Status: "Mencari lirik...", "Lirik tidak ditemukan", "Offline".

### 10.5 Dialog dan Komponen Lain
- **Tambah link:** field di bar atas; indikator "Mengambil info..." lalu baris muncul. Link playlist menampilkan dialog "Tambahkan N lagu?".
- **Smart Paste:** toast "Link terdeteksi di clipboard — [Tambah]".
- **EQ:** popup berisi 10 slider vertikal + preamp + dropdown preset + toggle bypass.
- **Pengaturan:** folder library, crossfade, ambang trim silence, perangkat & profil, lirik (online on/off, simpan `.lrc`), yt-dlp (versi, tombol "Perbarui sekarang", status runtime JS), tema.
- **Toast:** satu baris, hilang otomatis; kejadian beruntun digabung ("3 lagu dilewati").

### 10.6 Pintasan Keyboard

| Pintasan | Aksi |
|---|---|
| `Space` | Play/Pause |
| `Ctrl+←` / `Ctrl+→` | Sebelumnya / Berikutnya |
| `←` / `→` | Mundur / Maju 5 dtk |
| `Ctrl+↑` / `Ctrl+↓` | Volume +/− |
| `M` | Mute |
| `Ctrl+D` | Buka pemilih output |
| `Ctrl+L` | Tampilkan/sembunyikan lirik |
| `Ctrl+E` | Buka equalizer |
| `Ctrl+F` | Fokus ke pencarian |
| `Ctrl+V` | Smart Paste (jika clipboard berisi link) |
| Media keys | Play/Pause, Next, Prev (via SMTC/hotkey) |

### 10.7 Visual
- Font sistem (**Segoe UI Variable**), tanpa font tersemat.
- Ikon digambar sebagai **Path vektor Slint** (bukan SVG/font ikon) untuk menekan ukuran dan RAM.
- Token tema (warna latar, permukaan, teks, aksen, chip lokal, chip stream, peringatan) di satu file `theme.slint`; tema gelap default, terang opsional.
- Tidak ada animasi berkelanjutan; transisi singkat (≤ 150 ms) hanya saat interaksi.

## 11. Komunikasi Antar-Komponen

### Command (UI → Core)
```rust
enum Command {
    Play(TrackId), TogglePause, Next, Prev, Seek(Duration),
    SetVolume(f32), SetDevice(DeviceSel),            // Default | Endpoint(String)
    AddToQueue(Vec<TrackId>), PlayNext(Vec<TrackId>), ReorderQueue { from: usize, to: usize },
    AddLink(String), RecheckTrack(TrackId),
    SetEq(EqState), SetCrossfade(Duration),
    PlaylistOp(PlaylistOp), ScanLibrary, UpdateYtDlp,
}
```

### Event (Core → UI)
```rust
enum Event {
    PositionChanged(Duration),            // ±4 Hz saat memutar & jendela terlihat
    TrackChanged(TrackInfo), StateChanged(PlayState),
    DevicesChanged(Vec<DeviceInfo>), DeviceSwitched(DeviceInfo),
    LibraryUpdated(Delta), PlaylistUpdated(PlaylistId),
    StreamResolving(TrackId), TrackSkipped { id: TrackId, reason: String },
    LyricsReady(TrackId, Lyrics), LyricsActiveLine(usize),
    YtDlpStatus(YtDlpStatus),             // Memeriksa / MemperbaruI / Terbaru / Gagal
    Toast(ToastKind, String), Error(AppError),
}
```
Event ke UI memakai `slint::invoke_from_event_loop`; pembaruan posisi dihentikan saat jendela tersembunyi/minimize.

## 12. Konfigurasi

`%APPDATA%\Oplos\config.toml`:
```toml
[audio]
device = "default"            # "default" atau ID endpoint
crossfade_ms = 3000
volume = 0.8

[silence_trim]
enabled = true
threshold_db = -50
min_silence_ms = 4000
tail_pad_ms = 500
fade_ms = 300

[eq]
enabled = true
preset = "Flat"

[lyrics]
auto_fetch = true
save_sidecar = false

[stream]
check_update_on_launch = true
js_runtime = "quickjs"

[ui]
theme = "system"
language = "id"
```

## 13. Rekayasa Performa

### 13.1 Profil Build
```toml
[profile.release]
opt-level     = "s"        # ukuran kecil untuk UI dan kode umum
lto           = "fat"
codegen-units = 1
panic         = "abort"
strip         = true

# Kode panas dioptimasi untuk kecepatan:
[profile.release.package.oplos-audio]
opt-level = 3
[profile.release.package.rubato]
opt-level = 3
# + crate symphonia-* yang dipakai
```
- `-C target-feature=+crt-static` → tanpa VC++ Redistributable.
- `panic = "abort"`: panic di thread audio mengakhiri proses; pasang panic hook yang menulis log sebelum keluar.
- CI menjalankan `cargo bloat` dan `cargo tree -d` (cek duplikasi dependensi) dan **gagal bila `Oplos.exe` melewati 10 MB**.

### 13.2 Anggaran Memori dan CPU
- **Daftar lagu virtual:** hanya baris terlihat yang ada di UI; 100 lagu hampir tanpa biaya, tetap aman untuk 10.000.
- **Cover art:** LRU kecil, ≤ 256 px.
- **Tanpa timer saat idle:** timer posisi aktif hanya saat memutar dan jendela terlihat; pause/minimize → 0 wakeup UI.
- **Thread audio:** tanpa alokasi (semua buffer dialokasikan di awal), tanpa lock; komunikasi hanya lewat ring buffer dan nilai atomik.
- **Worker pool kecil (2 thread)** dan dimatikan saat tidak ada pekerjaan.
- **Startup:** tampilkan jendela dulu dari cache DB (daftar lagu langsung), pindai folder, cek yt-dlp, dan ambil lirik sesudahnya di latar belakang.

### 13.3 Rencana Pengukuran
| Metrik | Cara |
|---|---|
| RAM | *Private Working Set* (Task Manager/`Get-Process`), diambil idle, memutar lokal, memutar stream |
| CPU | Windows Performance Monitor / Process Explorer selama 10 menit pemutaran |
| Startup | Stempel waktu: proses mulai → frame pertama interaktif |
| Celah ganti perangkat | Putar sinus 1 kHz, rekam loopback, hitung dropout/diskontinuitas fase saat berganti perangkat berulang kali |
| Soak | 8 jam, ganti lagu + ganti perangkat berkala, catat pertumbuhan RAM dan underrun |

## 14. Penanganan Error dan Logging

- Semua error melewati satu tipe `AppError` yang diklasifikasikan: *dapat dipulihkan* (toast), *perlu tindakan* (banner), *fatal* (dialog + log).
- File korup/tidak terbaca: lewati, tandai di library, lanjut ke lagu berikutnya.
- Underrun audio: dicatat (counter atomik), bukan di thread audio; ditulis ke log oleh thread lain.
- Log di `%LOCALAPPDATA%\Oplos\logs\`, rotasi (mis. 3 × 512 KB), default level `warn`.
- Tidak ada telemetri.

## 15. Keamanan

- Tidak ada eksekusi shell; argumen proses selalu array; URL divalidasi skema (`http/https`) dan dilewatkan setelah `--`.
- `--ignore-config` agar konfigurasi yt-dlp pengguna tidak mengubah perilaku.
- Binary hasil unduhan: verifikasi SHA-256 dan HTTPS; berkas lama disimpan sebagai `.bak` untuk rollback.
- Input dari JSON yt-dlp dan LRCLIB diperlakukan sebagai data tidak tepercaya (batas ukuran, tanpa eksekusi).
- Path `.lrc` dan M3U dinormalisasi untuk mencegah path traversal saat import.

## 16. Strategi Pengujian

| Jenis | Cakupan |
|---|---|
| Unit | Parser LRC (variasi format), detektor silence (sinyal sintetis), koefisien EQ vs referensi, kurva crossfade (jumlah daya konstan), M3U round-trip, klasifikasi error yt-dlp (fixture output nyata), pembersih judul stream |
| Integrasi | Korpus kecil per format (MP3 VBR/CBR, FLAC 16/24-bit, AAC, ALAC, Vorbis, Opus, WAV, AIFF) → decode benar, durasi benar, gapless benar |
| Audio | Uji objektif: sinus + loopback untuk klik/dropout saat seek, ganti lagu, ganti perangkat, ubah EQ |
| Stream | Mock HTTP server mendukung Range, 403 kedaluwarsa, throttle, putus-nyambung |
| Manual | Uji dengar (EQ, crossfade), perangkat nyata: speaker, headphone kabel, Bluetooth, HDMI |
| Soak | 8 jam (lihat §13.3) |

## 17. Build, Rilis, dan Rencana Teknis

### 17.1 Distribusi
- **Portable:** `Oplos.exe` + folder data otomatis dibuat di `%LOCALAPPDATA%\Oplos`.
- **Installer per-user** (opsional): tanpa hak admin; mendaftarkan ikon/asosiasi file audio (opsional).
- yt-dlp dan runtime JS diunduh saat first-run (tidak dibundel di `Oplos.exe`).

### 17.2 Spike Fase 0 (wajib sebelum implementasi penuh)

| Spike | Pertanyaan | Hasil yang dibutuhkan |
|---|---|---|
| **S1 — UI & RAM** | Slint software renderer vs OpenGL: berapa RAM jendela kosong dan dengan 100 baris + cover? | Angka *Private Working Set*; keputusan renderer |
| **S2 — Stream decode** | Bisakah symphonia + libopus membaca **WebM/Opus** dan **M4A DASH** dari YouTube, termasuk **seek** lewat HTTP Range? HE-AAC lokal? | Ya/tidak per container; bila tidak: pakai demuxer Matroska terpisah |
| **S3 — WASAPI & handoff** | Berapa celah saat berganti perangkat (kabel, Bluetooth)? Seberapa akurat kompensasi latensi? | Angka celah; parameter crossfade handoff |
| **S4 — yt-dlp + runtime JS** | Waktu resolve dengan QuickJS-ng vs Deno; ukuran runtime; keandalan tantangan JS YouTube | Waktu resolve (detik); keputusan runtime default |

### 17.3 Urutan Implementasi
1. **F1:** `oplos-audio` (satu deck dulu, namun struktur mixer sudah 2-deck) → sink WASAPI → `oplos-library` (scan + tag + DB) → UI utama + pemilih perangkat → antrean dan playlist dasar.
2. **F2:** `oplos-stream` (manager yt-dlp + update, resolver, HttpRangeSource, penanganan error) → `oplos-lyrics`.
3. **F3:** crossfade + gapless → EQ + limiter → trim silence → Device Profiles.
4. **F4:** SMTC/media keys, tray, M3U, Smart Paste, tema terang, installer, soak test, tuning ukuran/RAM.

### 17.4 Keputusan yang Bisa Berubah Setelah Spike
- Renderer Slint (software vs OpenGL) dan kemungkinan Win32 native untuk bagian tertentu.
- Dekoder Opus dan demuxer WebM (symphonia vs crate terpisah).
- Runtime JS default (QuickJS-ng vs Deno opsional).
- Internal sample rate tetap 48 kHz vs mengikuti perangkat.

---

## 18. Desain Sistem UI Terimplementasi (*Pocket Libretto & Conductor Score*)

Bagian ini mendokumentasikan sistem visual dan komponen UI final yang diimplementasikan di [`crates/oplos-app/ui/`](crates/oplos-app/ui/main.slint) menggunakan Slint `1.19.1` (`renderer-software`) berdasarkan arah desain `/impeccable` & `/hallmark` (dan sidecar token [`.impeccable/design.json`](.impeccable/design.json)).

### 18.1 Creative North Star & Karakter Visual
- **Creative North Star:** *"Pocket Libretto & Conductor Score"* (`seed:763087196edbe41b`).
- **Filosofi:** Menolak klon pemutar musik abu-abu generik maupun bezel hi-fi skeuomorfik; menghadirkan *conductor's score-folio workbench* yang tenang dengan tata letak 3 pita padat, routing WASAPI yang selalu terjangkau di kanan atas, dan panel lirik (*Libretto*) terpusat di sisi kanan.
- **Disiplin Software Renderer:** Tanpa *drop shadow* blur, tanpa glassmorphism, dan tanpa animasi idle berkelanjutan demi menjaga penggunaan CPU idle (~0%) serta overhead RAM minimal. Kedalaman dibentuk lewat tingkatan tonal permukaan (`bg-ground` → `bg-rail` → `bg-surface` → `bg-elevated`) dan garis tipis `1px` (`rule`, `rule-strong`).

### 18.2 Token Warna (`crates/oplos-app/ui/theme.slint`)
Mendukung tema gelap default (**Night Pit**) dan tema terang opsional (**Concert Paper**) lewat `Theme.is-dark`:

| Token | Night Pit (Gelap) | Concert Paper (Terang) | Peran |
| --- | --- | --- | --- |
| `bg-ground` | `#13161f` | `#f5f2eb` | Kanvas utama aplikasi & area ledger lagu |
| `bg-rail` | `#161a24` | `#ece7dc` | Top bar, left rail perpustakaan, transport bar |
| `bg-surface` | `#1b202d` | `#fbf9f4` | Kartu panel kanan, tombol pil perangkat, dialog overlay |
| `bg-elevated` | `#232838` | `#e4decb` | Permukaan aktif, item terpilih, chip lokal |
| `bg-hover` | `#1f2434` | `#e9e3d5` | State hover interaktif |
| `ink` / `ink-secondary` / `ink-muted` | `#f2efe8` / `#c7cbd8` / `#949cb0` | `#1b1d24` / `#3c414f` / `#596073` | Hierarki teks dengan kontras >= 4.5:1 |
| `rule` / `rule-strong` | `#262b3b` / `#363e54` | `#d8d1c2` / `#bfb6a4` | Garis pemisah tipis `1px` |
| `accent` / `accent-hover` (**Amber Baton**) | `#e0a43b` / `#ebb450` | `#b87612` / `#cc8619` | Tombol Play utama, fokus tab/baris aktif, toggle EQ |
| `live` (**Live WASAPI Jade**) | `#3fb984` | `#1d8558` | Khusus status kunci hardware WASAPI & titik indikator aktif |
| `danger` (**Vermilion**) | `#e05a5a` | `#c23b3b` | Penanda lagu stream tidak tersedia (`!`), toast error |

**Source Chips (`48x22px`, datar, radius `4px`):**
- Lokal: `chip-local-bg` / `chip-local-ink` (`FLAC`, `MP3`, `M4A`, `OPUS`, `WAV`, dsb.)
- YouTube (`YT`): `#382613` / `#f2b655` (terang `#f7e4c7` / `#8c5308`)
- YouTube Music (`YTM`): `#341e27` / `#f08298` (terang `#f7dbe3` / `#992944`)
- SoundCloud (`SC`): `#332116` / `#ef9659` (terang `#f7e0cf` / `#9b4813`)
- Bandcamp (`BC`): `#172c36` / `#6cc4e8` (terang `#d6ecf5` / `#146385`)
- Web umum (`WEB`): `#222a38` / `#9db4e2` (terang `#dfe5f2` / `#2e4a80`)

### 18.3 Tipografi, Skala Spasial & Bentuk
- **Font UI:** `Segoe UI Variable` / sistem default Windows (tanpa font tersemat di binary).
- **Skala Teks (`theme.slint`):** `text-xs` (`11px`), `text-sm` (`12px`), `text-base` (`14px`), `text-md` (`16px`), `text-lg` (`20px`), `text-xl` (`24px`).
- **Spasi (`theme.slint`):** `space-2xs` (`4px`), `space-xs` (`8px`), `space-sm` (`12px`), `space-md` (`16px`), `space-lg` (`24px`).
- **Radius:** `radius-sm` (`4px` untuk chip & tombol kompak), `radius-md` (`6px` untuk input, row toggle, preset EQ), `radius-lg` (`10px` untuk dialog overlay), `radius-pill` (`999px` untuk baton Play/Pause & Output Device Pill).

### 18.4 Tata Letak & Komponen Aktual (`crates/oplos-app/ui/`)
1. **Top Conductor Bar (`56px`):** `OplosLogoMark`, pencarian instan (`Ctrl+F`), input paste link stream (`+ Tambah Link`), dan **Output Device Pill** di kanan atas (`Ctrl+D`) untuk berpindah perangkat WASAPI <= 2 klik.
2. **Workspace 3 Kolom (jendela default `1000x640`, minimum `720x480`):**
   - **Rail Kiri (`216px`):** Filter cakupan (`Semua`, `Lokal`, `Stream`, `Tersedia`), daftar Playlist, dan aksi impor/ekspor `.m3u8`.
   - **Track Ledger Tengah (fluid):** `ListView` virtualized dengan chip sumber, kolom artis/album, durasi, dan penanda non-destruktif `!` + aksi cek ulang untuk stream bermasalah.
   - **Panel Kanan (`320px`, toggle `Ctrl+L`):** Tab `Libretto` (lirik sinkron terpusat + koreksi `-100ms`/`+100ms`), `Antrean` (reorder & hapus), dan `Info Teknis` (format, sample rate, RAM/buffer).
3. **Transport Bar Bawah (`76px`):** Ringkasan lagu aktif, tombol kontrol (Play/Pause baton `38px`, Prev/Next, Shuffle, Repeat), seek bar, slider Volume + Mute, pemicu overlay `EQ` (`Ctrl+E`), `Sleep Timer` + fade-out, serta `MiniWindow` (`380x152`, always-on-top dengan lirik aktif).
4. **Komponen Overlay (`components/overlays.slint`) & Ikon (`icons.slint`):** `OutputDeviceOverlay` (termasuk profil EQ & volume per perangkat + auto-switch), `EqualizerOverlay` (10-band 31 Hz–16 kHz + preset + auto-preamp), `SettingsOverlay` (folder, crossfade, silence trim, lirik online, updater `yt-dlp`, toggle tema), `SleepTimerOverlay`, dan `PlaylistConfirmOverlay`.

### 18.5 Aturan Penjaga UI (UI Guardrails)
- **The Baton & Jade Rule:** Gunakan Amber Baton hanya untuk fokus transport/seleksi aktif dan Live Jade khusus untuk indikator perangkat audio aktif.
- **The Hairline Depth Rule:** Jangan menambahkan efek shadow blur pada widget Slint `renderer-software`.
- **Anti-Destructive Streams:** Lagu stream yang kedaluwarsa/offline tetap dipertahankan di playlist dengan ikon peringatan `!` agar susunan playlist pengguna tidak rusak.
