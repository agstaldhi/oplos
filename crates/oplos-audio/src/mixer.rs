use crate::decoder::SymphoniaDecoder;
use crate::eq::{Equalizer10, PeakLimiter, INTERNAL_SAMPLE_RATE};
use crate::silence::StreamSilenceMonitor;
use crate::visualizer::{VisualizerAnalyzer, VisualizerTelemetry};
use crate::wasapi::{spawn_wasapi_sink, PreparedSink};
use oplos_core::{EqState, PlayState, TrackId, TrackInfo, TrackKind};
use rtrb::{Consumer, Producer, RingBuffer};
use std::f32::consts::PI;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use symphonia::core::io::MediaSource;

const DECK_RING_SAMPLES: usize = 48_000 * 2 * 2; // 2 seconds stereo 48kHz (~768 KB)

pub enum AudioEngineEvent {
    PositionMs { track_id: TrackId, pos_ms: i64, duration_ms: i64 },
    TrackFinished(TrackId),
    NeedNextDeckPreload(TrackId),
    StreamSilenceDetected(TrackId),
    DeviceLost,
    DeviceSwitched { endpoint_id: String },
    Error(String),
}

pub enum AudioSourceInput {
    LocalFile {
        track: TrackInfo,
    },
    StreamSource {
        track: TrackInfo,
        source: Box<dyn MediaSource>,
        ext_hint: Option<String>,
    },
}

enum MixerCmd {
    LoadImmediate(AudioSourceInput),
    LoadImmediateAt { input: AudioSourceInput, start_ms: u64 },
    PreloadNext(AudioSourceInput),
    SetPlaying(bool),
    Stop,
    SeekMs(u64),
    SetVolume(f32),
    SetMuted(bool),
    SetEq(EqState),
    SetCrossfadeMs(u32),
    SetSilenceTrim { enabled: bool, threshold_db: f32, min_silence_ms: u64 },
    SwitchDevice(Option<String>),
    Shutdown,
}

struct Deck {
    track: TrackInfo,
    consumer: Consumer<f32>,
    stop_flag: Arc<AtomicBool>,
    eof_flag: Arc<AtomicBool>,
    seek_req_ms: Arc<AtomicI64>,
    seek_gen: Arc<AtomicU64>,
    observed_seek_gen: u64,
    samples_played: u64,
    start_offset_ms: i64,
    effective_end_ms: i64,
    preloaded_requested: bool,
    silence_mon: StreamSilenceMonitor,
}

impl Deck {
    fn position_ms(&self) -> i64 {
        self.start_offset_ms + ((self.samples_played / 2) as i64 * 1000) / 48_000
    }

