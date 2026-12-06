# Oplos — Product Requirements Document (PRD)

| | |
|---|---|
| **Produk** | Oplos — music player native Windows (lokal + stream) |
| **Versi dokumen** | 0.1 (Draft) |
| **Tanggal** | 2 Desember 2026 |
| **Pemilik** | Pengembang tunggal (pemakaian pribadi) |
| **Dokumen terkait** | [`DESIGN.md`](./DESIGN.md) — arsitektur, skema data, UI, dan rencana teknis |

---

## 1. Ringkasan

**Oplos** adalah music player native Windows yang ditulis dengan **Rust**, dirancang **sangat ringan dan sangat optimal**. Aplikasi ini memutar file musik lokal dan juga bisa me-*stream* lagu dari YouTube serta platform lain yang didukung **yt-dlp**, lalu menggabungkan keduanya dalam satu library dan playlist yang sama.

Pembeda utama dari player lain:

1. **Pemilih output audio di layar utama**, bisa ganti perangkat dengan cepat, dan musik **lanjut tanpa jeda** saat perangkat diganti.
2. **Library campuran** lokal + stream, dibedakan dengan chip kecil di setiap baris lagu.
3. **Lirik tersinkron** yang menyorot baris aktif, dengan pengambilan lirik otomatis bila belum ada.
4. **Auto-trim silence** di akhir lagu, **crossfade**, dan **equalizer**.
5. **Streaming murni tanpa cache audio ke disk.**

## 2. Tujuan dan Non-Tujuan

### Tujuan
- Pemakaian harian yang **stabil dan bersuara bagus**, tanpa glitch saat pindah lagu atau pindah perangkat.
- Konsumsi RAM, CPU, dan disk **jauh di bawah** player berbasis Electron atau browser.
- Satu tempat untuk lagu lokal dan lagu stream, dengan perilaku yang konsisten.

### Non-Tujuan (v1)
- Bukan layanan streaming dan bukan pengunduh musik. Tidak ada fitur download atau simpan lagu stream.
- Tidak mendukung Spotify sebagai sumber audio (DRM). Hanya file lokal beserta `.lrc` yang dikenali.
- Tidak ada akun, sinkronisasi cloud, atau fitur sosial.
- Tidak mendukung macOS/Linux dan tidak ada distribusi publik (pemakaian pribadi).
- Tidak ada WASAPI exclusive / bit-perfect (dipertimbangkan ulang di masa depan).

## 3. Pengguna dan Skenario

**Pengguna:** satu orang (pemilik), library sekitar **±100 lagu lokal** dan terus bertambah, ditambah link stream.

| # | Skenario |
|---|---|
| S1 | Membuka Oplos, langsung memutar lagu terakhir, dan mengganti output dari speaker ke headphone dengan 2 klik tanpa musik terputus. |
| S2 | Menempel link YouTube, lagu masuk ke library dengan chip `YT`, lalu dimasukkan ke playlist bersama lagu lokal. |
| S3 | Memutar lagu lokal hasil unduhan dari Spotify yang punya `.lrc`, lalu lirik tampil dan baris aktif tersorot. |
| S4 | Lagu A selesai dengan silence 20 detik; Oplos langsung pindah ke lagu berikutnya dengan crossfade halus. |
| S5 | Satu video di playlist sudah dihapus pemiliknya; Oplos melewatinya, menandainya, dan memberi tahu singkat. |

## 4. Target Performa (Terukur)

Semua angka adalah **target** yang diverifikasi lewat spike dan benchmark (lihat DESIGN §14). Pengukuran memakai **Private Working Set** di Windows 11 x64, library 100 lagu.

