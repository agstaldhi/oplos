# Oplos

A native Windows music player written in Rust and Slint that keeps local audio files and online audio streams in a single library.

## Features

- **Unified local and stream library** — Play local audio (`FLAC`, `MP3`, `AAC`, `ALAC`, `Opus`, `Vorbis`, `WAV`, `AIFF`) alongside URLs resolved through `yt-dlp` (YouTube, YouTube Music, SoundCloud, Bandcamp) in the same queue and playlists. Stream audio is buffered in RAM and never cached to disk.
- **Live WASAPI device switching** — Switch output devices from the top bar using a dual-write sink handoff, with per-device volume and EQ profiles.
- **Audio DSP** — 10-band biquad equalizer (`32 Hz` to `16 kHz`) with auto-preamp and peak limiter, equal-power crossfade (`0–12 s`, gapless for consecutive tracks on the same album), trailing silence trimming, and `rubato` resampling to `48 kHz`.
- **Lyrics and playlists** — Reads `.lrc` sidecar files, embedded lyrics tags, or fetches from LRCLIB with click-to-seek and per-track timing offset. Supports SQLite-backed playlists and M3U/M3U8 import/export.
- **Desktop integration** — Translucent Slint UI with a low-overhead audio-reactive waveform backdrop, always-on-top mini window, system tray minimize, Windows media keys, and fade-out sleep timer.

## Workspace Structure

```text
crates/
├── oplos-app       # Slint UI, app wiring, and core event loop
├── oplos-core      # Domain types, config, queue, and command/event protocol
├── oplos-audio     # Decoder, resampler, mixer, 10-band EQ, visualizer telemetry, WASAPI sink
├── oplos-library   # SQLite database, library scanner, watcher, cover cache, M3U/M3U8
├── oplos-stream    # yt-dlp manager and RAM-backed HTTP range source
├── oplos-lyrics    # LRC parser, tag reader, and LRCLIB client
└── oplos-platform  # Windows audio device enumeration, dialogs, clipboard, media keys, tray
```

## Building on Windows

### Requirements

- Rust toolchain supporting edition `2024` (`x86_64-pc-windows-msvc`)
- Visual Studio Build Tools (MSVC) and Windows 10/11 SDK
- Optional: `yt-dlp` and QuickJS runtime for stream playback (managed under `%LOCALAPPDATA%\Oplos\bin\`)

### Commands

Run in development mode:

```powershell
cargo run -p oplos-app
```

Run tests:

```powershell
cargo test --workspace
```

Build release executable (configured with static CRT in `.cargo/config.toml`):

```powershell
cargo build --release -p oplos-app
```

The compiled binary is written to `target\release\oplos-app.exe`.

## Documentation

- [PRD.md](./PRD.md) — Product requirements (Indonesian)
- [DESIGN.md](./DESIGN.md) — Technical architecture and audio pipeline notes (Indonesian)