    fn stop(self) {
        self.stop_flag.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub struct AudioEngineHandle {
    tx: Sender<MixerCmd>,
    pub state: Arc<AtomicU32>,
    pub position_ms: Arc<AtomicI64>,
    pub visualizer: Arc<VisualizerTelemetry>,
}

impl AudioEngineHandle {
    pub fn spawn(
        initial_device: Option<String>,
        eq_state: EqState,
        volume: f32,
        crossfade_ms: u32,
        events_tx: Sender<AudioEngineEvent>,
    ) -> Self {
        Self::spawn_with_visualizer(
            initial_device,
            eq_state,
            volume,
            crossfade_ms,
            events_tx,
            Arc::new(VisualizerTelemetry::new()),
        )
    }

    pub fn spawn_with_visualizer(
        initial_device: Option<String>,
        eq_state: EqState,
        volume: f32,
        crossfade_ms: u32,
        events_tx: Sender<AudioEngineEvent>,
        visualizer: Arc<VisualizerTelemetry>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(AtomicU32::new(0)); // 0=Stopped, 1=Playing, 2=Paused
        let position_ms = Arc::new(AtomicI64::new(0));
        let state_c = state.clone();
        let pos_c = position_ms.clone();
        let vis_c = visualizer.clone();

        thread::Builder::new()
            .name("oplos-mixer".into())
            .spawn(move || {
                run_mixer_loop(
                    rx,
                    initial_device,
                    eq_state,
                    volume,
                    crossfade_ms,
                    events_tx,
                    state_c,
                    pos_c,
                    vis_c,
                );
            })
            .expect("spawn mixer thread");

        Self {
            tx,
            state,
            position_ms,
            visualizer,
        }
    }

    pub fn load_immediate(&self, input: AudioSourceInput) {
        let _ = self.tx.send(MixerCmd::LoadImmediate(input));
    }

    pub fn load_immediate_at(&self, input: AudioSourceInput, start_ms: u64) {
        let _ = self.tx.send(MixerCmd::LoadImmediateAt { input, start_ms });
    }

    pub fn preload_next(&self, input: AudioSourceInput) {
        let _ = self.tx.send(MixerCmd::PreloadNext(input));
    }

    pub fn set_playing(&self, playing: bool) {
        let _ = self.tx.send(MixerCmd::SetPlaying(playing));
    }

    pub fn stop(&self) {
        let _ = self.tx.send(MixerCmd::Stop);
    }

    pub fn seek_ms(&self, ms: u64) {
        let _ = self.tx.send(MixerCmd::SeekMs(ms));
    }

    pub fn set_volume(&self, v: f32) {
        let _ = self.tx.send(MixerCmd::SetVolume(v.clamp(0.0, 1.0)));
    }

    pub fn set_muted(&self, m: bool) {
        let _ = self.tx.send(MixerCmd::SetMuted(m));
    }

    pub fn set_eq(&self, eq: EqState) {
        let _ = self.tx.send(MixerCmd::SetEq(eq));
    }

    pub fn set_crossfade_ms(&self, ms: u32) {
        let _ = self.tx.send(MixerCmd::SetCrossfadeMs(ms.min(12_000)));
    }

    pub fn set_silence_trim(&self, enabled: bool, threshold_db: f32, min_silence_ms: u64) {
        let _ = self.tx.send(MixerCmd::SetSilenceTrim {
            enabled,
            threshold_db,
            min_silence_ms,
        });
    }

    pub fn switch_device(&self, endpoint_id: Option<String>) {
        let _ = self.tx.send(MixerCmd::SwitchDevice(endpoint_id));
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(MixerCmd::Shutdown);
    }

    pub fn play_state(&self) -> PlayState {
        match self.state.load(Ordering::Relaxed) {
            1 => PlayState::Playing,
            2 => PlayState::Paused,
            _ => PlayState::Stopped,
        }
    }
}

fn spawn_deck(
    input: AudioSourceInput,
    start_ms: u64,
    silence_thresh_db: f32,
    silence_min_ms: u64,
    err_tx: Sender<AudioEngineEvent>,
) -> Deck {
    let (track, source_box, ext_hint) = match input {
        AudioSourceInput::LocalFile { track } => (track, None, None),
        AudioSourceInput::StreamSource {
            track,
            source,
            ext_hint,
        } => (track, Some(source), ext_hint),
    };

    let (mut producer, consumer) = RingBuffer::<f32>::new(DECK_RING_SAMPLES);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let eof_flag = Arc::new(AtomicBool::new(false));
    let seek_req_ms = Arc::new(AtomicI64::new(-1));
    let seek_gen = Arc::new(AtomicU64::new(0));

    let duration_ms = track.duration_ms.unwrap_or(0);
    let effective_end_ms = track
        .trim_end_ms
        .filter(|&v| v > 0 && (duration_ms == 0 || v <= duration_ms))
        .unwrap_or(duration_ms);

    let stop_c = stop_flag.clone();
    let eof_c = eof_flag.clone();
    let seek_req_c = seek_req_ms.clone();
    let seek_gen_c = seek_gen.clone();
    let track_c = track.clone();

    thread::Builder::new()
        .name(format!("oplos-dec-{}", track.id))
        .spawn(move || {
            let dec_res = match source_box {
                Some(src) => SymphoniaDecoder::from_media_source(src, ext_hint.as_deref()),
                None => SymphoniaDecoder::open(Path::new(
                    track_c.path.as_deref().unwrap_or_default(),
                )),
            };
            let mut dec = match dec_res {
                Ok(d) => d,
                Err(e) => {
                    let _ = err_tx.send(AudioEngineEvent::Error(e));
                    eof_c.store(true, Ordering::Relaxed);
                    return;
                }
            };
            if start_ms > 0 {
                let _ = dec.seek_ms(start_ms);
            }
            let mut buf = vec![0.0_f32; 4096];
            while !stop_c.load(Ordering::Relaxed) {
                let req = seek_req_c.swap(-1, Ordering::AcqRel);
                if req >= 0 {
                    let _ = dec.seek_ms(req as u64);
                    eof_c.store(false, Ordering::Relaxed);
                    seek_gen_c.fetch_add(1, Ordering::Release);
                }
                let n = dec.read_interleaved_48k(&mut buf);
                if n == 0 {
                    eof_c.store(true, Ordering::Relaxed);
                    // Wait briefly in case user seeks back before track ends
                    for _ in 0..20 {
                        if stop_c.load(Ordering::Relaxed) || seek_req_c.load(Ordering::Acquire) >= 0 {
                            break;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    if seek_req_c.load(Ordering::Acquire) >= 0 {
                        continue;
                    }
                    break;
                }
                let mut offset = 0;
                while offset < n && !stop_c.load(Ordering::Relaxed) {
                    if seek_req_c.load(Ordering::Acquire) >= 0 {
                        break;
                    }
                    let avail = producer.slots();
                    if avail == 0 {
                        thread::sleep(Duration::from_millis(4));
                        continue;
                    }
                    let take = avail.min(n - offset);
                    if let Ok(mut chunk) = producer.write_chunk(take) {
                        let (s1, s2) = chunk.as_mut_slices();
                        let n1 = s1.len();
                        s1.copy_from_slice(&buf[offset..offset + n1]);
                        s2.copy_from_slice(&buf[offset + n1..offset + take]);
                        chunk.commit_all();
                        offset += take;
                    }
                }
            }
        })
        .ok();

    Deck {
        track,
        consumer,
        stop_flag,
        eof_flag,
        seek_req_ms,
        seek_gen,
        observed_seek_gen: 0,
        samples_played: 0,
        start_offset_ms: start_ms as i64,
        effective_end_ms,
        preloaded_requested: false,
        silence_mon: StreamSilenceMonitor::new(silence_thresh_db, silence_min_ms),
    }
}

fn pop_deck(deck: &mut Deck, dst: &mut [f32]) -> usize {
    let avail = deck.consumer.slots().min(dst.len());
    let aligned = avail - (avail % 2);
    if aligned == 0 {
        return 0;
    }
    if let Ok(chunk) = deck.consumer.read_chunk(aligned) {
        let (s1, s2) = chunk.as_slices();
        let n1 = s1.len();
        dst[..n1].copy_from_slice(s1);
        dst[n1..aligned].copy_from_slice(s2);
        chunk.commit(aligned);
        deck.samples_played += aligned as u64;
        aligned
    } else {
        0
    }
}

#[allow(clippy::too_many_arguments)]
fn run_mixer_loop(
    rx: Receiver<MixerCmd>,
    initial_device: Option<String>,
    initial_eq: EqState,
    initial_vol: f32,
    initial_crossfade_ms: u32,
    events_tx: Sender<AudioEngineEvent>,
    shared_state: Arc<AtomicU32>,
    shared_pos_ms: Arc<AtomicI64>,
    vis_telemetry: Arc<VisualizerTelemetry>,
) {
    let mut primary_sink: Option<PreparedSink> = spawn_wasapi_sink(initial_device.as_deref()).ok();
    if let Some(ref s) = primary_sink {
        let _ = events_tx.send(AudioEngineEvent::DeviceSwitched {
            endpoint_id: s.endpoint_id.clone(),
        });
    }

    let pending_sink: Arc<Mutex<Option<PreparedSink>>> = Arc::new(Mutex::new(None));
    let mut standby_sink: Option<PreparedSink> = None;
    let mut handoff_samples_left: usize = 0;

    let mut active_deck: Option<Deck> = None;
    let mut next_deck: Option<Deck> = None;
    let mut playing = false;

    let mut eq = Equalizer10::new(INTERNAL_SAMPLE_RATE);
    eq.update_from_state(&initial_eq);
    let mut limiter = PeakLimiter::new(INTERNAL_SAMPLE_RATE);
    let mut vis_analyzer = VisualizerAnalyzer::new();

    let mut target_vol = initial_vol.clamp(0.0, 1.0);
    let mut current_vol = target_vol;
    let mut muted = false;
    let mut crossfade_ms = initial_crossfade_ms;
    let mut silence_enabled = true;
    let mut silence_thresh_db = -50.0_f32;
    let mut silence_min_ms = 4000_u64;

    let mut seek_fade_samples = 0usize;
    let mut crossfade_active = false;
    let mut crossfade_pos_frames = 0usize;
    let mut crossfade_total_frames = 0usize;
    let mut crossfade_same_album = false;
    let mut inter_track_pause_frames: usize = 0;
    let mut pending_finished_track_id: Option<TrackId> = None;

    const BLOCK_FRAMES: usize = 480; // 10 ms at 48 kHz
    const BLOCK_SAMPLES: usize = BLOCK_FRAMES * 2;
    let mut mix_buf = vec![0.0_f32; BLOCK_SAMPLES];
    let mut pos_tick_counter = 0usize;

    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                MixerCmd::Shutdown => {
                    if let Some(d) = active_deck.take() {
                        d.stop();
                    }
                    if let Some(d) = next_deck.take() {
                        d.stop();
                    }
                    if let Some(s) = primary_sink.take() {
                        s.shutdown();
                    }
                    if let Some(s) = standby_sink.take() {
                        s.shutdown();
                    }
                    return;
                }
                MixerCmd::LoadImmediate(input) => {
                    if let Some(d) = active_deck.take() {
                        d.stop();
                    }
                    if let Some(d) = next_deck.take() {
                        d.stop();
                    }
                    crossfade_active = false;
                    crossfade_same_album = false;
                    inter_track_pause_frames = 0;
                    pending_finished_track_id = None;
                    active_deck = Some(spawn_deck(
                        input,
                        0,
                        silence_thresh_db,
                        silence_min_ms,
                        events_tx.clone(),
                    ));
                    shared_pos_ms.store(0, Ordering::Relaxed);
                    playing = true;
                    shared_state.store(1, Ordering::Relaxed);
                }
                MixerCmd::LoadImmediateAt { input, start_ms } => {
                    if let Some(d) = active_deck.take() {
                        d.stop();
                    }
                    if let Some(d) = next_deck.take() {
                        d.stop();
                    }
                    crossfade_active = false;
                    crossfade_same_album = false;
                    inter_track_pause_frames = 0;
                    pending_finished_track_id = None;
                    active_deck = Some(spawn_deck(
                        input,
                        start_ms,
                        silence_thresh_db,
                        silence_min_ms,
                        events_tx.clone(),
                    ));
                    if start_ms > 0 {
                        seek_fade_samples = 48 * 30 * 2;
                    }
                    shared_pos_ms.store(start_ms as i64, Ordering::Relaxed);
                    playing = true;
                    shared_state.store(1, Ordering::Relaxed);
                }
                MixerCmd::PreloadNext(input) => {
                    if let Some(d) = next_deck.take() {
                        d.stop();
                    }
                    next_deck = Some(spawn_deck(
                        input,
                        0,
                        silence_thresh_db,
                        silence_min_ms,
                        events_tx.clone(),
                    ));
                }
                MixerCmd::SetPlaying(p) => {
                    let has_track = active_deck.is_some()
                        || (inter_track_pause_frames > 0 && next_deck.is_some());
                    playing = p && has_track;
                    shared_state.store(
                        if playing { 1 } else if has_track { 2 } else { 0 },
                        Ordering::Relaxed,
                    );
                }
                MixerCmd::Stop => {
                    if let Some(d) = active_deck.take() {
                        d.stop();
                    }
                    if let Some(d) = next_deck.take() {
                        d.stop();
                    }
                    crossfade_active = false;
                    crossfade_same_album = false;
                    inter_track_pause_frames = 0;
                    pending_finished_track_id = None;
                    playing = false;
                    shared_state.store(0, Ordering::Relaxed);
                    shared_pos_ms.store(0, Ordering::Relaxed);
                }
                MixerCmd::SeekMs(ms) => {
                    if let Some(deck) = active_deck.as_mut() {
                        // Drain stale pre-seek samples and request in-place seek
                        let avail = deck.consumer.slots();
                        if avail > 0 {
                            if let Ok(chunk) = deck.consumer.read_chunk(avail) {
                                chunk.commit(avail);
                            }
                        }
                        deck.start_offset_ms = ms as i64;
                        deck.samples_played = 0;
                        deck.silence_mon.reset();
                        deck.seek_req_ms.store(ms as i64, Ordering::Release);
                        deck.observed_seek_gen = deck.seek_gen.load(Ordering::Acquire);
                        seek_fade_samples = 48 * 8 * 2; // 8ms micro fade-in
                    }
                }
                MixerCmd::SetVolume(v) => target_vol = v,
                MixerCmd::SetMuted(m) => muted = m,
                MixerCmd::SetEq(st) => eq.update_from_state(&st),
                MixerCmd::SetCrossfadeMs(ms) => crossfade_ms = ms,
                MixerCmd::SetSilenceTrim {
                    enabled,
                    threshold_db,
                    min_silence_ms,
                } => {
                    silence_enabled = enabled;
                    silence_thresh_db = threshold_db;
                    silence_min_ms = min_silence_ms;
                }
                MixerCmd::SwitchDevice(dev_id) => {
                    // Prepare sink B off-thread while sink A continues playing uninterrupted!
                    let slot = pending_sink.clone();
                    thread::Builder::new()
                        .name("oplos-sink-prep".into())
                        .spawn(move || {
                            if let Ok(s) = spawn_wasapi_sink(dev_id.as_deref()) {
                                *slot.lock().unwrap() = Some(s);
                            }
                        })
                        .ok();
                }
            }
        }

        // Check if prepared sink B is ready for dual-write handoff
        if let Ok(mut guard) = pending_sink.try_lock() {
            if let Some(new_sink) = guard.take() {
                if let Some(old) = primary_sink.take() {
                    old.fade_out.store(true, Ordering::Relaxed);
                    standby_sink = Some(old);
                    handoff_samples_left = 48_000 * 2 / 25; // 40ms dual-write overlap
                }
                let eid = new_sink.endpoint_id.clone();
                primary_sink = Some(new_sink);
                let _ = events_tx.send(AudioEngineEvent::DeviceSwitched { endpoint_id: eid });
            }
        }

        // Check if primary sink was unplugged/invalidated
        if let Some(ref s) = primary_sink {
            if s.invalidated.load(Ordering::Relaxed) {
                if let Some(dead) = primary_sink.take() {
                    dead.shutdown();
                }
                let _ = events_tx.send(AudioEngineEvent::DeviceLost);
            }
        }

        if !playing || (active_deck.is_none() && inter_track_pause_frames == 0) {
            vis_telemetry.clear();
            thread::sleep(Duration::from_millis(12));
            continue;
        }

        // Wait until primary sink has room for at least 10 ms
        if let Some(ref s) = primary_sink {
            if s.producer.slots() < BLOCK_SAMPLES {
                thread::sleep(Duration::from_millis(4));
                continue;
            }
        }

        mix_buf.fill(0.0);

        // Calm inter-track breathing gap after outgoing song fades out cleanly
        if inter_track_pause_frames > 0 {
            inter_track_pause_frames = inter_track_pause_frames.saturating_sub(BLOCK_FRAMES);
            if inter_track_pause_frames == 0 {
                if let Some(next) = next_deck.take() {
                    active_deck = Some(next);
                    seek_fade_samples = 48 * 150 * 2; // 150ms smooth fade-in on incoming track
                    shared_pos_ms.store(0, Ordering::Relaxed);
                } else {
                    playing = false;
                    shared_state.store(0, Ordering::Relaxed);
                }
                if let Some(fid) = pending_finished_track_id.take() {
                    let _ = events_tx.send(AudioEngineEvent::TrackFinished(fid));
                }
            }
        } else {
            let mut finished_track_id: Option<TrackId> = None;

            if let Some(deck) = active_deck.as_mut() {
                let pos = deck.position_ms();
                let eff_end = deck.effective_end_ms;
                let dur = deck.track.duration_ms.unwrap_or(eff_end);

                // Request preload ~20s before effective end so stream resolution finishes well ahead of transition
                if !deck.preloaded_requested && eff_end > 0 && eff_end - pos <= 20_000 {
                    deck.preloaded_requested = true;
                    let _ = events_tx.send(AudioEngineEvent::NeedNextDeckPreload(deck.track.id));
                }

                // Determine whether next track is from the same album (gapless)
                let is_same_album = next_deck.as_ref().is_some_and(|next| {
                    deck.track.album.is_some()
                        && deck.track.album == next.track.album
                        && deck.track.album_artist == next.track.album_artist
                });
                crossfade_same_album = is_same_album;

                // Start a gentle tail fade-out only near the very end so the song completes naturally
                let trigger_window_ms = if dur > 0 && eff_end < dur && (dur - eff_end) >= 1500 {
                    crossfade_ms.min(1000)
                } else {
                    crossfade_ms.min(1800)
                };
                if !crossfade_active
                    && trigger_window_ms > 0
                    && !is_same_album
                    && next_deck.is_some()
                    && eff_end > 0
                    && eff_end - pos <= trigger_window_ms as i64
                {
                    crossfade_active = true;
                    crossfade_pos_frames = 0;
                    crossfade_total_frames = ((trigger_window_ms as usize) * 48).max(1);
                }

                let got = pop_deck(deck, &mut mix_buf);
                if got == 0 && deck.eof_flag.load(Ordering::Relaxed) {
                    finished_track_id = Some(deck.track.id);
                } else if silence_enabled
                    && deck.track.kind == TrackKind::Stream
                    && deck.silence_mon.update(&mix_buf[..got], pos, dur)
                {
                    let _ = events_tx.send(AudioEngineEvent::StreamSilenceDetected(deck.track.id));
                    finished_track_id = Some(deck.track.id);
                } else if eff_end > 0 && pos >= eff_end && !crossfade_active {
                    finished_track_id = Some(deck.track.id);
                }

                if crossfade_active && finished_track_id.is_none() {
                    for f in 0..BLOCK_FRAMES {
                        let t = ((crossfade_pos_frames + f) as f32 / crossfade_total_frames as f32).clamp(0.0, 1.0);
                        // Raised-cosine fade-out lets the outgoing track conclude smoothly without rushing
                        let g_out = 0.5 * (1.0 + (t * PI).cos());
                        mix_buf[f * 2] *= g_out;
                        mix_buf[f * 2 + 1] *= g_out;
                    }
                    crossfade_pos_frames += BLOCK_FRAMES;
                    if crossfade_pos_frames >= crossfade_total_frames {
                        finished_track_id = Some(deck.track.id);
                    }
                }

                pos_tick_counter += 1;
                if pos_tick_counter >= 25 {
                    // ~4 Hz UI update
                    pos_tick_counter = 0;
                    shared_pos_ms.store(pos, Ordering::Relaxed);
                    let _ = events_tx.send(AudioEngineEvent::PositionMs {
                        track_id: deck.track.id,
                        pos_ms: pos,
                        duration_ms: dur,
                    });
                }
            }

            if let Some(fid) = finished_track_id {
                if let Some(old) = active_deck.take() {
                    old.stop();
                }
                crossfade_active = false;
                if next_deck.is_some() && crossfade_ms > 0 && !crossfade_same_album {
                    // Wait ~850-1150 ms of calm silence before bringing in the next track
                    let pause_ms = 650 + (crossfade_ms / 10).min(550) as usize;
                    inter_track_pause_frames = pause_ms * 48;
                    pending_finished_track_id = Some(fid);
                } else {
                    if let Some(next) = next_deck.take() {
                        active_deck = Some(next);
                        shared_pos_ms.store(0, Ordering::Relaxed);
                    } else {
                        playing = false;
                        shared_state.store(0, Ordering::Relaxed);
                    }
                    let _ = events_tx.send(AudioEngineEvent::TrackFinished(fid));
                }
            }
        }

        if seek_fade_samples > 0 {
            let fade_len = seek_fade_samples.min(BLOCK_SAMPLES);
            for (i, s) in mix_buf[..fade_len].iter_mut().enumerate() {
                *s *= i as f32 / fade_len.max(1) as f32;
            }
            seek_fade_samples = seek_fade_samples.saturating_sub(fade_len);
        }

        eq.process_interleaved(&mut mix_buf);
        limiter.process_interleaved(&mut mix_buf);

        if muted || inter_track_pause_frames > 0 {
            vis_analyzer.decay(&vis_telemetry);
        } else {
            vis_analyzer.process_interleaved(&mix_buf, &vis_telemetry);
        }

        let effective_target = if muted { 0.0 } else { target_vol };
        for frame in mix_buf.chunks_exact_mut(2) {
            current_vol += (effective_target - current_vol) * 0.002;
            frame[0] *= current_vol;
            frame[1] *= current_vol;
        }

        if let Some(ref mut s) = primary_sink {
            write_to_sink_ring(&mut s.producer, &mix_buf);
        }
        if let Some(ref mut old_s) = standby_sink {
            write_to_sink_ring(&mut old_s.producer, &mix_buf);
            handoff_samples_left = handoff_samples_left.saturating_sub(BLOCK_SAMPLES);
            if handoff_samples_left == 0 {
                if let Some(old) = standby_sink.take() {
                    thread::Builder::new()
                        .name("oplos-sink-close".into())
                        .spawn(move || old.shutdown())
                        .ok();
                }
            }
        }
    }
}

fn write_to_sink_ring(producer: &mut Producer<f32>, data: &[f32]) {
    let take = producer.slots().min(data.len());
    let aligned = take - (take % 2);
    if aligned == 0 {
        return;
    }
    if let Ok(mut chunk) = producer.write_chunk(aligned) {
        let (s1, s2) = chunk.as_mut_slices();
        let n1 = s1.len();
        s1.copy_from_slice(&data[..n1]);
        s2.copy_from_slice(&data[n1..aligned]);
        chunk.commit_all();
    }
}