| Metrik | Target |
|---|---|
| RAM idle (jendela terbuka, tidak memutar) | **< 30 MB** |
| RAM saat memutar lokal (EQ + crossfade aktif) | **< 40 MB** |
| RAM saat memutar stream | **< 55 MB** |
| Ukuran `Oplos.exe` | **< 10 MB** (tanpa yt-dlp dan runtime JS) |
| Waktu startup sampai jendela interaktif | **< 300 ms** (warm), **< 600 ms** (cold) |
| CPU saat memutar (FLAC/MP3 + EQ) | **< 2%** satu core; **~0%** saat pause atau minimize |
| Waktu sampai suara keluar, lagu lokal | **< 150 ms** |
| Waktu sampai suara keluar, lagu stream | **< 3 detik** (dengan pre-resolve lagu berikutnya: hampir instan) |
| Celah audio saat ganti perangkat (kabel) | **< 30 ms, tanpa klik atau pop** |
| Soak test 8 jam memutar | Pertumbuhan RAM **< 5 MB**, **0 underrun** |
| Disk | Tanpa cache audio; hanya DB, config, log kecil, dan binary pendukung |

> Binary pendukung (`yt-dlp.exe` ± 18 MB dan runtime JS kecil) diunduh saat first-run ke folder data, tidak termasuk ukuran `Oplos.exe`.

## 5. Kebutuhan Fungsional

Prioritas: **P0** wajib v1 · **P1** sebaiknya v1 · **P2** setelah v1.

### 5.1 Pemutaran inti

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-P1 | Play, pause, stop, next, previous, seek | P0 |
| FR-P2 | Volume dan mute (software gain f32, bergerak halus tanpa klik) | P0 |
| FR-P3 | Antrean: putar berikutnya, tambah ke antrean, ubah urutan, kosongkan | P0 |
| FR-P4 | Shuffle dan repeat (off / semua / satu lagu) | P0 |
| FR-P5 | Gapless playback untuk lagu lokal (crossfade = 0 berarti gapless); stream best-effort | P0 |
| FR-P6 | Memulihkan sesi terakhir (antrean, lagu, posisi) | P1 |
| FR-P7 | Media keys dan integrasi System Media Transport Controls (SMTC) | P1 |
| FR-P8 | Dukungan format audio (lihat §5.9) | P0 |

### 5.2 Output audio (fitur kunci)

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-D1 | **Pemilih output di jendela utama** (bar atas): menampilkan perangkat aktif, daftar semua perangkat render yang aktif, ganti dengan satu pilihan | P0 |
| FR-D2 | **Ganti perangkat saat memutar tanpa jeda yang terdengar**; musik lanjut dari posisi yang sama | P0 |
| FR-D3 | Jika perangkat aktif dicabut, otomatis lanjut ke perangkat default Windows dan beri notifikasi | P0 |
| FR-D4 | Opsi "Ikuti default Windows" | P0 |
| FR-D5 | Daftar perangkat ter-update otomatis saat perangkat dicolok atau dicabut | P0 |
| FR-D6 | **Device Profile**: ingat EQ dan volume per perangkat, serta opsi auto-switch saat perangkat tersambung (lihat §6) | P1 |
| FR-D7 | Hotkey global untuk berpindah antar perangkat | P2 |

Mode output: **WASAPI shared** (event-driven), stabil dan tetap bisa berbagi suara dengan aplikasi lain.

### 5.3 Library dan metadata

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-L1 | Tambah satu atau lebih folder musik dan scan rekursif | P0 |
| FR-L2 | Baca tag: judul, artis, album, album artist, tahun, nomor track/disc, genre, cover art, durasi | P0 |
| FR-L3 | Fallback jika tag kosong: parse nama file (`Artis - Judul`) | P0 |
| FR-L4 | Scan inkremental (mtime + ukuran) saat startup dan file watcher | P1 |
| FR-L5 | Pencarian instan, urut, dan filter (Semua / Lokal / Stream) | P0 |
| FR-L6 | Panel detail teknis: format, bitrate, sample rate, bit depth, ukuran file | P1 |

