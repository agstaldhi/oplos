# Product

<!-- impeccable:product-schema 1 -->

## Platform

windows-desktop (native Win32/WASAPI via Slint; mapped to `Operate` surface rules)

## Stack

Rust (`x86_64-pc-windows-msvc`, static CRT) + Slint UI (winit, software renderer target verified in F0 spike), `symphonia` + `libopus`, `rubato`, direct WASAPI via `windows` crate, `rtrb`, `lofty`, `rusqlite`, `ureq`, `yt-dlp` + `QuickJS-ng` external binaries. Confirmed by user to follow `DESIGN.md` technical stack while redesigning UI/UX independently using Impeccable + Hallmark.

## Users

Single primary user (owner) on Windows 10 (21H2+) / Windows 11 x64 with a growing local music library (±100 tracks initially, scaling to thousands) mixed with stream links (YouTube, YouTube Music, SoundCloud, Bandcamp), switching frequently between output devices (speakers, wired headphones, Bluetooth headphones, HDMI).

## Product Purpose

Oplos is an ultra-lightweight, responsive native Windows music player that unifies local audio files and ad-hoc online audio streams in one library and playlist system—delivering glitch-free playback, instant seamless output-device switching, synchronized lyrics, and clean DSP (10-band EQ, crossfade, auto-trim silence) at a fraction of Electron/browser memory and CPU usage.

## Positioning

- **Seamless live output-device handoff (< 30 ms on wired devices):** Dual-write sink transition in the main window bar without interrupting playback or rewinding track position.
- **Unified local + stream library with zero stream disk cache:** Local tracks (`FLAC`, `MP3`, `M4A`, `OPUS`, etc.) and streamed tracks (`YT`, `YTM`, `SC`, `BC`, `WEB`) live side by side in the same playlists and queue, with stream audio buffered strictly in bounded RAM (≤ 2 MB).
- **Native performance budget:** < 30 MB RAM idle, < 40 MB playing local, < 55 MB playing stream, < 10 MB `Oplos.exe` binary, < 300 ms warm startup, 0% idle UI wakeups.

## Operating Context

- Daily desktop listening in Indonesian UI (default, strings separated for EN).
- **S1:** Launch Oplos, resume last track/queue, switch from speakers to headphones in ≤ 2 clicks without audio dropout.
- **S2:** Paste a YouTube/stream link (via bar or `Ctrl+V` Smart Paste) to add it to library/playlists alongside local files.
- **S3:** Play local or streamed tracks with synchronized `.lrc` / embedded / LRCLIB lyrics highlighting and click-to-seek.
- **S4:** Long trailing silence (≥ 4 s at ≤ −50 dBFS) auto-trims smoothly into an equal-power crossfade (or gapless on same-album tracks).
- **S5:** Deleted/unavailable stream videos are automatically skipped (< 5 s), marked with reason, and summarized by toast, with a 3-consecutive-unknown-failure circuit breaker.

## Capabilities and Constraints

- **Core playback:** Play/pause/stop/next/prev/seek, smooth f32 software volume & mute, queue management, shuffle/repeat, gapless local, session restore, SMTC + media keys.
- **Audio output & DSP:** WASAPI shared event-driven, Device Profiles (per-device EQ preset, volume, optional auto-switch), 10-band biquad EQ (±12 dB) + auto-preamp + limiter, 0–12 s equal-power crossfade, auto-trim silence, sinc resampling (`rubato`), sleep timer with fade-out.
- **Library, Playlists & Lyrics:** Recursive + incremental folder scan, `lofty` tag + cover art (≤ 256 px LRU), filename fallback, instant search/sort/filter, mixed playlists + M3U/M3U8 import/export, `.lrc` sidecar → embedded tag → SQLite → LRCLIB auto-fetch + per-track offset, mini mode / always-on-top lyrics overlay.
- **Streaming:** `yt-dlp` + `QuickJS-ng` in `%LOCALAPPDATA%\Oplos\bin\`, non-blocking launch update check with SHA-256 verification, `HttpRangeSource` in RAM only (hard constraint: **never write stream audio to disk**), Spotify links rejected clearly due to DRM.
- **Packaging:** Portable `Oplos.exe` priority (no admin, static CRT, no VC++ Redistributable), simple placeholder Oplos icon/logo.
- **Explicit non-goals (v1):** No downloading/saving stream audio, no Spotify playback, no cloud sync/accounts, no WASAPI exclusive, no Cast/AirPlay, no tag editor, no macOS/Linux.

## Evidence on Hand

- Product requirements: `PRD.md`
- Technical architecture & initial wireframe reference: `DESIGN.md`
- Confirmed toolchain on host: `rustc 1.100.0`, `cargo 1.100.0`, `x86_64-pc-windows-msvc`, VS 2022 BuildTools MSVC `14.41.34120`, `node v24.16.0`.
- **Absences:** No existing code, icons, screenshots, or audio test corpus yet; F0 spikes (S1–S4) have not been measured yet. Never fabricate performance benchmarks before measuring.

## Product Principles

1. **Zero idle waste, sacred audio thread:** No allocations, locks, disk I/O, or logging on the real-time audio path; no UI timers when paused or minimized.
2. **Output control is primary, not buried:** Switching audio devices and seeing what is playing/queued takes at most two clicks from the main chrome.
3. **One unified library, transparent source:** Local files and external streams behave identically in queues and playlists while clearly surfacing source type and availability state.
4. **Graceful recovery over silent failure:** Device unplugs, expired stream URLs, corrupt files, and deleted videos recover automatically and explain themselves concisely.
5. **Earned desktop familiarity:** Operate-mode ergonomics—dense, scannable track rows, crisp focus/keyboard navigation, and calm visual restraint that stays out of the music's way.
