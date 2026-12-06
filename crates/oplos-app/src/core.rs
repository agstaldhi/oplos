use oplos_audio::{
    analyze_tail_silence, enumerate_render_devices, resolve_default_device_id, AudioEngineEvent,
    AudioEngineHandle, AudioSourceInput, DeviceEvent, DeviceWatcher, VisualizerTelemetry,
};
use oplos_core::{
    build_folder_filters, is_dir_inside_or_equal, normalize_dir_key, track_parent_key, AppConfig,
    AppError, AppPaths, Availability, Command, DeviceInfo, DeviceProfile, DeviceSel, EqPreset,
    EqState, Event, LibraryFilter, Lyrics, LyricsKind, LyricsSource, PlayQueue, PlayState,
    PlaylistId, PlaylistOp, StreamHealthState, ToastKind, TrackId, TrackInfo, TrackKind,
    YtDlpStatus,
};
use oplos_library::{
    decode_and_downscale, export_m3u8, import_m3u8_to_playlist, scan_folders, CoverCache,
    LibraryDb, LibraryWatcher,
};
use oplos_lyrics::{
    active_line_index, fetch_lrclib, parse_lrc, read_embedded_lyrics, read_sidecar_lyrics,
    save_sidecar_lrc,
};
use oplos_stream::{
    detect_platform, extract_url_expiry_epoch, fetch_small_bytes, looks_like_playlist,
    validate_stream_url, HttpRangeSource, ReResolveFn, ResolvedStream, StreamErrorKind,
    YtDlpManager,
};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct CachedResolved {
    stream: ResolvedStream,
    expires_at: Instant,
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn cache_resolved_stream(
    db: &LibraryDb,
    cache: &mut HashMap<TrackId, CachedResolved>,
    track_id: TrackId,
    resolved: ResolvedStream,
) {
    let now = now_epoch_secs();
    let max_ttl = now + 4 * 3600;
    let expiry_epoch = extract_url_expiry_epoch(&resolved.direct_url)
        .map(|ts| ts.saturating_sub(300))
        .unwrap_or_else(|| now + 3 * 3600)
        .min(max_ttl);
    let ttl_secs = (expiry_epoch - now).max(60) as u64;
    let _ = db.upsert_stream_url_cache(
        track_id,
        &resolved.direct_url,
        &resolved.headers,
        resolved.ext.as_deref(),
        expiry_epoch,
    );
    cache.insert(
        track_id,
        CachedResolved {
            stream: resolved,
            expires_at: Instant::now() + Duration::from_secs(ttl_secs),
        },
    );
}

fn hydrate_resolved_cache(
    db: &LibraryDb,
    all_tracks: &[TrackInfo],
) -> HashMap<TrackId, CachedResolved> {
    let mut cache = HashMap::new();
    let now = now_epoch_secs();
    let Ok(rows) = db.load_valid_stream_url_cache() else {
        return cache;
    };
    for row in rows {
        let Some(track) = all_tracks.iter().find(|t| t.id == row.track_id) else {
            continue;
        };
        let Some(page_url) = track.source_url.clone() else {
            continue;
        };
        let remaining = row.expires_at - now;
        if remaining <= 60 {
            continue;
        }
        cache.insert(
            row.track_id,
            CachedResolved {
                stream: ResolvedStream {
                    page_url,
                    direct_url: row.direct_url,
                    headers: row.headers,
                    title: track.title.clone(),
                    artist: track.artist.clone(),
                    album: track.album.clone(),
                    extractor: track.extractor.clone(),
                    remote_id: track.remote_id.clone(),
                    thumb_url: track.thumb_url.clone(),
                    duration_ms: track.duration_ms,
                    ext: row.ext,
                },
                expires_at: Instant::now() + Duration::from_secs(remaining as u64),
            },
        );
    }
    cache
}

#[derive(Clone)]
struct WorkerDispatch {
    play_tx: Sender<WorkerJob>,
    bg_tx: Sender<WorkerJob>,
}

impl WorkerDispatch {
    fn send_play(&self, job: WorkerJob) {
        let _ = self.play_tx.send(job);
    }

    fn send_bg(&self, job: WorkerJob) {
        let _ = self.bg_tx.send(job);
    }
}

struct BusyFlagGuard(Arc<AtomicBool>);

impl Drop for BusyFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct PlaybackRequestGuard {
    active_gen: Arc<AtomicU64>,
    in_flight: Option<(TrackId, u64)>,
}

impl PlaybackRequestGuard {
    fn new() -> Self {
        Self {
            active_gen: Arc::new(AtomicU64::new(0)),
            in_flight: None,
        }
    }

    fn shared_gen(&self) -> Arc<AtomicU64> {
        self.active_gen.clone()
    }

    fn next_gen(&mut self, stream_track_id: Option<TrackId>) -> u64 {
        let next = self.active_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.in_flight = stream_track_id.map(|id| (id, next));
        next
    }

    fn cancel_active(&mut self) {
        self.active_gen.fetch_add(1, Ordering::SeqCst);
        self.in_flight = None;
    }

    fn is_buffering_track(&self, track_id: TrackId) -> bool {
        self.in_flight.map(|(id, _)| id) == Some(track_id)
    }

    fn is_buffering(&self) -> bool {
        self.in_flight.is_some()
    }

    fn complete_if_current(&mut self, track_id: TrackId, req_gen: u64) -> bool {
        if self.active_gen.load(Ordering::SeqCst) == req_gen
            && self.in_flight == Some((track_id, req_gen))
        {
            self.in_flight = None;
            true
        } else {
            false
        }
    }

    fn fail_if_current(&mut self, track_id: TrackId, req_gen: u64) -> bool {
        if self.active_gen.load(Ordering::SeqCst) == req_gen
            && self.in_flight == Some((track_id, req_gen))
        {
            self.in_flight = None;
            true
        } else {
            false
        }
    }
}

enum WorkerJob {
    ScanFolders(Vec<String>),
    CheckYtDlpUpdate { force: bool },
    AddLink(String),
    AddPlaylistLinks { name: String, urls: Vec<String> },
    ResolveAndPlay { track: TrackInfo, start_ms: u64, as_preload: bool, req_gen: u64 },
    OpenCachedStream { track: TrackInfo, resolved: ResolvedStream, start_ms: u64, as_preload: bool, req_gen: u64 },
    RecheckTrack(TrackInfo),
    AnalyzeSilence(TrackInfo),
    FetchLyrics { track: TrackInfo, allow_online: bool, save_sidecar: bool, user_offset_ms: i64 },
    FetchStreamCover { track_id: TrackId, thumb_url: String },
    PrewarmStreams(Vec<TrackInfo>),
}

enum InternalMsg {
    WorkerScanDone { added: usize, removed: usize },
    WorkerSilenceDone { track_id: TrackId, trim_end_ms: i64, trim_key: String },
    WorkerYtDlpStatus(YtDlpStatus),
    WorkerLinkAddedSingle { track: TrackInfo, resolved: ResolvedStream },
    WorkerLinkPlaylistPreview { title: String, urls: Vec<String> },
    WorkerLinkError(String),
    WorkerPlaylistLinksAdded {
        playlist_id: PlaylistId,
        count: usize,
        resolved_items: Vec<(TrackId, ResolvedStream)>,
    },
    WorkerPrewarmReady { track_id: TrackId, resolved: ResolvedStream },
    WorkerStreamReady {
        track: TrackInfo,
        resolved: ResolvedStream,
        source: HttpRangeSource,
        start_ms: u64,
        as_preload: bool,
        req_gen: u64,
    },
    WorkerStreamOpenError { track_id: TrackId, err: String, as_preload: bool, req_gen: u64 },
    WorkerStreamFailed { track_id: TrackId, title: String, err: StreamErrorKind, as_preload: bool, req_gen: u64 },
    WorkerTrackRechecked { track_id: TrackId, ok: bool, reason: Option<String> },
    WorkerLyricsReady { track_id: TrackId, lyrics: Option<Lyrics>, status: String, cache_in_db: bool },
    WorkerCoverReady { track_id: TrackId, width: u32, height: u32, rgba: Vec<u8> },
    FolderFilesChanged,
}

pub struct CoreHandle {
    pub cmd_tx: Sender<Command>,
    pub visualizer: Arc<VisualizerTelemetry>,
    join: Option<thread::JoinHandle<()>>,
}

impl CoreHandle {
    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(Command::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub fn spawn_core(
    paths: AppPaths,
    on_event: impl Fn(Event) + Send + Sync + 'static,
) -> CoreHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let on_event = Arc::new(on_event);
    let visualizer = Arc::new(VisualizerTelemetry::new());
    let vis_c = visualizer.clone();
    let join = thread::Builder::new()
        .name("oplos-core".into())
        .spawn(move || {
            run_core(paths, cmd_rx, on_event, vis_c);
        })
        .expect("spawn oplos-core");
    CoreHandle {
        cmd_tx,
        visualizer,
        join: Some(join),
    }
}

fn run_core(
    paths: AppPaths,
    cmd_rx: Receiver<Command>,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    visualizer: Arc<VisualizerTelemetry>,
) {
    let _ = paths.ensure_dirs();
    let mut cfg = AppConfig::load_or_default(&paths);
    let db = match LibraryDb::open(&paths.db_file) {
        Ok(d) => d,
        Err(e) => {
            emit(Event::Error(AppError::fatal("SQLite", e)));
            return;
        }
    };

    let mut eq_presets = db.list_eq_presets().unwrap_or_default();
    let mut eq_state = EqState {
        enabled: cfg.eq.enabled,
        preset_name: cfg.eq.preset.clone(),
        gains_db: cfg.eq.gains_db,
        manual_preamp_db: cfg.eq.manual_preamp_db,
        auto_preamp: cfg.eq.auto_preamp,
    };

    let mut device_sel = if cfg.audio.device == "default" {
        DeviceSel::FollowWindowsDefault
    } else {
        DeviceSel::Endpoint(cfg.audio.device.clone())
    };
    let initial_endpoint = match &device_sel {
        DeviceSel::FollowWindowsDefault => resolve_default_device_id(),
        DeviceSel::Endpoint(id) => Some(id.clone()),
    };

    let (audio_tx, audio_rx) = mpsc::channel::<AudioEngineEvent>();
    let audio = AudioEngineHandle::spawn_with_visualizer(
        initial_endpoint.clone(),
        eq_state.clone(),
        cfg.audio.volume,
        cfg.audio.crossfade_ms,
        audio_tx,
        visualizer,
    );
    audio.set_silence_trim(
        cfg.silence_trim.enabled,
        cfg.silence_trim.threshold_db,
        cfg.silence_trim.min_silence_ms,
    );

    let (dev_tx, dev_rx) = mpsc::channel::<DeviceEvent>();
    let _dev_watcher = DeviceWatcher::start(dev_tx);

    let ytdlp = Arc::new(
        YtDlpManager::new(paths.bin_dir.clone(), cfg.stream.js_runtime.clone())
            .with_cache_dir(paths.local_dir.join("cache").join("ytdlp")),
    );

    let mut play_guard = PlaybackRequestGuard::new();
    let (int_tx, int_rx) = mpsc::channel::<InternalMsg>();
    let (play_tx, play_rx) = mpsc::channel::<WorkerJob>();
    let (bg_tx, bg_rx) = mpsc::channel::<WorkerJob>();
    let job_tx = WorkerDispatch { play_tx, bg_tx };
    spawn_workers(
        play_rx,
        bg_rx,
        int_tx.clone(),
        ytdlp.clone(),
        cfg.silence_trim.clone(),
        play_guard.shared_gen(),
    );

    let watch_tx = int_tx.clone();
    let (fs_tx, fs_rx) = mpsc::channel::<()>();
    thread::Builder::new()
        .name("oplos-fs-debounce".into())
        .spawn(move || {
            while fs_rx.recv().is_ok() {
                thread::sleep(Duration::from_millis(600));
                while fs_rx.try_recv().is_ok() {}
                let _ = watch_tx.send(InternalMsg::FolderFilesChanged);
            }
        })
        .ok();
    let mut watcher = LibraryWatcher::new(fs_tx).ok();

    let mut all_tracks = db.list_all_tracks().unwrap_or_default();
    let mut folders = db.list_folders().unwrap_or_default();
    if let Some(ref mut w) = watcher {
        w.sync_folders(&folders);
    }

    let mut devices = enumerate_render_devices(initial_endpoint.as_deref());
    let mut active_endpoint_id = initial_endpoint;

    let mut queue = PlayQueue::new();
    if let Ok(Some(q_json)) = db.get_session_val("queue") {
        if let Ok(saved) = serde_json::from_str::<PlayQueue>(&q_json) {
            queue = saved;
        }
    }

    let playlists_snapshot = db.list_playlists().unwrap_or_default();
    let mut search_query = String::new();
    let mut library_filter = match db.get_session_val("last_filter").ok().flatten().as_deref() {
        Some("local") => LibraryFilter::Local,
        Some("stream") => LibraryFilter::Stream,
        _ => LibraryFilter::All,
    };
    let mut selected_playlist: Option<PlaylistId> = db
        .get_session_val("last_playlist_id")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<PlaylistId>().ok())
        .filter(|pid| playlists_snapshot.iter().any(|p| p.id == *pid));
    let mut selected_folder: Option<String> = if selected_playlist.is_some() {
        None
    } else {
        let initial_filters = build_folder_filters(&folders, &all_tracks);
        db.get_session_val("last_folder_filter")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
            .and_then(|saved| {
                let saved_key = normalize_dir_key(Path::new(&saved));
                initial_filters
                    .into_iter()
                    .find(|f| normalize_dir_key(Path::new(&f.path)) == saved_key)
                    .map(|f| f.path)
            })
    };

    let mut cover_cache = CoverCache::new();
    let mut thumb_lru: VecDeque<(TrackId, (u32, u32, Vec<u8>))> = VecDeque::with_capacity(20);
    let mut resolved_cache: HashMap<TrackId, CachedResolved> =
        hydrate_resolved_cache(&db, &all_tracks);

    let mut current_track: Option<TrackInfo> = None;
    let mut current_lyrics: Option<Lyrics> = None;
    let mut last_active_lyric_line: Option<usize> = None;
    let mut last_known_pos_ms: i64 = 0;
    let mut last_session_save = Instant::now();
    let mut ui_visible = true;
    let mut muted = false;

    let mut consecutive_skips = 0usize;
    let mut consecutive_ambiguous_failures = 0usize;

    let mut sleep_deadline: Option<Instant> = None;
    let mut sleep_last_tick_sec: Option<u64> = None;

    // Initial UI pushes
    emit(Event::ConfigChanged(cfg.clone()));
    emit(Event::DevicesChanged(devices.clone()));
    let active_dev = active_endpoint_id
        .as_deref()
        .and_then(|aid| devices.iter().find(|d| d.endpoint_id == aid).cloned());
    emit(Event::DeviceSwitched {
        active: active_dev,
        sel: device_sel.clone(),
        switching: false,
    });
    emit(Event::EqChanged {
        state: eq_state.clone(),
        presets: eq_presets.clone(),
    });
    emit(Event::PlaybackModesChanged {
        shuffle: queue.shuffle(),
        repeat: queue.repeat(),
    });
    emit(Event::PlaylistsSnapshot(playlists_snapshot));
    emit_library_view(
        &db,
        &all_tracks,
        &folders,
        &search_query,
        library_filter,
        selected_folder.as_deref(),
        selected_playlist,
        &emit,
    );
    emit_queue(&all_tracks, &queue, &emit);

    // Startup background work: scan folders + check yt-dlp update + gentle stream pre-warm
    if !folders.is_empty() {
        job_tx.send_bg(WorkerJob::ScanFolders(folders.clone()));
    }
    if cfg.stream.check_update_on_launch {
        job_tx.send_bg(WorkerJob::CheckYtDlpUpdate { force: false });
    } else if let Some(ver) = ytdlp.get_version() {
        let rt = ytdlp
            .find_js_runtime()
            .map(|(n, _)| n)
            .unwrap_or_else(|| "tidak ada".into());
        emit(Event::YtDlpStatus(YtDlpStatus::Ready {
            version: ver,
            js_runtime: rt,
        }));
    }
    {
        let now_i = Instant::now();
        let mut prewarm_list: Vec<TrackInfo> = Vec::new();
        for tid in queue.items() {
            if prewarm_list.len() >= 5 {
                break;
            }
            if let Some(t) = all_tracks.iter().find(|x| x.id == *tid) {
                if t.kind == TrackKind::Stream
                    && t.availability == Availability::Ok
                    && !resolved_cache.get(&t.id).is_some_and(|c| c.expires_at > now_i)
                {
                    prewarm_list.push(t.clone());
                }
            }
        }
        for t in &all_tracks {
            if prewarm_list.len() >= 5 {
                break;
            }
            if t.kind == TrackKind::Stream
                && t.availability == Availability::Ok
                && !resolved_cache.get(&t.id).is_some_and(|c| c.expires_at > now_i)
                && !prewarm_list.iter().any(|p| p.id == t.id)
            {
                prewarm_list.push(t.clone());
            }
        }
        if !prewarm_list.is_empty() {
            job_tx.send_bg(WorkerJob::PrewarmStreams(prewarm_list));
        }
    }

    // Automatically resume last played song from its exact last listened second
    let saved_last_track_id = db
        .get_session_val("last_track_id")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<TrackId>().ok());
    let saved_last_pos_ms = db
        .get_session_val("last_position_ms")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);

    if let Some(tid) = queue.current_track().or(saved_last_track_id) {
        if let Some(t) = all_tracks.iter().find(|x| x.id == tid).cloned() {
            if queue.current_track() != Some(tid) {
                let ids: Vec<TrackId> = all_tracks.iter().map(|x| x.id).collect();
                if let Some(idx) = ids.iter().position(|&id| id == tid) {
                    queue.set_list(ids, idx);
                    emit_queue(&all_tracks, &queue, &emit);
                }
            }
            let mut resume_ms = if saved_last_track_id == Some(tid) || queue.current_track() == Some(tid) {
                saved_last_pos_ms
            } else {
                0
            };
            if let Some(dur) = t.duration_ms {
                if dur > 0 && resume_ms >= dur - 1500 {
                    resume_ms = 0;
                }
            }
            last_known_pos_ms = resume_ms;
            start_current_queue_track_at(
                &db,
                &all_tracks,
                &queue,
                &audio,
                &cfg,
                &ytdlp,
                &mut cover_cache,
                &thumb_lru,
                &mut resolved_cache,
                &job_tx,
                &emit,
                &mut play_guard,
                &mut current_track,
                &mut current_lyrics,
                &mut last_active_lyric_line,
                resume_ms as u64,
            );
        }
    }

    loop {
        let mut did_work = false;

        // 1. Handle UI/Platform commands
        while let Ok(cmd) = cmd_rx.try_recv() {
            did_work = true;
            match cmd {
                Command::Shutdown => {
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                    let _ = db.set_session_val(
                        "last_folder_filter",
                        selected_folder.as_deref().unwrap_or(""),
                    );
                    save_session(&db, &queue, &cfg, &paths);
                    audio.shutdown();
                    return;
                }
                Command::SetUiVisible(vis) => {
                    let was_hidden = !ui_visible;
                    ui_visible = vis;
                    if vis && was_hidden {
                        if let Some(ref ct) = current_track {
                            emit(Event::PositionChanged {
                                position_ms: last_known_pos_ms,
                                duration_ms: ct.duration_ms.unwrap_or(0),
                            });
                            if let Some(ref lyr) = current_lyrics {
                                let line = active_line_index(lyr, last_known_pos_ms);
                                last_active_lyric_line = line;
                                emit(Event::LyricsActiveLine(line));
                            }
                        }
                    }
                }
                Command::PlayTrack(id) => {
                    if play_guard.is_buffering_track(id) {
                        continue;
                    }
                    consecutive_skips = 0;
                    consecutive_ambiguous_failures = 0;
                    last_known_pos_ms = 0;
                    let visible = filter_tracks(
                        &db,
                        &all_tracks,
                        &search_query,
                        library_filter,
                        selected_folder.as_deref(),
                        selected_playlist,
                    );
                    let ids: Vec<TrackId> = visible.iter().map(|t| t.id).collect();
                    let idx = ids.iter().position(|&x| x == id).unwrap_or(0);
                    if !ids.is_empty() {
                        queue.set_list(ids, idx);
                    } else {
                        queue.set_list(vec![id], 0);
                    }
                    emit_queue(&all_tracks, &queue, &emit);
                    start_current_queue_track(
                        &db,
                        &all_tracks,
                        &queue,
                        &audio,
                        &cfg,
                        &ytdlp,
                        &mut cover_cache,
                        &thumb_lru,
                        &mut resolved_cache,
                        &job_tx,
                        &emit,
                        &mut play_guard,
                        &mut current_track,
                        &mut current_lyrics,
                        &mut last_active_lyric_line,
                    );
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::PlayTracksFromList { tracks, start_index } => {
                    if let Some(&target_id) = tracks.get(start_index) {
                        if play_guard.is_buffering_track(target_id) {
                            continue;
                        }
                    }
                    consecutive_skips = 0;
                    consecutive_ambiguous_failures = 0;
                    last_known_pos_ms = 0;
                    queue.set_list(tracks, start_index);
                    emit_queue(&all_tracks, &queue, &emit);
                    start_current_queue_track(
                        &db,
                        &all_tracks,
                        &queue,
                        &audio,
                        &cfg,
                        &ytdlp,
                        &mut cover_cache,
                        &thumb_lru,
                        &mut resolved_cache,
                        &job_tx,
                        &emit,
                        &mut play_guard,
                        &mut current_track,
                        &mut current_lyrics,
                        &mut last_active_lyric_line,
                    );
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::TogglePause => {
                    if play_guard.is_buffering() {
                        continue;
                    }
                    match audio.play_state() {
                        PlayState::Playing => {
                            audio.set_playing(false);
                            emit(Event::StateChanged(PlayState::Paused));
                            save_playback_session(
                                &db,
                                &queue,
                                current_track.as_ref(),
                                last_known_pos_ms,
                                selected_playlist,
                                library_filter,
                            );
                        }
                        PlayState::Paused => {
                            audio.set_playing(true);
                            emit(Event::StateChanged(PlayState::Playing));
                        }
                        PlayState::Stopped | PlayState::Buffering => {
                            if queue.current_track().is_none() && !all_tracks.is_empty() {
                                let ids: Vec<TrackId> = all_tracks.iter().map(|t| t.id).collect();
                                queue.set_list(ids, 0);
                                emit_queue(&all_tracks, &queue, &emit);
                            }
                            last_known_pos_ms = 0;
                            start_current_queue_track(
                                &db,
                                &all_tracks,
                                &queue,
                                &audio,
                                &cfg,
                                &ytdlp,
                                &mut cover_cache,
                                &thumb_lru,
                                &mut resolved_cache,
                                &job_tx,
                                &emit,
                                &mut play_guard,
                                &mut current_track,
                                &mut current_lyrics,
                                &mut last_active_lyric_line,
                            );
                            save_playback_session(
                                &db,
                                &queue,
                                current_track.as_ref(),
                                last_known_pos_ms,
                                selected_playlist,
                                library_filter,
                            );
                        }
                    }
                }
                Command::Stop => {
                    play_guard.cancel_active();
                    audio.stop();
                    last_known_pos_ms = 0;
                    emit(Event::StateChanged(PlayState::Stopped));
                    emit(Event::PositionChanged {
                        position_ms: 0,
                        duration_ms: current_track.as_ref().and_then(|t| t.duration_ms).unwrap_or(0),
                    });
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        0,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::Next => {
                    consecutive_skips = 0;
                    last_known_pos_ms = 0;
                    if queue.advance_next(true).is_some() {
                        emit_queue(&all_tracks, &queue, &emit);
                        start_current_queue_track(
                            &db,
                            &all_tracks,
                            &queue,
                            &audio,
                            &cfg,
                            &ytdlp,
                            &mut cover_cache,
                            &thumb_lru,
                            &mut resolved_cache,
                            &job_tx,
                            &emit,
                            &mut play_guard,
                            &mut current_track,
                            &mut current_lyrics,
                            &mut last_active_lyric_line,
                        );
                    } else {
                        play_guard.cancel_active();
                        audio.stop();
                        emit(Event::StateChanged(PlayState::Stopped));
                    }
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::Prev => {
                    if audio.position_ms.load(std::sync::atomic::Ordering::Relaxed) > 3500 {
                        last_known_pos_ms = 0;
                        audio.seek_ms(0);
                    } else if queue.step_prev().is_some() {
                        last_known_pos_ms = 0;
                        emit_queue(&all_tracks, &queue, &emit);
                        start_current_queue_track(
                            &db,
                            &all_tracks,
                            &queue,
                            &audio,
                            &cfg,
                            &ytdlp,
                            &mut cover_cache,
                            &thumb_lru,
                            &mut resolved_cache,
                            &job_tx,
                            &emit,
                            &mut play_guard,
                            &mut current_track,
                            &mut current_lyrics,
                            &mut last_active_lyric_line,
                        );
                    }
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::Seek(dur) => {
                    let ms = dur.as_millis() as u64;
                    last_known_pos_ms = ms as i64;
                    audio.seek_ms(ms);
                    let total = current_track.as_ref().and_then(|t| t.duration_ms).unwrap_or(0);
                    emit(Event::PositionChanged {
                        position_ms: ms as i64,
                        duration_ms: total,
                    });
                    if let Some(ref lyr) = current_lyrics {
                        let line = active_line_index(lyr, ms as i64);
                        if line != last_active_lyric_line {
                            last_active_lyric_line = line;
                            emit(Event::LyricsActiveLine(line));
                        }
                    }
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::SetVolume(v) => {
                    let vol = v.clamp(0.0, 1.0);
                    cfg.audio.volume = vol;
                    audio.set_volume(vol);
                    emit(Event::VolumeChanged { volume: vol, muted });
                    if cfg.audio.remember_device_profiles {
                        save_current_device_profile(&db, &devices, active_endpoint_id.as_deref(), &eq_presets, &eq_state, vol);
                    }
                }
                Command::ToggleMute => {
                    muted = !muted;
                    audio.set_muted(muted);
                    emit(Event::VolumeChanged {
                        volume: cfg.audio.volume,
                        muted,
                    });
                }
                Command::SetShuffle(s) => {
                    queue.set_shuffle(s);
                    emit(Event::PlaybackModesChanged {
                        shuffle: queue.shuffle(),
                        repeat: queue.repeat(),
                    });
                    emit_queue(&all_tracks, &queue, &emit);
                }
                Command::CycleRepeat => {
                    let rep = queue.cycle_repeat();
                    emit(Event::PlaybackModesChanged {
                        shuffle: queue.shuffle(),
                        repeat: rep,
                    });
                }
                Command::SetDevice(sel) => {
                    device_sel = sel.clone();
                    cfg.audio.device = match &sel {
                        DeviceSel::FollowWindowsDefault => "default".to_string(),
                        DeviceSel::Endpoint(id) => id.clone(),
                    };
                    let _ = cfg.save(&paths);
                    let target = match &sel {
                        DeviceSel::FollowWindowsDefault => resolve_default_device_id(),
                        DeviceSel::Endpoint(id) => Some(id.clone()),
                    };
                    emit(Event::DeviceSwitched {
                        active: None,
                        sel: device_sel.clone(),
                        switching: true,
                    });
                    audio.switch_device(target);
                }
                Command::SetDevicePreferences {
                    remember_profiles,
                    auto_switch,
                } => {
                    cfg.audio.remember_device_profiles = remember_profiles;
                    cfg.audio.auto_switch_device = auto_switch;
                    if let Some(ref aid) = active_endpoint_id {
                        if let Ok(Some(mut prof)) = db.get_device_profile(aid) {
                            prof.auto_switch = auto_switch;
                            let _ = db.upsert_device_profile(&prof);
                        } else if let Some(dev) = devices.iter().find(|d| &d.endpoint_id == aid) {
                            let _ = db.upsert_device_profile(&DeviceProfile {
                                endpoint_id: dev.endpoint_id.clone(),
                                friendly_name: dev.friendly_name.clone(),
                                eq_preset_id: None,
                                volume: Some(cfg.audio.volume),
                                auto_switch,
                                priority: 0,
                            });
                        }
                    }
                    let _ = cfg.save(&paths);
                    emit(Event::ConfigChanged(cfg.clone()));
                }
                Command::AddToQueue(ids) => {
                    queue.enqueue(ids);
                    emit_queue(&all_tracks, &queue, &emit);
                    emit(Event::Toast(ToastKind::Info, "Ditambahkan ke antrean".into()));
                }
                Command::PlayNext(ids) => {
                    queue.play_next(ids);
                    emit_queue(&all_tracks, &queue, &emit);
                    emit(Event::Toast(ToastKind::Info, "Dijadwalkan putar berikutnya".into()));
                }
                Command::ReorderQueue { from, to } => {
                    queue.reorder(from, to);
                    emit_queue(&all_tracks, &queue, &emit);
                }
                Command::RemoveFromQueue(idx) => {
                    queue.remove_at(idx);
                    emit_queue(&all_tracks, &queue, &emit);
                }
                Command::ClearQueue => {
                    queue.clear();
                    emit_queue(&all_tracks, &queue, &emit);
                }
                Command::PlayQueueIndex(idx) => {
                    if queue.set_current_index(idx).is_some() {
                        last_known_pos_ms = 0;
                        emit_queue(&all_tracks, &queue, &emit);
                        start_current_queue_track(
                            &db,
                            &all_tracks,
                            &queue,
                            &audio,
                            &cfg,
                            &ytdlp,
                            &mut cover_cache,
                            &thumb_lru,
                            &mut resolved_cache,
                            &job_tx,
                            &emit,
                            &mut play_guard,
                            &mut current_track,
                            &mut current_lyrics,
                            &mut last_active_lyric_line,
                        );
                        save_playback_session(
                            &db,
                            &queue,
                            current_track.as_ref(),
                            last_known_pos_ms,
                            selected_playlist,
                            library_filter,
                        );
                    }
                }
                Command::AddFolder(folder) => {
                    let _ = db.add_folder(&folder);
                    folders = db.list_folders().unwrap_or_default();
                    if let Some(ref mut w) = watcher {
                        w.sync_folders(&folders);
                    }
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                    job_tx.send_bg(WorkerJob::ScanFolders(folders.clone()));
                }
                Command::RemoveFolder(folder) => {
                    let _ = db.remove_folder(&folder);
                    folders = db.list_folders().unwrap_or_default();
                    if let Some(ref mut w) = watcher {
                        w.sync_folders(&folders);
                    }
                    if selected_folder
                        .as_deref()
                        .map(|sf| is_dir_inside_or_equal(sf, &folder))
                        .unwrap_or(false)
                    {
                        selected_folder = None;
                        let _ = db.set_session_val("last_folder_filter", "");
                    }
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                }
                Command::ScanLibrary => {
                    if !folders.is_empty() {
                        job_tx.send_bg(WorkerJob::ScanFolders(folders.clone()));
                    }
                }
                Command::SetSearchQuery(q) => {
                    search_query = q;
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                }
                Command::SetLibraryFilter(f) => {
                    library_filter = f;
                    selected_folder = None;
                    selected_playlist = None;
                    let _ = db.set_session_val("last_folder_filter", "");
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::SelectFolderFilter(folder_opt) => {
                    selected_folder = folder_opt;
                    selected_playlist = None;
                    library_filter = LibraryFilter::All;
                    let _ = db.set_session_val(
                        "last_folder_filter",
                        selected_folder.as_deref().unwrap_or(""),
                    );
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::SelectPlaylist(pid) => {
                    selected_playlist = pid;
                    if pid.is_some() {
                        selected_folder = None;
                        let _ = db.set_session_val("last_folder_filter", "");
                    }
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                Command::PlaylistOp(op) => {
                    handle_playlist_op(&db, op, &mut all_tracks, &mut selected_playlist, &emit);
                    if selected_playlist.is_some() {
                        selected_folder = None;
                        let _ = db.set_session_val("last_folder_filter", "");
                    }
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                }
                Command::AddTrackToPlaylist { track_id, playlist_id } => {
                    if db.add_tracks_to_playlist(playlist_id, &[track_id]).is_ok() {
                        let pl_name = db
                            .list_playlists()
                            .unwrap_or_default()
                            .into_iter()
                            .find(|p| p.id == playlist_id)
                            .map(|p| p.name)
                            .unwrap_or_else(|| "playlist".into());
                        emit(Event::PlaylistsSnapshot(db.list_playlists().unwrap_or_default()));
                        emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                        emit(Event::Toast(
                            ToastKind::Success,
                            format!("Ditambahkan ke \"{pl_name}\""),
                        ));
                    }
                }
                Command::RemoveTrackFromPlaylist {
                    playlist_id,
                    track_id,
                    position_hint,
                } => {
                    if let Ok(items) = db.get_playlist_track_ids(playlist_id) {
                        let pos = position_hint
                            .filter(|&p| search_query.is_empty() && library_filter == LibraryFilter::All && items.get(p) == Some(&track_id))
                            .or_else(|| items.iter().position(|&id| id == track_id));
                        if let Some(p) = pos {
                            if db.remove_playlist_item(playlist_id, p).is_ok() {
                                emit(Event::PlaylistsSnapshot(db.list_playlists().unwrap_or_default()));
                                emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                                emit(Event::Toast(ToastKind::Info, "Dihapus dari playlist".into()));
                            }
                        }
                    }
                }
                Command::DeleteTrack(tid) => {
                    let removed_title = all_tracks
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| t.title.clone())
                        .unwrap_or_else(|| "lagu".into());
                    let was_playing = current_track.as_ref().map(|t| t.id) == Some(tid);
                    let _ = db.delete_track(tid);
                    all_tracks = db.list_all_tracks().unwrap_or_default();
                    if queue.remove_track_id(tid) {
                        emit_queue(&all_tracks, &queue, &emit);
                    }
                    if was_playing {
                        play_guard.cancel_active();
                        audio.stop();
                        current_track = None;
                        current_lyrics = None;
                        last_active_lyric_line = None;
                        last_known_pos_ms = 0;
                        emit(Event::StateChanged(PlayState::Stopped));
                        emit(Event::PositionChanged {
                            position_ms: 0,
                            duration_ms: 0,
                        });
                        emit(Event::TrackChanged {
                            track: None,
                            cover_rgba: None,
                        });
                    }
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                    emit(Event::PlaylistsSnapshot(db.list_playlists().unwrap_or_default()));
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                    emit(Event::Toast(
                        ToastKind::Info,
                        format!("Dihapus dari daftar: {removed_title}"),
                    ));
                }
                Command::AddLink(raw) => match validate_stream_url(&raw) {
                    Ok(url) => {
                        emit(Event::StreamResolving(url.clone()));
                        job_tx.send_play(WorkerJob::AddLink(url));
                    }
                    Err(e) => {
                        emit(Event::Toast(ToastKind::Warning, e.to_string()));
                    }
                },
                Command::ConfirmAddPlaylistLinks { name, urls } => {
                    emit(Event::Toast(
                        ToastKind::Info,
                        format!("Menambahkan {} lagu ke playlist \"{name}\"...", urls.len()),
                    ));
                    job_tx.send_bg(WorkerJob::AddPlaylistLinks { name, urls });
                }
                Command::RecheckTrack(tid) => {
                    if let Some(t) = all_tracks.iter().find(|x| x.id == tid).cloned() {
                        job_tx.send_bg(WorkerJob::RecheckTrack(t));
                    }
                }
                Command::UpdateYtDlp => {
                    job_tx.send_bg(WorkerJob::CheckYtDlpUpdate { force: true });
                }
                Command::SetEq(st) => {
                    eq_state = st;
                    cfg.eq.enabled = eq_state.enabled;
                    cfg.eq.preset = eq_state.preset_name.clone();
                    cfg.eq.gains_db = eq_state.gains_db;
                    cfg.eq.manual_preamp_db = eq_state.manual_preamp_db;
                    cfg.eq.auto_preamp = eq_state.auto_preamp;
                    audio.set_eq(eq_state.clone());
                    let _ = cfg.save(&paths);
                    emit(Event::EqChanged {
                        state: eq_state.clone(),
                        presets: eq_presets.clone(),
                    });
                }
                Command::SelectEqPreset(name) => {
                    if let Some(p) = eq_presets.iter().find(|x| x.name == name).cloned() {
                        eq_state.preset_name = p.name;
                        eq_state.gains_db = p.gains_db;
                        eq_state.manual_preamp_db = p.preamp_db;
                        eq_state.enabled = eq_state.preset_name != "Flat" || eq_state.enabled;
                        cfg.eq.enabled = eq_state.enabled;
                        cfg.eq.preset = eq_state.preset_name.clone();
                        cfg.eq.gains_db = eq_state.gains_db;
                        audio.set_eq(eq_state.clone());
                        let _ = cfg.save(&paths);
                        emit(Event::EqChanged {
                            state: eq_state.clone(),
                            presets: eq_presets.clone(),
                        });
                        if cfg.audio.remember_device_profiles {
                            save_current_device_profile(&db, &devices, active_endpoint_id.as_deref(), &eq_presets, &eq_state, cfg.audio.volume);
                        }
                    }
                }
                Command::SaveEqPreset { name } => {
                    if let Ok(_) = db.save_eq_preset(&name, &eq_state.gains_db, eq_state.manual_preamp_db) {
                        eq_presets = db.list_eq_presets().unwrap_or_default();
                        eq_state.preset_name = name;
                        emit(Event::EqChanged {
                            state: eq_state.clone(),
                            presets: eq_presets.clone(),
                        });
                        emit(Event::Toast(ToastKind::Success, "Preset EQ disimpan".into()));
                    }
                }
                Command::SetCrossfade(dur) => {
                    let ms = (dur.as_millis() as u32).min(12_000);
                    cfg.audio.crossfade_ms = ms;
                    audio.set_crossfade_ms(ms);
                    let _ = cfg.save(&paths);
                    emit(Event::CrossfadeChanged(ms));
                }
                Command::SetSilenceTrim {
                    enabled,
                    threshold_db,
                    min_silence_ms,
                } => {
                    cfg.silence_trim.enabled = enabled;
                    cfg.silence_trim.threshold_db = threshold_db;
                    cfg.silence_trim.min_silence_ms = min_silence_ms;
                    audio.set_silence_trim(enabled, threshold_db, min_silence_ms);
                    let _ = cfg.save(&paths);
                    emit(Event::ConfigChanged(cfg.clone()));
                }
                Command::SetLyricsOffset { track_id, offset_ms } => {
                    let _ = db.set_lyrics_offset(track_id, offset_ms);
                    if let Some(ref mut lyr) = current_lyrics {
                        lyr.offset_ms = offset_ms;
                        emit(Event::LyricsReady {
                            track_id,
                            lyrics: Some(lyr.clone()),
                            status: format_lyrics_status(lyr),
                        });
                    }
                }
                Command::FetchLyricsManual(tid) => {
                    if let Some(t) = all_tracks.iter().find(|x| x.id == tid).cloned() {
                        let off = db.get_lyrics_offset(tid);
                        emit(Event::LyricsReady {
                            track_id: tid,
                            lyrics: None,
                            status: "Mencari lirik...".into(),
                        });
                        job_tx.send_bg(WorkerJob::FetchLyrics {
                            track: t,
                            allow_online: true,
                            save_sidecar: cfg.lyrics.save_sidecar,
                            user_offset_ms: off,
                        });
                    }
                }
                Command::SetLyricsConfig {
                    auto_fetch,
                    save_sidecar,
                } => {
                    cfg.lyrics.auto_fetch = auto_fetch;
                    cfg.lyrics.save_sidecar = save_sidecar;
                    let _ = cfg.save(&paths);
                    emit(Event::ConfigChanged(cfg.clone()));
                }
                Command::SetTheme(theme) => {
                    cfg.ui.theme = theme;
                    let _ = cfg.save(&paths);
                    emit(Event::ConfigChanged(cfg.clone()));
                }
                Command::SetVisualizerEnabled(enabled) => {
                    cfg.ui.visualizer_enabled = enabled;
                    let _ = cfg.save(&paths);
                    emit(Event::ConfigChanged(cfg.clone()));
                }
                Command::SetSleepTimer(mins) => {
                    sleep_deadline = mins.map(|m| Instant::now() + Duration::from_secs(m as u64 * 60));
                    sleep_last_tick_sec = None;
                    if mins.is_none() {
                        audio.set_volume(cfg.audio.volume);
                        emit(Event::SleepTimerTick { remaining_secs: None });
                    }
                }
            }
        }

        // 2. Audio engine events
        while let Ok(aev) = audio_rx.try_recv() {
            did_work = true;
            match aev {
                AudioEngineEvent::PositionMs {
                    track_id,
                    pos_ms,
                    duration_ms,
                } => {
                    if current_track.as_ref().map(|t| t.id) == Some(track_id) {
                        last_known_pos_ms = pos_ms;
                        if last_session_save.elapsed() >= Duration::from_secs(10) {
                            last_session_save = Instant::now();
                            save_playback_session(
                                &db,
                                &queue,
                                current_track.as_ref(),
                                last_known_pos_ms,
                                selected_playlist,
                                library_filter,
                            );
                        }
                    }
                    if ui_visible {
                        emit(Event::PositionChanged {
                            position_ms: pos_ms,
                            duration_ms,
                        });
                        if let Some(ref lyr) = current_lyrics {
                            if current_track.as_ref().map(|t| t.id) == Some(track_id) {
                                let line = active_line_index(lyr, pos_ms);
                                if line != last_active_lyric_line {
                                    last_active_lyric_line = line;
                                    emit(Event::LyricsActiveLine(line));
                                }
                            }
                        }
                    }
                }
                AudioEngineEvent::NeedNextDeckPreload(cur_id) => {
                    if current_track.as_ref().map(|t| t.id) == Some(cur_id) {
                        if let Some(next_idx) = queue.peek_next() {
                            if let Some(&next_id) = queue.items().get(next_idx) {
                                if next_id != cur_id {
                                    if let Some(nt) = all_tracks.iter().find(|t| t.id == next_id).cloned() {
                                        preload_track(
                                            &nt,
                                            &audio,
                                            &mut resolved_cache,
                                            &job_tx,
                                            &ytdlp,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                AudioEngineEvent::TrackFinished(finished_id) => {
                    let _ = db.increment_play_count(finished_id);
                    last_known_pos_ms = 0;
                    if queue.advance_next(false).is_some() {
                        emit_queue(&all_tracks, &queue, &emit);
                        if let Some(next_id) = queue.current_track() {
                            if let Some(t) = all_tracks.iter().find(|x| x.id == next_id).cloned() {
                                current_track = Some(t.clone());
                                let cov = load_track_cover(&t, &mut cover_cache, &thumb_lru, &job_tx);
                                emit(Event::TrackChanged {
                                    track: Some(t.clone()),
                                    cover_rgba: cov,
                                });
                                trigger_lyrics_load(&db, &t, &cfg, &job_tx, &emit, &mut current_lyrics);
                                last_active_lyric_line = None;
                            }
                        }
                    } else {
                        play_guard.cancel_active();
                        emit(Event::StateChanged(PlayState::Stopped));
                    }
                    save_playback_session(
                        &db,
                        &queue,
                        current_track.as_ref(),
                        last_known_pos_ms,
                        selected_playlist,
                        library_filter,
                    );
                }
                AudioEngineEvent::StreamSilenceDetected(_tid) => {
                    emit(Event::Toast(
                        ToastKind::Info,
                        "Hening panjang terdeteksi di akhir stream, lanjut lagu berikutnya".into(),
                    ));
                }
                AudioEngineEvent::DeviceLost => {
                    let fallback = resolve_default_device_id();
                    audio.switch_device(fallback);
                    emit(Event::Toast(
                        ToastKind::Warning,
                        "Perangkat output terputus, beralih ke default Windows".into(),
                    ));
                }
                AudioEngineEvent::DeviceSwitched { endpoint_id } => {
                    active_endpoint_id = Some(endpoint_id.clone());
                    devices = enumerate_render_devices(Some(&endpoint_id));
                    let active_dev = devices
                        .iter()
                        .find(|d| d.endpoint_id == endpoint_id)
                        .cloned();
                    emit(Event::DevicesChanged(devices.clone()));
                    emit(Event::DeviceSwitched {
                        active: active_dev,
                        sel: device_sel.clone(),
                        switching: false,
                    });
                    if cfg.audio.remember_device_profiles {
                        apply_device_profile(
                            &db,
                            &endpoint_id,
                            &eq_presets,
                            &mut eq_state,
                            &mut cfg,
                            &audio,
                            &emit,
                        );
                    }
                }
                AudioEngineEvent::Error(msg) => {
                    emit(Event::Toast(ToastKind::Error, msg));
                }
            }
        }

        // 3. Windows audio topology hot-plug events
        while let Ok(dev_ev) = dev_rx.try_recv() {
            did_work = true;
            match dev_ev {
                DeviceEvent::TopologyChanged => {
                    let old_ids: std::collections::HashSet<String> =
                        devices.iter().map(|d| d.endpoint_id.clone()).collect();
                    devices = enumerate_render_devices(active_endpoint_id.as_deref());
                    emit(Event::DevicesChanged(devices.clone()));
                    // Auto-switch if newly plugged device has auto_switch profile enabled
                    if cfg.audio.auto_switch_device {
                        for d in &devices {
                            if !old_ids.contains(&d.endpoint_id) {
                                if let Ok(Some(prof)) = db.get_device_profile(&d.endpoint_id) {
                                    if prof.auto_switch {
                                        device_sel = DeviceSel::Endpoint(d.endpoint_id.clone());
                                        audio.switch_device(Some(d.endpoint_id.clone()));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                DeviceEvent::DefaultChanged(new_def) => {
                    devices = enumerate_render_devices(active_endpoint_id.as_deref());
                    emit(Event::DevicesChanged(devices.clone()));
                    if device_sel == DeviceSel::FollowWindowsDefault {
                        audio.switch_device(Some(new_def));
                    }
                }
            }
        }

        // 4. Worker messages
        while let Ok(msg) = int_rx.try_recv() {
            did_work = true;
            match msg {
                InternalMsg::FolderFilesChanged => {
                    job_tx.send_bg(WorkerJob::ScanFolders(folders.clone()));
                }
                InternalMsg::WorkerScanDone { added, removed } => {
                    all_tracks = db.list_all_tracks().unwrap_or_default();
                    if let Some(ref sf) = selected_folder {
                        let sf_key = normalize_dir_key(Path::new(sf));
                        let still_exists = build_folder_filters(&folders, &all_tracks)
                            .iter()
                            .any(|f| normalize_dir_key(Path::new(&f.path)) == sf_key);
                        if !still_exists {
                            selected_folder = None;
                            let _ = db.set_session_val("last_folder_filter", "");
                        }
                    }
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                    if added > 0 || removed > 0 {
                        emit(Event::Toast(
                            ToastKind::Info,
                            format!("Library diperbarui ({added} ditambah/diperbarui, {removed} dihapus)"),
                        ));
                    }
                    // Queue silence analysis for unanalyzed local tracks
                    for t in &all_tracks {
                        if t.kind == TrackKind::Local && t.trim_end_ms.is_none() && t.duration_ms.unwrap_or(0) > 5000 {
                            job_tx.send_bg(WorkerJob::AnalyzeSilence(t.clone()));
                        }
                    }
                }
                InternalMsg::WorkerSilenceDone {
                    track_id,
                    trim_end_ms,
                    trim_key,
                } => {
                    let _ = db.set_trim_end(track_id, trim_end_ms, &trim_key);
                    if let Some(t) = all_tracks.iter_mut().find(|x| x.id == track_id) {
                        t.trim_end_ms = Some(trim_end_ms);
                    }
                }
                InternalMsg::WorkerYtDlpStatus(st) => {
                    if matches!(st, YtDlpStatus::Ready { .. }) {
                        // Recheck previously unavailable streams once after update
                        for t in db.list_unavailable_streams().unwrap_or_default() {
                            job_tx.send_bg(WorkerJob::RecheckTrack(t));
                        }
                    }
                    emit(Event::YtDlpStatus(st));
                }
                InternalMsg::WorkerLinkAddedSingle { track, resolved } => {
                    if let Ok(id) = db.upsert_stream_track(&track) {
                        cache_resolved_stream(&db, &mut resolved_cache, id, resolved);
                        all_tracks = db.list_all_tracks().unwrap_or_default();
                        emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                        emit(Event::Toast(
                            ToastKind::Success,
                            format!("Ditambahkan: {}", track.title),
                        ));
                    }
                }
                InternalMsg::WorkerLinkPlaylistPreview { title, urls } => {
                    emit(Event::PendingPlaylistConfirmation { title, urls });
                }
                InternalMsg::WorkerLinkError(msg) => {
                    emit(Event::Toast(ToastKind::Error, msg));
                }
                InternalMsg::WorkerPlaylistLinksAdded {
                    playlist_id,
                    count,
                    resolved_items,
                } => {
                    for (tid, res) in resolved_items {
                        cache_resolved_stream(&db, &mut resolved_cache, tid, res);
                    }
                    all_tracks = db.list_all_tracks().unwrap_or_default();
                    selected_playlist = Some(playlist_id);
                    selected_folder = None;
                    let _ = db.set_session_val("last_folder_filter", "");
                    emit(Event::PlaylistsSnapshot(db.list_playlists().unwrap_or_default()));
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                    emit(Event::Toast(
                        ToastKind::Success,
                        format!("{count} lagu stream ditambahkan ke playlist"),
                    ));
                }
                InternalMsg::WorkerPrewarmReady { track_id, resolved } => {
                    cache_resolved_stream(&db, &mut resolved_cache, track_id, resolved);
                }
                InternalMsg::WorkerStreamReady {
                    track,
                    resolved,
                    source,
                    start_ms,
                    as_preload,
                    req_gen,
                } => {
                    consecutive_ambiguous_failures = 0;
                    consecutive_skips = 0;
                    emit(Event::StreamHealthChanged {
                        state: StreamHealthState::Ok,
                        message: None,
                    });
                    let ext = resolved.ext.clone();
                    cache_resolved_stream(&db, &mut resolved_cache, track.id, resolved);
                    let input = AudioSourceInput::StreamSource {
                        track: track.clone(),
                        source: Box::new(source),
                        ext_hint: ext,
                    };
                    if as_preload {
                        let still_next = queue
                            .peek_next()
                            .and_then(|idx| queue.items().get(idx).copied())
                            == Some(track.id);
                        if still_next {
                            audio.preload_next(input);
                        }
                    } else if play_guard.complete_if_current(track.id, req_gen)
                        && current_track.as_ref().map(|t| t.id) == Some(track.id)
                    {
                        audio.load_immediate_at(input, start_ms);
                        emit(Event::StateChanged(PlayState::Playing));
                    }
                }
                InternalMsg::WorkerStreamOpenError {
                    track_id,
                    err,
                    as_preload,
                    req_gen,
                } => {
                    resolved_cache.remove(&track_id);
                    let _ = db.delete_stream_url_cache(track_id);
                    if as_preload {
                        emit(Event::Toast(ToastKind::Error, format!("Gagal buka stream: {err}")));
                    } else if play_guard.fail_if_current(track_id, req_gen) {
                        emit(Event::Toast(ToastKind::Error, format!("Gagal buka stream: {err}")));
                        if current_track.as_ref().map(|t| t.id) == Some(track_id) {
                            emit(Event::StateChanged(PlayState::Stopped));
                        }
                    }
                }
                InternalMsg::WorkerStreamFailed {
                    track_id,
                    title,
                    err,
                    as_preload,
                    req_gen,
                } => {
                    resolved_cache.remove(&track_id);
                    let _ = db.delete_stream_url_cache(track_id);
                    if !as_preload && !play_guard.fail_if_current(track_id, req_gen) {
                        continue;
                    }
                    match err {
                        StreamErrorKind::UnavailablePermanent(reason) => {
                            let _ = db.set_track_availability(track_id, Availability::Unavailable, Some(&reason));
                            if let Some(t) = all_tracks.iter_mut().find(|x| x.id == track_id) {
                                t.availability = Availability::Unavailable;
                                t.unavailable_reason = Some(reason.clone());
                            }
                            emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                            emit(Event::TrackSkipped {
                                id: track_id,
                                title: title.clone(),
                                reason: reason.clone(),
                            });
                            emit(Event::Toast(
                                ToastKind::Warning,
                                format!("Dilewati ({reason}): {title}"),
                            ));
                            if !as_preload {
                                consecutive_skips += 1;
                                if consecutive_skips < 10 && queue.advance_next(true).is_some() {
                                    emit_queue(&all_tracks, &queue, &emit);
                                    start_current_queue_track(
                                        &db,
                                        &all_tracks,
                                        &queue,
                                        &audio,
                                        &cfg,
                                        &ytdlp,
                                        &mut cover_cache,
                                        &thumb_lru,
                                        &mut resolved_cache,
                                        &job_tx,
                                        &emit,
                                        &mut play_guard,
                                        &mut current_track,
                                        &mut current_lyrics,
                                        &mut last_active_lyric_line,
                                    );
                                } else {
                                    audio.stop();
                                    emit(Event::StateChanged(PlayState::Stopped));
                                }
                            }
                        }
                        StreamErrorKind::Transient(reason) => {
                            emit(Event::Toast(
                                ToastKind::Warning,
                                format!("Offline / coba lagi: {reason}"),
                            ));
                            if !as_preload {
                                audio.set_playing(false);
                                emit(Event::StateChanged(PlayState::Paused));
                            }
                        }
                        StreamErrorKind::Ambiguous(reason) | StreamErrorKind::ToolBroken(reason) => {
                            consecutive_ambiguous_failures += 1;
                            if consecutive_ambiguous_failures >= 3 {
                                emit(Event::StreamHealthChanged {
                                    state: StreamHealthState::Degraded,
                                    message: Some(format!("Streaming bermasalah ({reason}). Coba perbarui yt-dlp.")),
                                });
                                if !as_preload {
                                    audio.stop();
                                    emit(Event::StateChanged(PlayState::Stopped));
                                }
                            } else if !as_preload {
                                emit(Event::Toast(ToastKind::Error, reason));
                                if queue.advance_next(true).is_some() {
                                    emit_queue(&all_tracks, &queue, &emit);
                                    start_current_queue_track(
                                        &db,
                                        &all_tracks,
                                        &queue,
                                        &audio,
                                        &cfg,
                                        &ytdlp,
                                        &mut cover_cache,
                                        &thumb_lru,
                                        &mut resolved_cache,
                                        &job_tx,
                                        &emit,
                                        &mut play_guard,
                                        &mut current_track,
                                        &mut current_lyrics,
                                        &mut last_active_lyric_line,
                                    );
                                }
                            }
                        }
                    }
                }
                InternalMsg::WorkerTrackRechecked {
                    track_id,
                    ok,
                    reason,
                } => {
                    let avail = if ok {
                        Availability::Ok
                    } else {
                        Availability::Unavailable
                    };
                    let _ = db.set_track_availability(track_id, avail, reason.as_deref());
                    if let Some(t) = all_tracks.iter_mut().find(|x| x.id == track_id) {
                        t.availability = avail;
                        t.unavailable_reason = reason;
                    }
                    emit_library_view(&db, &all_tracks, &folders, &search_query, library_filter, selected_folder.as_deref(), selected_playlist, &emit);
                }
                InternalMsg::WorkerLyricsReady {
                    track_id,
                    lyrics,
                    status,
                    cache_in_db,
                } => {
                    if cache_in_db {
                        if let Some(ref lyr) = lyrics {
                            let _ = db.save_lyrics_cache(
                                track_id,
                                Some(lyr.kind),
                                lyr.source,
                                Some(&lyr.raw_text),
                                lyr.offset_ms,
                            );
                        } else {
                            let _ = db.save_lyrics_cache(track_id, None, LyricsSource::Lrclib, None, 0);
                        }
                    }
                    if current_track.as_ref().map(|t| t.id) == Some(track_id) {
                        current_lyrics = lyrics.clone();
                        last_active_lyric_line = None;
                        emit(Event::LyricsReady {
                            track_id,
                            lyrics,
                            status,
                        });
                    }
                }
                InternalMsg::WorkerCoverReady {
                    track_id,
                    width,
                    height,
                    rgba,
                } => {
                    if thumb_lru.len() >= 20 {
                        thumb_lru.pop_back();
                    }
                    thumb_lru.push_front((track_id, (width, height, rgba.clone())));
                    if current_track.as_ref().map(|t| t.id) == Some(track_id) {
                        emit(Event::TrackChanged {
                            track: current_track.clone(),
                            cover_rgba: Some((width, height, rgba)),
                        });
                    }
                }
            }
        }

        // 5. Sleep timer check (10s fade-out)
        if let Some(deadline) = sleep_deadline {
            let now = Instant::now();
            if now >= deadline {
                sleep_deadline = None;
                sleep_last_tick_sec = None;
                audio.set_playing(false);
                audio.set_volume(cfg.audio.volume);
                emit(Event::StateChanged(PlayState::Paused));
                emit(Event::SleepTimerTick { remaining_secs: None });
                emit(Event::Toast(ToastKind::Info, "Sleep timer selesai — pemutaran dijeda".into()));
            } else {
                let rem = (deadline - now).as_secs();
                if rem <= 10 {
                    let fade_factor = (rem as f32 / 10.0).clamp(0.0, 1.0);
                    audio.set_volume(cfg.audio.volume * fade_factor);
                }
                if sleep_last_tick_sec != Some(rem) {
                    sleep_last_tick_sec = Some(rem);
                    emit(Event::SleepTimerTick {
                        remaining_secs: Some(rem),
                    });
                }
            }
        }

        if !did_work {
            thread::sleep(Duration::from_millis(16));
        }
    }
}

fn open_stream_and_send(
    yt: &Arc<YtDlpManager>,
    tx: &Sender<InternalMsg>,
    active_play_gen: &Arc<AtomicU64>,
    track: TrackInfo,
    resolved: ResolvedStream,
    start_ms: u64,
    as_preload: bool,
    req_gen: u64,
) {
    if !as_preload && req_gen != active_play_gen.load(Ordering::SeqCst) {
        return;
    }
    let ytdlp_c = yt.clone();
    let url_c = resolved.page_url.clone();
    let re_resolve: ReResolveFn = Arc::new(move || {
        ytdlp_c
            .resolve_single(&url_c)
            .map_err(|e| e.to_string())
    });
    match HttpRangeSource::open(&resolved, Some(re_resolve)) {
        Ok(source) => {
            if !as_preload && req_gen != active_play_gen.load(Ordering::SeqCst) {
                return;
            }
            let _ = tx.send(InternalMsg::WorkerStreamReady {
                track,
                resolved,
                source,
                start_ms,
                as_preload,
                req_gen,
            });
        }
        Err(err) => {
            let _ = tx.send(InternalMsg::WorkerStreamOpenError {
                track_id: track.id,
                err,
                as_preload,
                req_gen,
            });
        }
    }
}

fn spawn_workers(
    play_rx: Receiver<WorkerJob>,
    bg_rx: Receiver<WorkerJob>,
    int_tx: Sender<InternalMsg>,
    ytdlp: Arc<YtDlpManager>,
    silence_cfg: oplos_core::config::SilenceTrimConfig,
    active_play_gen: Arc<AtomicU64>,
) {
    let play_busy = Arc::new(AtomicBool::new(false));

    // Dedicated playback worker: never blocked by folder scans, silence analysis, or pre-warm
    {
        let tx = int_tx.clone();
        let yt = ytdlp.clone();
        let sc = silence_cfg.clone();
        let play_gen = active_play_gen.clone();
        let busy = play_busy.clone();
        thread::Builder::new()
            .name("oplos-play-worker".into())
            .spawn(move || {
                while let Ok(job) = play_rx.recv() {
                    let _guard = BusyFlagGuard(busy.clone());
                    busy.store(true, Ordering::Release);
                    execute_worker_job(job, &None, &tx, &yt, &sc, &play_gen, &busy);
                }
            })
            .ok();
    }

    let shared_bg_rx = Arc::new(std::sync::Mutex::new(bg_rx));
    for idx in 0..2 {
        let rx = shared_bg_rx.clone();
        let tx = int_tx.clone();
        let yt = ytdlp.clone();
        let sc = silence_cfg.clone();
        let play_gen = active_play_gen.clone();
        let busy = play_busy.clone();
        thread::Builder::new()
            .name(format!("oplos-worker-{idx}"))
            .spawn(move || {
                oplos_platform::set_current_thread_below_normal();
                // Worker-owned DB connection for writing scan/playlist results safely in WAL mode
                let paths = AppPaths::discover();
                let worker_db = LibraryDb::open(&paths.db_file).ok();

                loop {
                    let job = {
                        let guard = rx.lock().unwrap();
                        guard.recv()
                    };
                    let Ok(job) = job else { break };
                    execute_worker_job(job, &worker_db, &tx, &yt, &sc, &play_gen, &busy);
                }
            })
            .ok();
    }
}

fn execute_worker_job(
    job: WorkerJob,
    worker_db: &Option<LibraryDb>,
    tx: &Sender<InternalMsg>,
    yt: &Arc<YtDlpManager>,
    sc: &oplos_core::config::SilenceTrimConfig,
    play_gen: &Arc<AtomicU64>,
    play_busy: &Arc<AtomicBool>,
) {
    match job {
        WorkerJob::ScanFolders(folders) => {
            if let Some(db) = worker_db {
                if let Ok((added, removed)) = scan_folders(db, &folders) {
                    let _ = tx.send(InternalMsg::WorkerScanDone { added, removed });
                }
            }
        }
        WorkerJob::AnalyzeSilence(track) => {
            if let (Some(path_str), Some(dur)) = (track.path.as_deref(), track.duration_ms) {
                if let Some(trim_end) = analyze_tail_silence(Path::new(path_str), dur, sc) {
                    let key = format!(
                        "{}:{}",
                        track.file_size.unwrap_or(0),
                        track.file_mtime.unwrap_or(0)
                    );
                    let _ = tx.send(InternalMsg::WorkerSilenceDone {
                        track_id: track.id,
                        trim_end_ms: trim_end,
                        trim_key: key,
                    });
                }
            }
        }
        WorkerJob::CheckYtDlpUpdate { force } => {
            let _ = tx.send(InternalMsg::WorkerYtDlpStatus(YtDlpStatus::Checking));
            let res = yt.ensure_and_check_update(force);
            let rt = yt
                .find_js_runtime()
                .map(|(n, _)| n)
                .unwrap_or_else(|| "tidak ada".into());
            match res {
                Ok((ver, _)) => {
                    let _ = tx.send(InternalMsg::WorkerYtDlpStatus(YtDlpStatus::Ready {
                        version: ver,
                        js_runtime: rt,
                    }));
                }
                Err(e) => {
                    if let Some(ver) = yt.get_version() {
                        let _ = tx.send(InternalMsg::WorkerYtDlpStatus(YtDlpStatus::Ready {
                            version: ver,
                            js_runtime: rt,
                        }));
                    } else {
                        let _ = tx.send(InternalMsg::WorkerYtDlpStatus(YtDlpStatus::Error(e)));
                    }
                }
            }
        }
        WorkerJob::AddLink(url) => {
            if looks_like_playlist(&url) {
                match yt.resolve_playlist(&url) {
                    Ok(preview) if preview.entries.len() > 1 => {
                        let _ = tx.send(InternalMsg::WorkerLinkPlaylistPreview {
                            title: preview.title,
                            urls: preview.entries,
                        });
                        return;
                    }
                    _ => {}
                }
            }
            match yt.resolve_single(&url) {
                Ok(res) => {
                    let platform = detect_platform(&res.page_url, res.extractor.as_deref());
                    let track = TrackInfo {
                        id: 0,
                        kind: TrackKind::Stream,
                        path: None,
                        file_size: None,
                        file_mtime: None,
                        source_url: Some(res.page_url.clone()),
                        extractor: Some(platform.chip_label().to_ascii_lowercase()),
                        remote_id: res.remote_id.clone(),
                        thumb_url: res.thumb_url.clone(),
                        title: res.title.clone(),
                        artist: res.artist.clone(),
                        album: res.album.clone(),
                        album_artist: None,
                        track_no: None,
                        disc_no: None,
                        year: None,
                        genre: None,
                        duration_ms: res.duration_ms,
                        format: res.ext.as_deref().map(|s| s.to_ascii_uppercase()),
                        sample_rate: None,
                        channels: None,
                        bit_depth: None,
                        bitrate_kbps: None,
                        availability: Availability::Ok,
                        unavailable_reason: None,
                        trim_end_ms: None,
                        play_count: 0,
                    };
                    let _ = tx.send(InternalMsg::WorkerLinkAddedSingle {
                        track,
                        resolved: res,
                    });
                }
                Err(e) => {
                    let _ = tx.send(InternalMsg::WorkerLinkError(e.to_string()));
                }
            }
        }
        WorkerJob::AddPlaylistLinks { name, urls } => {
            if let Some(db) = worker_db {
                if let Ok(pl_id) = db.create_playlist(&name) {
                    let mut ids = Vec::new();
                    let mut resolved_items = Vec::new();
                    for u in &urls {
                        if let Ok(res) = yt.resolve_single(u) {
                            let platform = detect_platform(&res.page_url, res.extractor.as_deref());
                            let t = TrackInfo {
                                id: 0,
                                kind: TrackKind::Stream,
                                path: None,
                                file_size: None,
                                file_mtime: None,
                                source_url: Some(res.page_url.clone()),
                                extractor: Some(platform.chip_label().to_ascii_lowercase()),
                                remote_id: res.remote_id.clone(),
                                thumb_url: res.thumb_url.clone(),
                                title: res.title.clone(),
                                artist: res.artist.clone(),
                                album: res.album.clone(),
                                album_artist: None,
                                track_no: None,
                                disc_no: None,
                                year: None,
                                genre: None,
                                duration_ms: res.duration_ms,
                                format: res.ext.as_deref().map(|s| s.to_ascii_uppercase()),
                                sample_rate: None,
                                channels: None,
                                bit_depth: None,
                                bitrate_kbps: None,
                                availability: Availability::Ok,
                                unavailable_reason: None,
                                trim_end_ms: None,
                                play_count: 0,
                            };
                            if let Ok(tid) = db.upsert_stream_track(&t) {
                                ids.push(tid);
                                resolved_items.push((tid, res));
                            }
                        }
                    }
                    let count = ids.len();
                    let _ = db.add_tracks_to_playlist(pl_id, &ids);
                    let _ = tx.send(InternalMsg::WorkerPlaylistLinksAdded {
                        playlist_id: pl_id,
                        count,
                        resolved_items,
                    });
                }
            }
        }
        WorkerJob::ResolveAndPlay { track, start_ms, as_preload, req_gen } => {
            if !as_preload && req_gen != play_gen.load(Ordering::SeqCst) {
                return;
            }
            let url = track.source_url.as_deref().unwrap_or_default();
            match yt.resolve_single(url) {
                Ok(resolved) => {
                    open_stream_and_send(
                        yt,
                        tx,
                        play_gen,
                        track,
                        resolved,
                        start_ms,
                        as_preload,
                        req_gen,
                    );
                }
                Err(err) => {
                    let _ = tx.send(InternalMsg::WorkerStreamFailed {
                        track_id: track.id,
                        title: track.title,
                        err,
                        as_preload,
                        req_gen,
                    });
                }
            }
        }
        WorkerJob::OpenCachedStream {
            track,
            resolved,
            start_ms,
            as_preload,
            req_gen,
        } => {
            open_stream_and_send(
                yt,
                tx,
                play_gen,
                track,
                resolved,
                start_ms,
                as_preload,
                req_gen,
            );
        }
        WorkerJob::RecheckTrack(track) => {
            let url = track.source_url.as_deref().unwrap_or_default();
            match yt.resolve_single(url) {
                Ok(_) => {
                    let _ = tx.send(InternalMsg::WorkerTrackRechecked {
                        track_id: track.id,
                        ok: true,
                        reason: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(InternalMsg::WorkerTrackRechecked {
                        track_id: track.id,
                        ok: false,
                        reason: Some(e.to_string()),
                    });
                }
            }
        }
        WorkerJob::FetchLyrics {
            track,
            allow_online,
            save_sidecar,
            user_offset_ms,
        } => {
            if !allow_online {
                let _ = tx.send(InternalMsg::WorkerLyricsReady {
                    track_id: track.id,
                    lyrics: None,
                    status: "Lirik tidak ditemukan (offline)".into(),
                    cache_in_db: false,
                });
                return;
            }
            match fetch_lrclib(&track, user_offset_ms) {
                Ok(Some(lyr)) => {
                    if save_sidecar && track.kind == TrackKind::Local && lyr.kind == LyricsKind::Synced {
                        if let Some(p) = &track.path {
                            let _ = save_sidecar_lrc(Path::new(p), &lyr.raw_text);
                        }
                    }
                    let status = format_lyrics_status(&lyr);
                    let _ = tx.send(InternalMsg::WorkerLyricsReady {
                        track_id: track.id,
                        lyrics: Some(lyr),
                        status,
                        cache_in_db: true,
                    });
                }
                Ok(None) => {
                    let _ = tx.send(InternalMsg::WorkerLyricsReady {
                        track_id: track.id,
                        lyrics: None,
                        status: "Lirik tidak ditemukan".into(),
                        cache_in_db: true,
                    });
                }
                Err(_) => {
                    let _ = tx.send(InternalMsg::WorkerLyricsReady {
                        track_id: track.id,
                        lyrics: None,
                        status: "Offline — gagal mengambil lirik".into(),
                        cache_in_db: false,
                    });
                }
            }
        }
        WorkerJob::FetchStreamCover { track_id, thumb_url } => {
            if let Some(bytes) = fetch_small_bytes(&thumb_url, 2 * 1024 * 1024) {
                if let Some(img) = decode_and_downscale(&bytes) {
                    let _ = tx.send(InternalMsg::WorkerCoverReady {
                        track_id,
                        width: img.width,
                        height: img.height,
                        rgba: img.rgba,
                    });
                }
            }
        }
        WorkerJob::PrewarmStreams(tracks) => {
            for track in tracks {
                // Yield gently if user initiated interactive playback
                let mut wait_tries = 0;
                while play_busy.load(Ordering::Acquire) && wait_tries < 4 {
                    thread::sleep(Duration::from_millis(800));
                    wait_tries += 1;
                }
                if play_busy.load(Ordering::Acquire) {
                    continue;
                }
                let Some(url) = track.source_url.as_deref() else { continue };
                if let Ok(resolved) = yt.resolve_single(url) {
                    let _ = tx.send(InternalMsg::WorkerPrewarmReady {
                        track_id: track.id,
                        resolved,
                    });
                }
                // Space out background resolutions so CPU/network stays smooth during gaming
                thread::sleep(Duration::from_millis(1200));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_current_queue_track(
    db: &LibraryDb,
    all_tracks: &[TrackInfo],
    queue: &PlayQueue,
    audio: &AudioEngineHandle,
    cfg: &AppConfig,
    ytdlp: &Arc<YtDlpManager>,
    cover_cache: &mut CoverCache,
    thumb_lru: &VecDeque<(TrackId, (u32, u32, Vec<u8>))>,
    resolved_cache: &mut HashMap<TrackId, CachedResolved>,
    job_tx: &WorkerDispatch,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
    play_guard: &mut PlaybackRequestGuard,
    current_track: &mut Option<TrackInfo>,
    current_lyrics: &mut Option<Lyrics>,
    last_active_line: &mut Option<usize>,
) {
    start_current_queue_track_at(
        db,
        all_tracks,
        queue,
        audio,
        cfg,
        ytdlp,
        cover_cache,
        thumb_lru,
        resolved_cache,
        job_tx,
        emit,
        play_guard,
        current_track,
        current_lyrics,
        last_active_line,
        0,
    );
}

#[allow(clippy::too_many_arguments)]
fn start_current_queue_track_at(
    db: &LibraryDb,
    all_tracks: &[TrackInfo],
    queue: &PlayQueue,
    audio: &AudioEngineHandle,
    cfg: &AppConfig,
    _ytdlp: &Arc<YtDlpManager>,
    cover_cache: &mut CoverCache,
    thumb_lru: &VecDeque<(TrackId, (u32, u32, Vec<u8>))>,
    resolved_cache: &mut HashMap<TrackId, CachedResolved>,
    job_tx: &WorkerDispatch,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
    play_guard: &mut PlaybackRequestGuard,
    current_track: &mut Option<TrackInfo>,
    current_lyrics: &mut Option<Lyrics>,
    last_active_line: &mut Option<usize>,
    start_ms: u64,
) {
    let Some(tid) = queue.current_track() else {
        return;
    };
    let Some(track) = all_tracks.iter().find(|t| t.id == tid).cloned() else {
        return;
    };

    *current_track = Some(track.clone());
    *last_active_line = None;
    let cov = load_track_cover(&track, cover_cache, thumb_lru, job_tx);
    emit(Event::TrackChanged {
        track: Some(track.clone()),
        cover_rgba: cov,
    });
    trigger_lyrics_load(db, &track, cfg, job_tx, emit, current_lyrics);

    if start_ms > 0 {
        emit(Event::PositionChanged {
            position_ms: start_ms as i64,
            duration_ms: track.duration_ms.unwrap_or(0),
        });
        if let Some(lyr) = current_lyrics.as_ref() {
            let line = active_line_index(lyr, start_ms as i64);
            if line.is_some() {
                *last_active_line = line;
                emit(Event::LyricsActiveLine(line));
            }
        }
    }

    match track.kind {
        TrackKind::Local => {
            play_guard.cancel_active();
            let p = track.path.as_deref().unwrap_or_default();
            if !Path::new(p).exists() {
                emit(Event::Toast(ToastKind::Error, "File lokal tidak ditemukan".into()));
                return;
            }
            audio.load_immediate_at(AudioSourceInput::LocalFile { track }, start_ms);
            emit(Event::StateChanged(PlayState::Playing));
        }
        TrackKind::Stream => {
            let req_gen = play_guard.next_gen(Some(track.id));
            if let Some(cached) = resolved_cache.get(&track.id) {
                if cached.expires_at > Instant::now() {
                    emit(Event::StateChanged(PlayState::Buffering));
                    job_tx.send_play(WorkerJob::OpenCachedStream {
                        track,
                        resolved: cached.stream.clone(),
                        start_ms,
                        as_preload: false,
                        req_gen,
                    });
                    return;
                }
            }
            emit(Event::StateChanged(PlayState::Buffering));
            job_tx.send_play(WorkerJob::ResolveAndPlay {
                track,
                start_ms,
                as_preload: false,
                req_gen,
            });
        }
    }
}

fn preload_track(
    track: &TrackInfo,
    audio: &AudioEngineHandle,
    resolved_cache: &mut HashMap<TrackId, CachedResolved>,
    job_tx: &WorkerDispatch,
    _ytdlp: &Arc<YtDlpManager>,
) {
    match track.kind {
        TrackKind::Local => {
            if track.path.as_deref().map(|p| Path::new(p).exists()).unwrap_or(false) {
                audio.preload_next(AudioSourceInput::LocalFile {
                    track: track.clone(),
                });
            }
        }
        TrackKind::Stream => {
            if let Some(cached) = resolved_cache.get(&track.id) {
                if cached.expires_at > Instant::now() {
                    job_tx.send_bg(WorkerJob::OpenCachedStream {
                        track: track.clone(),
                        resolved: cached.stream.clone(),
                        start_ms: 0,
                        as_preload: true,
                        req_gen: 0,
                    });
                    return;
                }
            }
            job_tx.send_bg(WorkerJob::ResolveAndPlay {
                track: track.clone(),
                start_ms: 0,
                as_preload: true,
                req_gen: 0,
            });
        }
    }
}

fn load_track_cover(
    track: &TrackInfo,
    cover_cache: &mut CoverCache,
    thumb_lru: &VecDeque<(TrackId, (u32, u32, Vec<u8>))>,
    job_tx: &WorkerDispatch,
) -> Option<(u32, u32, Vec<u8>)> {
    match track.kind {
        TrackKind::Local => {
            let path = track.path.as_deref()?;
            let img = cover_cache.get_or_load_local(path)?;
            Some((img.width, img.height, img.rgba))
        }
        TrackKind::Stream => {
            if let Some((_, cov)) = thumb_lru.iter().find(|(id, _)| *id == track.id) {
                return Some(cov.clone());
            }
            if let Some(ref url) = track.thumb_url {
                job_tx.send_bg(WorkerJob::FetchStreamCover {
                    track_id: track.id,
                    thumb_url: url.clone(),
                });
            }
            None
        }
    }
}

fn trigger_lyrics_load(
    db: &LibraryDb,
    track: &TrackInfo,
    cfg: &AppConfig,
    job_tx: &WorkerDispatch,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
    current_lyrics: &mut Option<Lyrics>,
) {
    let offset = db.get_lyrics_offset(track.id);
    if track.kind == TrackKind::Local {
        if let Some(p) = track.path.as_deref() {
            let path = Path::new(p);
            if let Some(lyr) = read_sidecar_lyrics(path, offset) {
                let status = format_lyrics_status(&lyr);
                *current_lyrics = Some(lyr.clone());
                emit(Event::LyricsReady {
                    track_id: track.id,
                    lyrics: Some(lyr),
                    status,
                });
                return;
            }
            if let Some(lyr) = read_embedded_lyrics(path, offset) {
                let status = format_lyrics_status(&lyr);
                *current_lyrics = Some(lyr.clone());
                emit(Event::LyricsReady {
                    track_id: track.id,
                    lyrics: Some(lyr),
                    status,
                });
                return;
            }
        }
    }

    if let Ok(Some((Some(cached), off, _))) = db.get_cached_lyrics(track.id) {
        let mut lyr = parse_lrc(&cached.raw_text, cached.source, off);
        lyr.kind = cached.kind;
        let status = format_lyrics_status(&lyr);
        *current_lyrics = Some(lyr.clone());
        emit(Event::LyricsReady {
            track_id: track.id,
            lyrics: Some(lyr),
            status,
        });
        return;
    } else if let Ok(Some((None, _, Some(_not_found_at)))) = db.get_cached_lyrics(track.id) {
        *current_lyrics = None;
        emit(Event::LyricsReady {
            track_id: track.id,
            lyrics: None,
            status: "Lirik tidak ditemukan".into(),
        });
        return;
    }

    *current_lyrics = None;
    if cfg.lyrics.auto_fetch {
        emit(Event::LyricsReady {
            track_id: track.id,
            lyrics: None,
            status: "Mencari lirik...".into(),
        });
        job_tx.send_bg(WorkerJob::FetchLyrics {
            track: track.clone(),
            allow_online: true,
            save_sidecar: cfg.lyrics.save_sidecar,
            user_offset_ms: offset,
        });
    } else {
        emit(Event::LyricsReady {
            track_id: track.id,
            lyrics: None,
            status: "Pengambilan lirik otomatis dimatikan".into(),
        });
    }
}

fn format_lyrics_status(lyr: &Lyrics) -> String {
    let src = match lyr.source {
        LyricsSource::Sidecar => "Sidecar .lrc",
        LyricsSource::Embedded => "Tag tertanam",
        LyricsSource::Lrclib => "LRCLIB",
        LyricsSource::Manual => "Manual",
        LyricsSource::NotFound => "Tidak ada",
    };
    let kind = match lyr.kind {
        LyricsKind::Synced => "Tersinkron",
        LyricsKind::Plain => "Teks biasa",
    };
    format!("{src} · {kind}")
}

fn filter_tracks(
    db: &LibraryDb,
    all_tracks: &[TrackInfo],
    query: &str,
    filter: LibraryFilter,
    selected_folder: Option<&str>,
    selected_playlist: Option<PlaylistId>,
) -> Vec<TrackInfo> {
    let base: Vec<TrackInfo> = if let Some(pid) = selected_playlist {
        db.get_playlist_tracks(pid).unwrap_or_default()
    } else {
        all_tracks.to_vec()
    };

    let folder_key = selected_folder
        .filter(|_| selected_playlist.is_none())
        .map(|f| normalize_dir_key(Path::new(f)));

    let q = query.trim().to_ascii_lowercase();
    base.into_iter()
        .filter(|t| {
            if let Some(ref fk) = folder_key {
                track_parent_key(t).as_deref() == Some(fk.as_str())
            } else {
                match filter {
                    LibraryFilter::All => true,
                    LibraryFilter::Local => t.kind == TrackKind::Local,
                    LibraryFilter::Stream => t.kind == TrackKind::Stream,
                }
            }
        })
        .filter(|t| {
            if q.is_empty() {
                return true;
            }
            t.title.to_ascii_lowercase().contains(&q)
                || t.artist
                    .as_deref()
                    .map(|a| a.to_ascii_lowercase().contains(&q))
                    .unwrap_or(false)
                || t.album
                    .as_deref()
                    .map(|al| al.to_ascii_lowercase().contains(&q))
                    .unwrap_or(false)
        })
        .collect()
}

fn emit_library_view(
    db: &LibraryDb,
    all_tracks: &[TrackInfo],
    folders: &[String],
    query: &str,
    filter: LibraryFilter,
    selected_folder: Option<&str>,
    selected_playlist: Option<PlaylistId>,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
) {
    let c_all = all_tracks.len();
    let c_loc = all_tracks.iter().filter(|t| t.kind == TrackKind::Local).count();
    let c_str = all_tracks.iter().filter(|t| t.kind == TrackKind::Stream).count();
    let folder_filters = build_folder_filters(folders, all_tracks);
    let visible = filter_tracks(
        db,
        all_tracks,
        query,
        filter,
        selected_folder,
        selected_playlist,
    );
    if let Some(pid) = selected_playlist {
        emit(Event::LibrarySnapshot {
            tracks: all_tracks.to_vec(),
            folders: folders.to_vec(),
            folder_filters,
            active_filter: filter,
            selected_folder: selected_folder.map(ToString::to_string),
            counts: (c_all, c_loc, c_str),
        });
        emit(Event::PlaylistTracksLoaded {
            playlist_id: Some(pid),
            tracks: visible,
        });
    } else {
        emit(Event::LibrarySnapshot {
            tracks: visible,
            folders: folders.to_vec(),
            folder_filters,
            active_filter: filter,
            selected_folder: selected_folder.map(ToString::to_string),
            counts: (c_all, c_loc, c_str),
        });
    }
}

fn emit_queue(
    all_tracks: &[TrackInfo],
    queue: &PlayQueue,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
) {
    let items: Vec<TrackInfo> = queue
        .items()
        .iter()
        .filter_map(|id| all_tracks.iter().find(|t| t.id == *id).cloned())
        .collect();
    emit(Event::QueueChanged {
        items,
        current_index: queue.current_index(),
    });
}

fn handle_playlist_op(
    db: &LibraryDb,
    op: PlaylistOp,
    all_tracks: &mut Vec<TrackInfo>,
    selected_playlist: &mut Option<PlaylistId>,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
) {
    match op {
        PlaylistOp::Create(name) => {
            if let Ok(id) = db.create_playlist(&name) {
                *selected_playlist = Some(id);
                emit(Event::Toast(ToastKind::Success, format!("Playlist \"{name}\" dibuat")));
            }
        }
        PlaylistOp::Rename { id, name } => {
            let _ = db.rename_playlist(id, &name);
        }
        PlaylistOp::Delete(id) => {
            let _ = db.delete_playlist(id);
            if *selected_playlist == Some(id) {
                *selected_playlist = None;
            }
        }
        PlaylistOp::AddTracks { id, track_ids } => {
            if db.add_tracks_to_playlist(id, &track_ids).is_ok() {
                emit(Event::Toast(ToastKind::Info, "Ditambahkan ke playlist".into()));
            }
        }
        PlaylistOp::RemoveTrack { id, position } => {
            let _ = db.remove_playlist_item(id, position);
        }
        PlaylistOp::Reorder { id, from, to } => {
            let _ = db.reorder_playlist_item(id, from, to);
        }
        PlaylistOp::ImportM3u { path, name } => {
            match import_m3u8_to_playlist(db, Path::new(&path), name.as_deref()) {
                Ok((pid, ids)) => {
                    *all_tracks = db.list_all_tracks().unwrap_or_default();
                    *selected_playlist = Some(pid);
                    emit(Event::Toast(
                        ToastKind::Success,
                        format!("{} lagu diimpor dari M3U8", ids.len()),
                    ));
                }
                Err(e) => emit(Event::Toast(ToastKind::Error, e)),
            }
        }
        PlaylistOp::ExportM3u { id, path } => {
            let tracks = db.get_playlist_tracks(id).unwrap_or_default();
            match export_m3u8(Path::new(&path), &tracks) {
                Ok(()) => emit(Event::Toast(ToastKind::Success, "Playlist diekspor ke M3U8".into())),
                Err(e) => emit(Event::Toast(ToastKind::Error, e)),
            }
        }
    }
    emit(Event::PlaylistsSnapshot(db.list_playlists().unwrap_or_default()));
}

fn save_current_device_profile(
    db: &LibraryDb,
    devices: &[DeviceInfo],
    endpoint_id: Option<&str>,
    presets: &[EqPreset],
    eq_state: &EqState,
    volume: f32,
) {
    let Some(eid) = endpoint_id else { return };
    let friendly = devices
        .iter()
        .find(|d| d.endpoint_id == eid)
        .map(|d| d.friendly_name.clone())
        .unwrap_or_default();
    let preset_id = presets.iter().find(|p| p.name == eq_state.preset_name).map(|p| p.id);
    let existing = db.get_device_profile(eid).ok().flatten();
    let _ = db.upsert_device_profile(&DeviceProfile {
        endpoint_id: eid.to_string(),
        friendly_name: friendly,
        eq_preset_id: preset_id,
        volume: Some(volume),
        auto_switch: existing.as_ref().map(|p| p.auto_switch).unwrap_or(false),
        priority: existing.as_ref().map(|p| p.priority).unwrap_or(0),
    });
}

fn apply_device_profile(
    db: &LibraryDb,
    endpoint_id: &str,
    presets: &[EqPreset],
    eq_state: &mut EqState,
    cfg: &mut AppConfig,
    audio: &AudioEngineHandle,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
) {
    let Ok(Some(prof)) = db.get_device_profile(endpoint_id) else {
        return;
    };
    if let Some(vol) = prof.volume {
        cfg.audio.volume = vol;
        audio.set_volume(vol);
        emit(Event::VolumeChanged {
            volume: vol,
            muted: false,
        });
    }
    if let Some(pid) = prof.eq_preset_id {
        if let Some(p) = presets.iter().find(|x| x.id == pid) {
            eq_state.preset_name = p.name.clone();
            eq_state.gains_db = p.gains_db;
            eq_state.manual_preamp_db = p.preamp_db;
            eq_state.enabled = p.name != "Flat";
            audio.set_eq(eq_state.clone());
            emit(Event::EqChanged {
                state: eq_state.clone(),
                presets: presets.to_vec(),
            });
        }
    }
}

fn save_playback_session(
    db: &LibraryDb,
    queue: &PlayQueue,
    current_track: Option<&TrackInfo>,
    pos_ms: i64,
    selected_playlist: Option<PlaylistId>,
    library_filter: LibraryFilter,
) {
    let queue_json = serde_json::to_string(queue).ok();
    let tid_str = current_track.map(|t| t.id.to_string()).unwrap_or_default();
    let pos_str = pos_ms.max(0).to_string();
    let pl_str = selected_playlist.map(|id| id.to_string()).unwrap_or_default();
    let filter_str = match library_filter {
        LibraryFilter::All => "all",
        LibraryFilter::Local => "local",
        LibraryFilter::Stream => "stream",
    };

    let mut pairs: Vec<(&str, &str)> = Vec::with_capacity(5);
    if let Some(ref json) = queue_json {
        pairs.push(("queue", json.as_str()));
    }
    pairs.push(("last_track_id", tid_str.as_str()));
    pairs.push(("last_position_ms", pos_str.as_str()));
    pairs.push(("last_playlist_id", pl_str.as_str()));
    pairs.push(("last_filter", filter_str));
    let _ = db.set_session_vals(&pairs);
}

fn save_session(db: &LibraryDb, queue: &PlayQueue, cfg: &AppConfig, paths: &AppPaths) {
    if let Ok(json) = serde_json::to_string(queue) {
        let _ = db.set_session_val("queue", &json);
    }
    let _ = cfg.save(paths);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_request_guard_rejects_duplicate_and_stale_requests() {
        let mut guard = PlaybackRequestGuard::new();
        let gen1 = guard.next_gen(Some(42));
        assert!(guard.is_buffering_track(42));
        assert!(guard.is_buffering());

        // Switching to another track supersedes gen1
        let gen2 = guard.next_gen(Some(99));
        assert!(!guard.is_buffering_track(42));
        assert!(guard.is_buffering_track(99));
        assert!(!guard.complete_if_current(42, gen1));
        assert!(guard.complete_if_current(99, gen2));

        // Second completion for same generation is rejected
        assert!(!guard.complete_if_current(99, gen2));
        assert!(!guard.is_buffering());
    }

    #[test]
    fn playback_request_guard_cancel_clears_inflight() {
        let mut guard = PlaybackRequestGuard::new();
        let gen1 = guard.next_gen(Some(7));
        guard.cancel_active();
        assert!(!guard.is_buffering());
        assert!(!guard.complete_if_current(7, gen1));
        assert!(!guard.fail_if_current(7, gen1));
    }
}