### 5.4 Streaming

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-S1 | Input link (satu lagu) di bar atas; lagu masuk ke library | P0 |
| FR-S2 | Deteksi platform otomatis; baris lagu memiliki **chip** (`YT`, `YTM`, `SC`, `BC`, `WEB`) | P0 |
| FR-S3 | **Tanpa cache audio ke disk.** Audio hanya di buffer RAM yang dibatasi ukurannya | P0 |
| FR-S4 | Pengambilan audio memakai **yt-dlp**; metadata (judul, artis, durasi, thumbnail) dari sumber | P0 |
| FR-S5 | **Pengecekan update yt-dlp setiap aplikasi dibuka** (non-blocking), sebelum penggunaan stream pertama di sesi itu, dan setelah kegagalan resolve; verifikasi checksum sebelum mengganti binary | P0 |
| FR-S6 | **Lagu tidak tersedia:** otomatis dilewati, ditandai di daftar (ikon + alasan), dan toast singkat | P0 |
| FR-S7 | Seek pada lagu stream | P0 |
| FR-S8 | Import link playlist (YouTube dsb.) dengan konfirmasi jumlah lagu | P1 |
| FR-S9 | **Pre-resolve** lagu stream berikutnya di antrean (hanya URL dan buffer awal di RAM, bukan file) | P1 |
| FR-S10 | **Smart Paste**: `Ctrl+V` saat jendela fokus dan clipboard berisi link yang didukung langsung menawarkan menambahkan | P1 |
| FR-S11 | Link Spotify ditolak dengan pesan jelas (DRM, tidak didukung) | P1 |
| FR-S12 | Cek ulang lagu "tidak tersedia" (manual lewat menu; otomatis sekali setelah yt-dlp berhasil di-update) | P1 |

**Platform:** resmi diuji YouTube, YouTube Music, SoundCloud, Bandcamp. Platform lain yang diterima yt-dlp dan menghasilkan stream audio dicoba dengan best-effort (chip `WEB`).

### 5.5 Playlist

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-PL1 | Buat, ubah nama, hapus playlist | P0 |
| FR-PL2 | Playlist **campuran** lokal dan stream; ubah urutan lewat drag | P0 |
| FR-PL3 | Tambah lagu dari library, menu klik-kanan, atau drag-drop | P0 |
| FR-PL4 | Import dan export **M3U/M3U8** (lagu stream disimpan sebagai URL halaman) | P1 |
| FR-PL5 | Deteksi duplikat saat menambah | P2 |

### 5.6 Lirik

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-LY1 | Baca file `.lrc` bernama sama di folder lagu (sidecar) | P0 |
| FR-LY2 | Baca lirik tertanam di tag (USLT/Vorbis `LYRICS`; SYLT bila ada) | P0 |
| FR-LY3 | **Lirik tersinkron: baris aktif disorot** dan otomatis tergulir mengikuti posisi | P0 |
| FR-LY4 | **Ambil lirik otomatis** dari LRCLIB bila lagu belum punya lirik (lokal dan stream) | P0 |
| FR-LY5 | Lirik tanpa timestamp ditampilkan sebagai teks biasa (tanpa sorotan) | P0 |
| FR-LY6 | Penyesuaian offset lirik (±) per lagu | P1 |
| FR-LY7 | Klik baris lirik untuk lompat ke waktu tersebut | P1 |
| FR-LY8 | Pengaturan: matikan pengambilan online; opsi simpan hasil sebagai `.lrc` di samping file lokal | P1 |

Urutan sumber lirik: **sidecar `.lrc` → tag tertanam → database (hasil fetch/manual) → LRCLIB**.

### 5.7 Pengolahan audio

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-A1 | **Crossfade** 0–12 detik (default 3 dtk), kurva equal-power; dilewati otomatis untuk lagu berurutan satu album (gapless) | P0 |
| FR-A2 | **Equalizer 10-band** (±12 dB) + preamp + preset (Flat, Bass Boost, Vocal, Treble, Rock, Acoustic, Electronic) + preset kustom | P0 |
| FR-A3 | **Auto-trim silence di akhir lagu**: bila ujung lagu berisi hening cukup lama (default ≥ 4 dtk, ambang −50 dBFS), lagu berakhir di titik suara terakhir + jeda kecil | P0 |
| FR-A4 | Pelindung clipping (auto-preamp + limiter) saat EQ dinaikkan | P0 |
| FR-A5 | Konversi sample rate berkualitas tinggi bila perangkat berbeda dari sumber | P0 |
| FR-A6 | Trim silence di awal lagu | P2 |

### 5.8 Antarmuka dan sistem

| ID | Kebutuhan | Prio |
|---|---|---|
| FR-U1 | Tema gelap (default) dan terang, mengikuti sistem | P1 |
| FR-U2 | Jendela bisa di-resize; ukuran dan posisi diingat | P0 |
| FR-U3 | Pintasan keyboard (lihat DESIGN §10) | P0 |
| FR-U4 | Minimize ke system tray | P1 |
| FR-U5 | Mini mode (jendela ringkas always-on-top) | P2 |
| FR-U6 | Sleep timer dengan fade-out | P2 |

### 5.9 Format audio

| Status | Format |
|---|---|
| **P0 (v1)** | MP3, FLAC, WAV, AIFF, AAC-LC (`.m4a`/`.aac`), ALAC (`.m4a`), OGG Vorbis, **Opus** (`.opus`/`.ogg`), WebM/Opus (untuk stream) |
| **P2 (evaluasi)** | APE, WavPack, DSD, WMA, MIDI/tracker. Memerlukan decoder tambahan di luar decoder utama; diputuskan setelah spike |

Keterbatasan yang diketahui: HE-AAC (SBR/PS) mungkin belum didukung decoder utama; dicatat dan diuji pada spike.

## 6. Fitur Pembeda yang Diusulkan

Usulan saya, yang murah secara CPU/RAM dan cocok dengan konsep Oplos. Tandai mana yang disetujui.

| # | Fitur | Nilai | Biaya | Usulan |
|---|---|---|---|---|
| 1 | **Device Profiles**: EQ, preamp, dan volume diingat per perangkat output (headphone vs speaker butuh EQ berbeda), dengan opsi auto-switch saat perangkat tertentu tersambung | Sangat tinggi: melengkapi fitur ganti output cepat yang Anda minta | Rendah | **P1 (v1)** |
| 2 | **Smart Paste**: tekan `Ctrl+V` di mana saja di jendela dan link di clipboard langsung ditawarkan masuk library; playlist URL ditawarkan sekaligus | Tinggi: alur tambah link jadi satu langkah | Rendah | **P1 (v1)** |
| 3 | **Sleep timer + fade-out** | Sedang | Sangat rendah | P2 |
| 4 | **Overlay lirik mini** (jendela kecil transparan always-on-top) | Sedang | Sedang | P2 |

## 7. Kebutuhan Non-Fungsional

| Area | Kebutuhan |
|---|---|
| **Platform** | Windows 10 (21H2+) dan Windows 11, x64. Tanpa hak admin; tanpa dependensi VC++ Redistributable (CRT statis) |
| **Stabilitas** | Tidak crash saat perangkat audio dicabut, jaringan putus, atau file korup; error yang bisa dipulihkan ditampilkan sebagai pesan ringkas |
| **Kualitas suara** | Pipeline float32 internal; dithering tidak diperlukan pada shared mode; resampling kualitas sinc; tidak ada klik/pop pada seek, ganti lagu, ganti perangkat |
| **Responsif** | UI tidak pernah memblokir: I/O, scan, jaringan, dan yt-dlp berjalan di thread terpisah |
| **Privasi** | Tidak ada telemetri. Satu-satunya trafik jaringan: yt-dlp/sumber stream, update yt-dlp (GitHub), dan LRCLIB (dapat dimatikan) |
| **Keamanan** | Link tidak pernah dijalankan lewat shell; argumen proses dilewatkan sebagai array; binary hasil unduhan diverifikasi SHA-256 |
| **Penyimpanan data** | `%APPDATA%\Oplos\config.toml`, `%LOCALAPPDATA%\Oplos\` (DB, bin, log) |
| **Lokalisasi** | UI bahasa Indonesia (default); string dipisah agar bisa ditambah bahasa Inggris |

## 8. Kriteria Penerimaan Utama

**AC-1 Ganti perangkat**
- *Given* lagu sedang diputar di perangkat A, *when* saya memilih perangkat B di bar atas, *then* suara pindah ke B dari posisi yang sama, tanpa klik/pop, dengan celah < 30 ms pada perangkat kabel dan posisi lagu tidak mundur.

**AC-2 Tambah lagu stream**
- *Given* link YouTube valid ditempel, *when* ditambahkan, *then* baris baru muncul dengan judul, artis, durasi, thumbnail dan chip `YT`, **tanpa file audio** apa pun tertulis ke disk.

**AC-3 Lagu tidak tersedia**
- *Given* playlist berisi lagu stream yang sudah dihapus, *when* giliran lagu itu tiba, *then* Oplos melewatinya dalam < 5 detik, menandai barisnya dengan ikon peringatan beserta alasan, dan memutar lagu berikutnya. Jika 3 kegagalan **tak dikenal** berturut-turut terjadi, pemutaran berhenti dan muncul banner "Streaming bermasalah" (bukan melewati seluruh playlist).

**AC-4 Update yt-dlp**
- *Given* Oplos dibuka dan ada internet, *then* pengecekan versi yt-dlp berjalan di latar belakang dalam 5 detik tanpa menghambat UI; bila ada versi baru, binary diperbarui setelah checksum terverifikasi; bila gagal, binary lama tetap dipakai.

**AC-5 Trim silence**
- *Given* lagu berakhir dengan hening ≥ 4 dtk (≤ −50 dBFS), *then* lagu berikutnya mulai dalam ≤ 1 dtk setelah suara terakhir. Lagu dengan *hidden track* setelah hening (suara muncul kembali) tidak dipotong pada lagu lokal.

**AC-6 Lirik**
- *Given* lagu punya `.lrc`, *then* baris aktif tersorot dengan simpangan ≤ 150 ms dari timestamp dan tergulir otomatis. *Given* lagu tanpa lirik dan internet tersedia, *then* lirik dicari otomatis dan hasil (atau "tidak ditemukan") disimpan agar tidak dicari ulang di setiap pemutaran.

**AC-7 Performa**
- Semua target pada §4 tercapai di mesin uji, termasuk soak test 8 jam.

## 9. Risiko dan Mitigasi

| # | Risiko | Dampak | Mitigasi |
|---|---|---|---|
| R1 | YouTube sering mengubah sistemnya sehingga yt-dlp rusak sementara | Stream gagal | Update check tiap buka + retry setelah update paksa; banner jelas dan tombol "Perbarui yt-dlp"; lagu lokal tidak terdampak |
| R2 | yt-dlp kini memerlukan **JavaScript runtime** eksternal untuk YouTube; Deno besar (puluhan MB) dan hanya Deno yang aktif secara default, sedangkan runtime lain perlu opsi `--js-runtimes` | Bertentangan dengan target ringan; waktu resolve bisa lebih lama | Pakai **QuickJS-ng** (kecil) lewat `--js-runtimes`; ukur waktu resolve pada spike S4; bila terlalu lambat, Deno sebagai unduhan opsional. Kegagalan challenge bisa memunculkan error yang tampak seperti "tidak tersedia", sehingga kegagalan ambigu harus memicu update + retry sebelum menandai lagu "tidak tersedia" |
| R3 | Decoder utama tidak mendukung Opus/WebM atau MP4 DASH dari YouTube, termasuk seek | Stream tidak bisa diputar/seek | Spike S2; fallback: demuxer Matroska terpisah + libopus statis |
| R4 | URL stream kedaluwarsa (±jam) atau 403 di tengah lagu | Lagu terputus | Resolve ulang otomatis dan lanjut dari offset byte yang sama |
| R5 | Kebutuhan "tanpa jeda sama sekali" saat ganti perangkat bertabrakan dengan fisika: latensi perangkat berbeda (terutama Bluetooth) | Celah/tumpang-tindih sangat kecil | Sinkronisasi dengan kompensasi latensi + crossfade 10–20 ms; target < 30 ms pada kabel; Bluetooth dicatat sebagai best-effort |
| R6 | Target RAM < 30 MB terlalu ketat dengan UI toolkit tertentu | Gagal target | Spike S1 (Slint software renderer vs OpenGL); fallback Win32 native untuk komponen tertentu |
| R7 | Pengambilan stream bertentangan dengan Ketentuan Layanan sebagian platform | Risiko akun/legal | Pemakaian pribadi, tidak didistribusikan; tidak menyimpan audio; keputusan penggunaan ada pada pengguna |
| R8 | Lirik tidak ditemukan atau salah cocok di LRCLIB | Lirik keliru | Pencocokan memakai durasi (toleransi ≤ 3 dtk) + judul/artis; offset manual; opsi hapus/ganti lirik |

## 10. Di Luar Cakupan (v1)

Download/simpan lagu stream · Spotify sebagai sumber audio · WASAPI exclusive/bit-perfect · pengiriman ke perangkat jaringan (Cast/AirPlay) · visualizer · scrobbling · podcast · tag editor · sinkronisasi antar perangkat · macOS/Linux.

## 11. Roadmap

Urutan berdasarkan ketergantungan teknis (detail di DESIGN §17).

| Fase | Isi | Kriteria selesai |
|---|---|---|
| **F0 — Spike** | S1 RAM UI, S2 WebM/Opus + seek via HTTP range, S3 WASAPI sink + handoff perangkat, S4 yt-dlp + QuickJS (waktu resolve) | Semua risiko R2, R3, R5, R6 terjawab dengan angka |
| **F1 — Inti** | Engine 2-deck, output WASAPI, library lokal + tag, pemilih perangkat, antrean, playlist dasar | Memutar library lokal stabil, ganti perangkat mulus (AC-1) |
| **F2 — Streaming + lirik** | Manager yt-dlp + update, tambah link, buffer RAM, penanganan tidak tersedia, lirik sidecar/tertanam/LRCLIB | AC-2, AC-3, AC-4, AC-6 |
| **F3 — Audio lanjutan** | Crossfade, EQ, trim silence, limiter, Device Profiles | AC-5; kualitas suara lolos uji dengar |
| **F4 — Polish** | SMTC/media keys, tray, M3U, Smart Paste, tema, installer | AC-7 (soak test + semua target performa) |

## 12. Asumsi dan Keputusan yang Sudah Diambil

| Topik | Keputusan |
|---|---|
| Sumber stream | yt-dlp (komponen eksternal) dengan update check setiap aplikasi dibuka |
| Cache stream | **Dilarang** ke disk; hanya buffer RAM terbatas |
| Penggunaan | Pribadi |
| Output audio | WASAPI shared; ganti perangkat tanpa jeda |
| Fitur audio | Crossfade, equalizer, auto-trim silence (tanpa ReplayGain) |
| Skala library | ±100 lagu → SQLite + scan inkremental sederhana |
| Lirik | Sinkron + sorotan baris + auto-fetch (LRCLIB) |
| Lagu stream tak tersedia | Lewati otomatis + penanda |
| Format dokumen | 2 file: `PRD.md` dan `DESIGN.md` |
| Default dari saya | UI toolkit **Slint**, Windows 10/11 x64, import/export M3U8, lirik tertanam + LRCLIB, metadata stream dari sumber |

### Pertanyaan terbuka (tidak menghambat, saya pakai default bila tidak dijawab)
1. Instalasi: **portable (zip)** saja, atau juga installer per-user? *(default: keduanya, portable sebagai prioritas)*
2. Fitur pembeda di §6 mana yang disetujui? *(default: #1 dan #2 masuk v1)*
3. Logo/ikon Oplos: ada desain sendiri, atau saya buat placeholder sederhana? *(default: placeholder)*
