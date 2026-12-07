#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod logger;

slint::include_modules!();

use core::spawn_core;
use oplos_audio::{VisualizerTelemetry, VIS_WAVE_POINTS};
use oplos_core::{
    format_duration_ms, AppPaths, Availability, Command, DeviceFormFactor, DeviceSel, EqState,
    Event, FolderFilterEntry, LibraryFilter, LyricsKind, PlayState, PlaylistId, PlaylistOp,
    RepeatMode, StreamHealthState, ToastKind, TrackId, TrackInfo, TrackKind, YtDlpStatus,
    EQ_FREQUENCIES_HZ,
};
use oplos_platform::{
    pick_folder, pick_open_m3u, pick_save_m3u, read_clipboard_text, spawn_media_key_listener,
    MediaKeyEvent, TrayController, TrayEvent,
};
use oplos_stream::is_supported_smart_paste_url;
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::Duration;

const WAVE_W: usize = 320;
const WAVE_H: usize = 120;
const GLOW_LUT_LEN: usize = 512;
const GLOW_LUT_STEP: f32 = 0.125;

struct WaveGlowRenderer {
    lut_core: [f32; GLOW_LUT_LEN],
    lut_inner: [f32; GLOW_LUT_LEN],
    lut_outer: [f32; GLOW_LUT_LEN],
    rgba: Vec<u8>,
}

impl WaveGlowRenderer {
    fn new() -> Self {
        let mut lut_core = [0.0_f32; GLOW_LUT_LEN];
        let mut lut_inner = [0.0_f32; GLOW_LUT_LEN];
        let mut lut_outer = [0.0_f32; GLOW_LUT_LEN];
        for i in 0..GLOW_LUT_LEN {
            let d = i as f32 * GLOW_LUT_STEP;
            // Bright crisp core line (~2px half-width) + two soft vertical glow falloffs
            lut_core[i] = (1.0 - (d / 2.2).powi(2)).max(0.0);
            lut_inner[i] = (-d * 0.24).exp() * 0.78;
            lut_outer[i] = (-d * 0.068).exp() * 0.36;
        }
        Self {
            lut_core,
            lut_inner,
            lut_outer,
            rgba: vec![0; WAVE_W * WAVE_H * 4],
        }
    }

    fn render(&mut self, wave: &[f32; VIS_WAVE_POINTS], energy: f32, is_dark: bool) -> Image {
        let mut y_curve = [0.0_f32; WAVE_W];
        let mid_y = (WAVE_H as f32 - 1.0) * 0.5;
        let amp_scale = mid_y * (0.28 + energy * 0.58);

        for (x, dst) in y_curve.iter_mut().enumerate() {
            let t = (x as f32 / (WAVE_W - 1) as f32) * (VIS_WAVE_POINTS - 1) as f32;
            let idx = (t.floor() as usize).min(VIS_WAVE_POINTS - 2);
            let frac = t - idx as f32;
            let mu = 0.5 * (1.0 - (frac * std::f32::consts::PI).cos());
            let sample = wave[idx] * (1.0 - mu) + wave[idx + 1] * mu;
            *dst = mid_y - sample * amp_scale;
        }

        let glow_boost = 0.48 + energy * 0.62;
        let inv_step = 1.0 / GLOW_LUT_STEP;
        let (core_rgb, inner_rgb, outer_rgb): ([f32; 3], [f32; 3], [f32; 3]) = if is_dark {
            ([255.0, 253.0, 248.0], [228.0, 238.0, 255.0], [168.0, 198.0, 255.0])
        } else {
            ([26.0, 38.0, 68.0], [64.0, 96.0, 168.0], [108.0, 144.0, 224.0])
        };

        for x in 0..WAVE_W {
            let y0 = y_curve[x];
            let prev_y = y_curve[x.saturating_sub(1)];
            let next_y = y_curve[(x + 1).min(WAVE_W - 1)];
            let slope = (next_y - prev_y) * 0.5;
            let inv_norm = 1.0 / (1.0 + slope * slope).sqrt();

            for y in 0..WAVE_H {
                let perp_dist = (y as f32 - y0).abs() * inv_norm;
                let lut_idx = ((perp_dist * inv_step) as usize).min(GLOW_LUT_LEN - 1);

                let c = self.lut_core[lut_idx];
                let gi = self.lut_inner[lut_idx] * glow_boost;
                let go = self.lut_outer[lut_idx] * glow_boost;

                let total_a = (c + gi * 0.85 + go * 0.65).clamp(0.0, 1.0);
                let idx4 = (y * WAVE_W + x) * 4;
                if total_a <= 0.002 {
                    self.rgba[idx4] = 0;
                    self.rgba[idx4 + 1] = 0;
                    self.rgba[idx4 + 2] = 0;
                    self.rgba[idx4 + 3] = 0;
                    continue;
                }

                let w_sum = (c + gi + go).max(1e-4);
                let r = (core_rgb[0] * c + inner_rgb[0] * gi + outer_rgb[0] * go) / w_sum;
                let g = (core_rgb[1] * c + inner_rgb[1] * gi + outer_rgb[1] * go) / w_sum;
                let b = (core_rgb[2] * c + inner_rgb[2] * gi + outer_rgb[2] * go) / w_sum;

                self.rgba[idx4] = r.round().clamp(0.0, 255.0) as u8;
                self.rgba[idx4 + 1] = g.round().clamp(0.0, 255.0) as u8;
                self.rgba[idx4 + 2] = b.round().clamp(0.0, 255.0) as u8;
                self.rgba[idx4 + 3] = (total_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }

        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            WAVE_W as u32,
            WAVE_H as u32,
        );
        Image::from_rgba8(buf)
    }
}

struct VisualizerDriver {
    telemetry: Arc<VisualizerTelemetry>,
    timer: Timer,
    renderer: RefCell<WaveGlowRenderer>,
    idle_cache: RefCell<Option<(bool, Image)>>,
    wave: RefCell<[f32; VIS_WAVE_POINTS]>,
    phase: Cell<f32>,
    bass: Cell<f32>,
    mid: Cell<f32>,
    high: Cell<f32>,
    energy: Cell<f32>,
    is_dark: Cell<bool>,
    is_playing: Cell<bool>,
    enabled: Cell<bool>,
    ui_visible: Cell<bool>,
}

impl VisualizerDriver {
    fn new(telemetry: Arc<VisualizerTelemetry>) -> Rc<Self> {
        Rc::new(Self {
            telemetry,
            timer: Timer::default(),
            renderer: RefCell::new(WaveGlowRenderer::new()),
            idle_cache: RefCell::new(None),
            wave: RefCell::new([0.0; VIS_WAVE_POINTS]),
            phase: Cell::new(0.0),
            bass: Cell::new(0.0),
            mid: Cell::new(0.0),
            high: Cell::new(0.0),
            energy: Cell::new(0.0),
            is_dark: Cell::new(true),
            is_playing: Cell::new(false),
            enabled: Cell::new(true),
            ui_visible: Cell::new(true),
        })
    }

    fn idle_wave_image(&self) -> Image {
        let dark = self.is_dark.get();
        if let Some((cached_dark, ref img)) = *self.idle_cache.borrow() {
            if cached_dark == dark {
                return img.clone();
            }
        }
        let flat = [0.0_f32; VIS_WAVE_POINTS];
        let img = self.renderer.borrow_mut().render(&flat, 0.0, dark);
        *self.idle_cache.borrow_mut() = Some((dark, img.clone()));
        img
    }

    fn apply_idle_if_settled(&self, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        if !self.is_playing.get() && self.is_settled() {
            self.reset_outputs(main_w, mini_w);
        }
    }

    fn set_is_dark(&self, is_dark: bool, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        self.is_dark.set(is_dark);
        self.apply_idle_if_settled(main_w, mini_w);
    }

    fn set_playing(self: &Rc<Self>, playing: bool, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        self.is_playing.set(playing);
        self.sync_timer(main_w, mini_w);
    }

    fn set_enabled(self: &Rc<Self>, enabled: bool, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        self.enabled.set(enabled);
        if let Some(w) = main_w.upgrade() {
            w.set_visualizer_enabled(enabled);
        }
        if let Some(m) = mini_w.upgrade() {
            m.set_visualizer_enabled(enabled);
        }
        self.sync_timer(main_w, mini_w);
    }

    fn set_ui_visible(self: &Rc<Self>, visible: bool, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        self.ui_visible.set(visible);
        self.sync_timer(main_w, mini_w);
    }

    fn sync_timer(self: &Rc<Self>, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        if !self.enabled.get() || !self.ui_visible.get() {
            self.timer.stop();
            self.reset_outputs(main_w, mini_w);
            return;
        }
        let needs_tick = self.is_playing.get() || !self.is_settled();
        if needs_tick && !self.timer.running() {
            let drv = self.clone();
            let mw = main_w.clone();
            let mnw = mini_w.clone();
            self.timer.start(slint::TimerMode::Repeated, Duration::from_millis(33), move || {
                drv.tick(&mw, &mnw);
            });
        } else if !needs_tick && self.timer.running() {
            self.timer.stop();
            self.reset_outputs(main_w, mini_w);
        } else if !needs_tick {
            self.reset_outputs(main_w, mini_w);
        }
    }

    fn is_settled(&self) -> bool {
        self.energy.get() <= 0.002
            && self.bass.get() <= 0.002
            && self.mid.get() <= 0.002
            && self.high.get() <= 0.002
            && self.wave.borrow().iter().all(|&v| v.abs() <= 0.002)
    }

    fn reset_outputs(&self, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        self.bass.set(0.0);
        self.mid.set(0.0);
        self.high.set(0.0);
        self.energy.set(0.0);
        self.wave.borrow_mut().fill(0.0);
        let wave_img = if self.enabled.get() {
            self.idle_wave_image()
        } else {
            Image::default()
        };
        if let Some(w) = main_w.upgrade() {
            w.set_vis_bass(0.0);
            w.set_vis_mid(0.0);
            w.set_vis_high(0.0);
            w.set_vis_energy(0.0);
            w.set_vis_wave(wave_img.clone());
        }
        if let Some(m) = mini_w.upgrade() {
            m.set_vis_bass(0.0);
            m.set_vis_mid(0.0);
            m.set_vis_high(0.0);
            m.set_vis_energy(0.0);
            m.set_vis_wave(wave_img);
        }
    }

    fn tick(&self, main_w: &slint::Weak<MainWindow>, mini_w: &slint::Weak<MiniWindow>) {
        if !self.enabled.get() || !self.ui_visible.get() {
            self.timer.stop();
            self.reset_outputs(main_w, mini_w);
            return;
        }

        let main_vis = main_w
            .upgrade()
            .is_some_and(|w| w.window().is_visible() && !w.window().is_minimized());
        let mini_vis = mini_w
            .upgrade()
            .is_some_and(|m| m.window().is_visible() && !m.window().is_minimized());
        if !main_vis && !mini_vis {
            self.ui_visible.set(false);
            self.timer.stop();
            self.reset_outputs(main_w, mini_w);
            return;
        }

        if self.is_playing.get() {
            let snap = self.telemetry.snapshot();
            let speed = 0.022 + snap.rms * 0.036;
            let next_phase = (self.phase.get() + speed) % (std::f32::consts::TAU * 64.0);
            self.phase.set(next_phase);
            self.bass.set(snap.bass);
            self.mid.set(snap.mid);
            self.high.set(snap.high);
            self.energy.set(snap.rms);
            *self.wave.borrow_mut() = snap.wave;
        } else {
            // Smoothly decay to rest and stop timer once settled
            let next_bass = if self.bass.get() * 0.78 < 0.002 { 0.0 } else { self.bass.get() * 0.78 };
            let next_mid = if self.mid.get() * 0.78 < 0.002 { 0.0 } else { self.mid.get() * 0.78 };
            let next_high = if self.high.get() * 0.78 < 0.002 { 0.0 } else { self.high.get() * 0.78 };
            let next_energy = if self.energy.get() * 0.78 < 0.002 { 0.0 } else { self.energy.get() * 0.78 };
            self.bass.set(next_bass);
            self.mid.set(next_mid);
            self.high.set(next_high);
            self.energy.set(next_energy);

            let mut cur = self.wave.borrow_mut();
            for slot in cur.iter_mut() {
                *slot = if slot.abs() * 0.75 < 0.002 { 0.0 } else { *slot * 0.75 };
            }
        }

        let wave_img = if !self.is_playing.get() && self.is_settled() {
            self.idle_wave_image()
        } else {
            let w_ref = self.wave.borrow();
            self.renderer
                .borrow_mut()
                .render(&w_ref, self.energy.get(), self.is_dark.get())
        };

        if main_vis {
            if let Some(w) = main_w.upgrade() {
                w.set_vis_phase(self.phase.get());
                w.set_vis_bass(self.bass.get());
                w.set_vis_mid(self.mid.get());
                w.set_vis_high(self.high.get());
                w.set_vis_energy(self.energy.get());
                w.set_vis_wave(wave_img.clone());
            }
        }
        if mini_vis {
            if let Some(m) = mini_w.upgrade() {
                m.set_vis_phase(self.phase.get());
                m.set_vis_bass(self.bass.get());
                m.set_vis_mid(self.mid.get());
                m.set_vis_high(self.high.get());
                m.set_vis_energy(self.energy.get());
                m.set_vis_wave(wave_img);
            }
        }

        if !self.is_playing.get() && self.is_settled() {
            self.timer.stop();
        }
    }
}

#[derive(Default)]
struct UiCache {
    visible_tracks: Vec<TrackInfo>,
    playlists: Vec<(PlaylistId, String)>,
    current_track: Option<TrackInfo>,
    current_position_ms: i64,
    current_duration_ms: i64,
    eq_state: EqState,
    lyrics_offset_ms: i64,
    pending_playlist: Option<(String, Vec<String>)>,
    smart_paste_url: String,
    minimize_to_tray: bool,
    remember_profiles: bool,
    auto_switch: bool,
    silence_thresh_db: f32,
    silence_min_ms: u64,
    silence_enabled: bool,
    lyrics_auto_fetch: bool,
    lyrics_save_sidecar: bool,
    is_dark: bool,
    visualizer_enabled: bool,
    selected_playlist_id: Option<PlaylistId>,
    selected_folder_path: Option<String>,
    folder_filters: Vec<FolderFilterEntry>,
    active_filter: LibraryFilter,
}

fn main() {
    let paths = AppPaths::discover();
    let _ = paths.ensure_dirs();
    logger::init_logging(&paths.logs_dir);

    let main_win = MainWindow::new().expect("gagal membuat jendela utama");
    let mini_win = MiniWindow::new().expect("gagal membuat jendela mini");
    let ui_cache = Rc::new(RefCell::new(UiCache {
        is_dark: true,
        visualizer_enabled: true,
        silence_enabled: true,
        silence_thresh_db: -50.0,
        silence_min_ms: 4000,
        remember_profiles: true,
        lyrics_auto_fetch: true,
        ..Default::default()
    }));

    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    thread_local! {
        static EVENT_PUMP: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
    }

    let main_weak = main_win.as_weak();
    let mini_weak = mini_win.as_weak();
    let cache_for_events = ui_cache.clone();
    let toast_timer = Rc::new(Timer::default());

    let core = Rc::new(RefCell::new(spawn_core(paths, move |ev| {
        if ev_tx.send(ev).is_ok() {
            let _ = slint::invoke_from_event_loop(|| {
                EVENT_PUMP.with(|slot| {
                    if let Some(ref mut pump) = *slot.borrow_mut() {
                        pump();
                    }
                });
            });
        }
    })));
    let cmd_tx = core.borrow().cmd_tx.clone();
    let vis_driver = VisualizerDriver::new(core.borrow().visualizer.clone());
    vis_driver.apply_idle_if_settled(&main_weak, &mini_weak);

    {
        let mw = main_weak.clone();
        let mnw = mini_weak.clone();
        let vd = vis_driver.clone();
        EVENT_PUMP.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                while let Ok(ev) = ev_rx.try_recv() {
                    let Some(win) = mw.upgrade() else { return };
                    let mini = mnw.upgrade();
                    handle_core_event(
                        &win,
                        mini.as_ref(),
                        &cache_for_events,
                        &toast_timer,
                        &vd,
                        &mw,
                        &mnw,
                        ev,
                    );
                }
            }));
        });
    }

    // Media keys listener
    let (mk_tx, mk_rx) = mpsc::channel::<MediaKeyEvent>();
    spawn_media_key_listener(mk_tx);
    let cmd_mk = cmd_tx.clone();
    let mk_timer = Timer::default();
    mk_timer.start(slint::TimerMode::Repeated, Duration::from_millis(80), move || {
        while let Ok(ev) = mk_rx.try_recv() {
            match ev {
                MediaKeyEvent::PlayPause => { let _ = cmd_mk.send(Command::TogglePause); }
                MediaKeyEvent::Next => { let _ = cmd_mk.send(Command::Next); }
                MediaKeyEvent::Prev => { let _ = cmd_mk.send(Command::Prev); }
                MediaKeyEvent::Stop => { let _ = cmd_mk.send(Command::Stop); }
            }
        }
    });

    // System tray controller
    let (tr_tx, tr_rx) = mpsc::channel::<TrayEvent>();
    let tray = Rc::new(TrayController::spawn(tr_tx));
    let cmd_tr = cmd_tx.clone();
    let core_tr = core.clone();
    let mw_tr = main_win.as_weak();
    let mnw_tr = mini_win.as_weak();
    let vd_tr = vis_driver.clone();
    let last_ui_vis = Rc::new(Cell::new(true));
    let tr_timer = Timer::default();
    tr_timer.start(slint::TimerMode::Repeated, Duration::from_millis(120), move || {
        while let Ok(ev) = tr_rx.try_recv() {
            match ev {
                TrayEvent::ShowWindow => {
                    if let Some(w) = mw_tr.upgrade() {
                        let _ = w.show();
                        if let Some(m) = mnw_tr.upgrade() {
                            let _ = m.hide();
                        }
                        let _ = cmd_tr.send(Command::SetUiVisible(true));
                        last_ui_vis.set(true);
                        vd_tr.set_ui_visible(true, &mw_tr, &mnw_tr);
                    }
                }
                TrayEvent::TogglePause => { let _ = cmd_tr.send(Command::TogglePause); }
                TrayEvent::NextTrack => { let _ = cmd_tr.send(Command::Next); }
                TrayEvent::Quit => {
                    core_tr.borrow_mut().shutdown();
                    let _ = slint::quit_event_loop();
                }
            }
        }
        let main_vis = mw_tr
            .upgrade()
            .is_some_and(|w| w.window().is_visible() && !w.window().is_minimized());
        let mini_vis = mnw_tr
            .upgrade()
            .is_some_and(|m| m.window().is_visible() && !m.window().is_minimized());
        let vis = main_vis || mini_vis;
        if vis != last_ui_vis.get() {
            last_ui_vis.set(vis);
            let _ = cmd_tr.send(Command::SetUiVisible(vis));
            vd_tr.set_ui_visible(vis, &mw_tr, &mnw_tr);
        }
        if let Some(w) = mw_tr.upgrade() {
            let max_now = w.window().is_maximized();
            if w.get_window_maximized() != max_now {
                w.set_window_maximized(max_now);
            }
        }
    });

    wire_callbacks(&main_win, &mini_win, &ui_cache, &cmd_tx, &vis_driver);

    // Shared close handling (minimize to tray or clean shutdown)
    let close_handler: Rc<dyn Fn() -> CloseRequestResponse> = {
        let uc_close = ui_cache.clone();
        let cmd_close = cmd_tx.clone();
        let core_close = core.clone();
        let mw_close = main_win.as_weak();
        let mnw_close = mini_win.as_weak();
        let vd_close = vis_driver.clone();
        let tray_close = tray.clone();
        Rc::new(move || {
            if uc_close.borrow().minimize_to_tray {
                if let Some(w) = mw_close.upgrade() {
                    let _ = w.hide();
                    let _ = cmd_close.send(Command::SetUiVisible(false));
                    vd_close.set_ui_visible(false, &mw_close, &mnw_close);
                }
                CloseRequestResponse::KeepWindowShown
            } else {
                tray_close.shutdown();
                core_close.borrow_mut().shutdown();
                let _ = slint::quit_event_loop();
                CloseRequestResponse::HideWindow
            }
        })
    };

    {
        let ch = close_handler.clone();
        main_win.window().on_close_requested(move || ch());
    }

    {
        let mw = main_win.as_weak();
        main_win.on_window_minimize(move || {
            if let Some(w) = mw.upgrade() {
                w.window().set_minimized(true);
            }
        });
    }
    {
        let mw = main_win.as_weak();
        main_win.on_window_toggle_maximize(move || {
            if let Some(w) = mw.upgrade() {
                let next = !w.window().is_maximized();
                w.window().set_maximized(next);
                w.set_window_maximized(next);
            }
        });
    }
    {
        let ch = close_handler.clone();
        main_win.on_window_close(move || {
            let _ = ch();
        });
    }

    let mw_mini_close = main_win.as_weak();
    let mn_mini_close = mini_win.as_weak();
    mini_win.window().on_close_requested(move || {
        if let (Some(w), Some(m)) = (mw_mini_close.upgrade(), mn_mini_close.upgrade()) {
            let _ = w.show();
            let _ = m.hide();
        }
        CloseRequestResponse::KeepWindowShown
    });

    main_win.show().expect("gagal menampilkan jendela utama");
    slint::run_event_loop_until_quit().expect("gagal menjalankan Slint loop");
    tray.shutdown();
    core.borrow_mut().shutdown();
}

fn wire_callbacks(
    win: &MainWindow,
    mini: &MiniWindow,
    uc: &Rc<RefCell<UiCache>>,
    cmd_tx: &mpsc::Sender<Command>,
    vis_driver: &Rc<VisualizerDriver>,
) {
    // Search & filter
    let tx = cmd_tx.clone();
    win.on_search_changed(move |q| {
        let _ = tx.send(Command::SetSearchQuery(q.to_string()));
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_filter_selected(move |idx| {
        let f = match idx {
            1 => LibraryFilter::Local,
            2 => LibraryFilter::Stream,
            _ => LibraryFilter::All,
        };
        {
            let mut st = uc_c.borrow_mut();
            st.active_filter = f;
            st.selected_folder_path = None;
            st.selected_playlist_id = None;
        }
        if let Some(w) = mw.upgrade() {
            w.set_active_filter(idx);
            w.set_selected_folder_path("".into());
            w.set_selected_playlist_id(-1);
            w.set_view_title(match idx {
                1 => "Lokal".into(),
                2 => "Stream".into(),
                _ => "Semua lagu".into(),
            });
        }
        let _ = tx.send(Command::SetLibraryFilter(f));
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_folder_selected(move |path| {
        let path_str = path.to_string();
        let label = {
            let mut st = uc_c.borrow_mut();
            st.selected_folder_path = Some(path_str.clone());
            st.selected_playlist_id = None;
            st.active_filter = LibraryFilter::All;
            st.folder_filters
                .iter()
                .find(|f| f.path == path_str)
                .map(|f| f.label.clone())
                .unwrap_or_else(|| path_str.clone())
        };
        if let Some(w) = mw.upgrade() {
            w.set_selected_folder_path(path);
            w.set_selected_playlist_id(-1);
            w.set_view_title(label.into());
        }
        let _ = tx.send(Command::SelectFolderFilter(Some(path_str)));
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_playlist_selected(move |pid| {
        let pid_i64 = pid as i64;
        let name = uc_c
            .borrow()
            .playlists
            .iter()
            .find(|(id, _)| *id == pid_i64)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| "Playlist".into());
        {
            let mut st = uc_c.borrow_mut();
            st.selected_playlist_id = Some(pid_i64);
            st.selected_folder_path = None;
        }
        if let Some(w) = mw.upgrade() {
            w.set_selected_folder_path("".into());
            w.set_selected_playlist_id(pid);
            w.set_view_title(name.into());
        }
        let _ = tx.send(Command::SelectPlaylist(Some(pid_i64)));
    });

    let tx = cmd_tx.clone();
    win.on_create_playlist(move |name| {
        let _ = tx.send(Command::PlaylistOp(PlaylistOp::Create(name.to_string())));
    });

    let tx = cmd_tx.clone();
    win.on_delete_playlist(move |pid| {
        let _ = tx.send(Command::PlaylistOp(PlaylistOp::Delete(pid as i64)));
    });

    let tx = cmd_tx.clone();
    win.on_import_m3u(move || {
        if let Some(p) = pick_open_m3u() {
            let _ = tx.send(Command::PlaylistOp(PlaylistOp::ImportM3u {
                path: p.to_string_lossy().to_string(),
                name: None,
            }));
        }
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_export_m3u(move |pid| {
        let name = uc_c
            .borrow()
            .playlists
            .iter()
            .find(|(id, _)| *id == pid as i64)
            .map(|(_, n)| format!("{n}.m3u8"))
            .unwrap_or_else(|| "playlist.m3u8".into());
        if let Some(p) = pick_save_m3u(&name) {
            let _ = tx.send(Command::PlaylistOp(PlaylistOp::ExportM3u {
                id: pid as i64,
                path: p.to_string_lossy().to_string(),
            }));
        }
    });

    // Track row actions
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_play_track_at(move |idx| {
        let st = uc_c.borrow();
        let ids: Vec<TrackId> = st.visible_tracks.iter().map(|t| t.id).collect();
        let start = (idx.max(0) as usize).min(ids.len().saturating_sub(1));
        if !ids.is_empty() {
            let _ = tx.send(Command::PlayTracksFromList {
                tracks: ids,
                start_index: start,
            });
        }
    });

    let tx = cmd_tx.clone();
    win.on_play_next_track(move |tid| {
        let _ = tx.send(Command::PlayNext(vec![tid as i64]));
    });

    let tx = cmd_tx.clone();
    win.on_add_to_queue(move |tid| {
        let _ = tx.send(Command::AddToQueue(vec![tid as i64]));
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_add_to_active_playlist(move |tid| {
        let st = uc_c.borrow();
        let target_pid = st
            .selected_playlist_id
            .or_else(|| st.playlists.first().map(|(id, _)| *id));
        if let Some(pid) = target_pid {
            let _ = tx.send(Command::PlaylistOp(PlaylistOp::AddTracks {
                id: pid,
                track_ids: vec![tid as i64],
            }));
        }
    });

    let tx = cmd_tx.clone();
    win.on_add_track_to_playlist(move |tid, pid| {
        let _ = tx.send(Command::AddTrackToPlaylist {
            track_id: tid as i64,
            playlist_id: pid as i64,
        });
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_remove_from_playlist(move |tid, row_idx| {
        if let Some(pid) = uc_c.borrow().selected_playlist_id {
            let _ = tx.send(Command::RemoveTrackFromPlaylist {
                playlist_id: pid,
                track_id: tid as i64,
                position_hint: (row_idx >= 0).then_some(row_idx as usize),
            });
        }
    });

    let tx = cmd_tx.clone();
    win.on_delete_track_from_list(move |tid| {
        let _ = tx.send(Command::DeleteTrack(tid as i64));
    });

    let tx = cmd_tx.clone();
    win.on_recheck_track(move |tid| {
        let _ = tx.send(Command::RecheckTrack(tid as i64));
    });

    let tx = cmd_tx.clone();
    win.on_add_link(move |url| {
        let _ = tx.send(Command::AddLink(url.to_string()));
    });

    // Transport
    let tx = cmd_tx.clone();
    win.on_toggle_pause(move || { let _ = tx.send(Command::TogglePause); });
    let tx = cmd_tx.clone();
    win.on_stop_playback(move || { let _ = tx.send(Command::Stop); });
    let tx = cmd_tx.clone();
    win.on_prev_track(move || { let _ = tx.send(Command::Prev); });
    let tx = cmd_tx.clone();
    win.on_next_track(move || { let _ = tx.send(Command::Next); });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_seek_ratio(move |ratio| {
        let dur = uc_c.borrow().current_duration_ms;
        if dur > 0 {
            let target_ms = ((dur as f64) * (ratio.clamp(0.0, 1.0) as f64)).round() as u64;
            let _ = tx.send(Command::Seek(Duration::from_millis(target_ms)));
        }
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_seek_by_ms(move |delta_ms| {
        let st = uc_c.borrow();
        let dur = st.current_duration_ms;
        if dur > 0 {
            let target = (st.current_position_ms + delta_ms as i64).clamp(0, dur) as u64;
            let _ = tx.send(Command::Seek(Duration::from_millis(target)));
        }
    });

    let tx = cmd_tx.clone();
    win.on_set_volume(move |v| { let _ = tx.send(Command::SetVolume(v)); });
    let tx = cmd_tx.clone();
    win.on_toggle_mute(move || { let _ = tx.send(Command::ToggleMute); });

    let tx = cmd_tx.clone();
    let mw = win.as_weak();
    win.on_toggle_shuffle(move || {
        if let Some(w) = mw.upgrade() {
            let next = !w.get_shuffle_on();
            let _ = tx.send(Command::SetShuffle(next));
        }
    });

    let tx = cmd_tx.clone();
    win.on_cycle_repeat(move || { let _ = tx.send(Command::CycleRepeat); });

    // Output devices
    let tx = cmd_tx.clone();
    win.on_select_follow_default(move || {
        let _ = tx.send(Command::SetDevice(DeviceSel::FollowWindowsDefault));
    });
    let tx = cmd_tx.clone();
    win.on_select_device(move |eid| {
        let _ = tx.send(Command::SetDevice(DeviceSel::Endpoint(eid.to_string())));
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_remember_profiles(move || {
        let mut st = uc_c.borrow_mut();
        st.remember_profiles = !st.remember_profiles;
        let _ = tx.send(Command::SetDevicePreferences {
            remember_profiles: st.remember_profiles,
            auto_switch: st.auto_switch,
        });
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_auto_switch(move || {
        let mut st = uc_c.borrow_mut();
        st.auto_switch = !st.auto_switch;
        let _ = tx.send(Command::SetDevicePreferences {
            remember_profiles: st.remember_profiles,
            auto_switch: st.auto_switch,
        });
    });

    // Lyrics & Queue
    let tx = cmd_tx.clone();
    win.on_seek_lyric_ms(move |ms| {
        if ms >= 0 {
            let _ = tx.send(Command::Seek(Duration::from_millis(ms as u64)));
        }
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_adjust_lyrics_offset(move |delta| {
        let mut st = uc_c.borrow_mut();
        let tid = st.current_track.as_ref().map(|t| t.id);
        if let Some(track_id) = tid {
            st.lyrics_offset_ms += delta as i64;
            let _ = tx.send(Command::SetLyricsOffset {
                track_id,
                offset_ms: st.lyrics_offset_ms,
            });
        }
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_fetch_lyrics_manual(move || {
        if let Some(ref t) = uc_c.borrow().current_track {
            let _ = tx.send(Command::FetchLyricsManual(t.id));
        }
    });
    let tx = cmd_tx.clone();
    win.on_play_queue_index(move |idx| {
        let _ = tx.send(Command::PlayQueueIndex(idx.max(0) as usize));
    });
    let tx = cmd_tx.clone();
    win.on_remove_queue_index(move |idx| {
        let _ = tx.send(Command::RemoveFromQueue(idx.max(0) as usize));
    });
    let tx = cmd_tx.clone();
    win.on_move_queue_item(move |from, to| {
        let _ = tx.send(Command::ReorderQueue {
            from: from.max(0) as usize,
            to: to.max(0) as usize,
        });
    });
    let tx = cmd_tx.clone();
    win.on_clear_queue(move || { let _ = tx.send(Command::ClearQueue); });

    // EQ
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_eq_enabled(move || {
        let mut st = uc_c.borrow_mut();
        st.eq_state.enabled = !st.eq_state.enabled;
        let _ = tx.send(Command::SetEq(st.eq_state.clone()));
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_eq_auto_preamp(move || {
        let mut st = uc_c.borrow_mut();
        st.eq_state.auto_preamp = !st.eq_state.auto_preamp;
        let _ = tx.send(Command::SetEq(st.eq_state.clone()));
    });
    let tx = cmd_tx.clone();
    win.on_select_eq_preset(move |p| {
        let _ = tx.send(Command::SelectEqPreset(p.to_string()));
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_set_eq_band(move |idx, gain| {
        let mut st = uc_c.borrow_mut();
        if (0..10).contains(&idx) {
            st.eq_state.gains_db[idx as usize] = gain.clamp(-12.0, 12.0);
            st.eq_state.enabled = true;
            st.eq_state.preset_name = "Kustom".into();
            let _ = tx.send(Command::SetEq(st.eq_state.clone()));
        }
    });
    let tx = cmd_tx.clone();
    win.on_save_eq_preset(move |name| {
        let _ = tx.send(Command::SaveEqPreset { name: name.to_string() });
    });

    // Settings
    let tx = cmd_tx.clone();
    win.on_add_folder(move || {
        if let Some(p) = pick_folder("Pilih Folder Musik") {
            let _ = tx.send(Command::AddFolder(p.to_string_lossy().to_string()));
        }
    });
    let tx = cmd_tx.clone();
    win.on_remove_folder(move |f| {
        let _ = tx.send(Command::RemoveFolder(f.to_string()));
    });
    let tx = cmd_tx.clone();
    win.on_rescan_library(move || { let _ = tx.send(Command::ScanLibrary); });
    let tx = cmd_tx.clone();
    win.on_set_crossfade_secs(move |secs| {
        let _ = tx.send(Command::SetCrossfade(Duration::from_secs(secs.max(0) as u64)));
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_silence_trim(move || {
        let mut st = uc_c.borrow_mut();
        st.silence_enabled = !st.silence_enabled;
        let _ = tx.send(Command::SetSilenceTrim {
            enabled: st.silence_enabled,
            threshold_db: st.silence_thresh_db,
            min_silence_ms: st.silence_min_ms,
        });
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_lyrics_auto(move || {
        let mut st = uc_c.borrow_mut();
        st.lyrics_auto_fetch = !st.lyrics_auto_fetch;
        let _ = tx.send(Command::SetLyricsConfig {
            auto_fetch: st.lyrics_auto_fetch,
            save_sidecar: st.lyrics_save_sidecar,
        });
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_lyrics_sidecar(move || {
        let mut st = uc_c.borrow_mut();
        st.lyrics_save_sidecar = !st.lyrics_save_sidecar;
        let _ = tx.send(Command::SetLyricsConfig {
            auto_fetch: st.lyrics_auto_fetch,
            save_sidecar: st.lyrics_save_sidecar,
        });
    });
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_toggle_minimize_tray(move || {
        let mut st = uc_c.borrow_mut();
        st.minimize_to_tray = !st.minimize_to_tray;
        if let Some(w) = mw.upgrade() {
            w.set_minimize_to_tray(st.minimize_to_tray);
        }
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    win.on_toggle_theme(move || {
        let mut st = uc_c.borrow_mut();
        st.is_dark = !st.is_dark;
        let theme = if st.is_dark { "dark" } else { "light" };
        let _ = tx.send(Command::SetTheme(theme.into()));
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    let vd_c = vis_driver.clone();
    let mw_v = win.as_weak();
    let mnw_v = mini.as_weak();
    win.on_toggle_visualizer(move || {
        let next = {
            let mut st = uc_c.borrow_mut();
            st.visualizer_enabled = !st.visualizer_enabled;
            st.visualizer_enabled
        };
        vd_c.set_enabled(next, &mw_v, &mnw_v);
        let _ = tx.send(Command::SetVisualizerEnabled(next));
    });
    let tx = cmd_tx.clone();
    win.on_update_ytdlp(move || { let _ = tx.send(Command::UpdateYtDlp); });

    // Sleep Timer
    let tx = cmd_tx.clone();
    win.on_set_sleep_minutes(move |m| {
        let _ = tx.send(Command::SetSleepTimer(Some(m.max(1) as u32)));
    });
    let tx = cmd_tx.clone();
    win.on_cancel_sleep_timer(move || {
        let _ = tx.send(Command::SetSleepTimer(None));
    });

    // Mini mode
    let mw = win.as_weak();
    let mnw = mini.as_weak();
    let tx = cmd_tx.clone();
    win.on_open_mini_mode(move || {
        if let (Some(w), Some(m)) = (mw.upgrade(), mnw.upgrade()) {
            let _ = m.show();
            let _ = w.hide();
            let _ = tx.send(Command::SetUiVisible(true));
        }
    });
    let tx = cmd_tx.clone();
    mini.on_toggle_pause(move || { let _ = tx.send(Command::TogglePause); });
    let tx = cmd_tx.clone();
    mini.on_prev_track(move || { let _ = tx.send(Command::Prev); });
    let tx = cmd_tx.clone();
    mini.on_next_track(move || { let _ = tx.send(Command::Next); });
    let mw = win.as_weak();
    let mnw = mini.as_weak();
    mini.on_expand_main(move || {
        if let (Some(w), Some(m)) = (mw.upgrade(), mnw.upgrade()) {
            let _ = w.show();
            let _ = m.hide();
        }
    });

    // Smart Paste & Playlist Confirm
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_check_smart_paste_shortcut(move || {
        if let Some(txt) = read_clipboard_text() {
            let trimmed = txt.trim().to_string();
            if is_supported_smart_paste_url(&trimmed) {
                uc_c.borrow_mut().smart_paste_url = trimmed.clone();
                if let Some(w) = mw.upgrade() {
                    w.set_smart_paste_url(trimmed.into());
                }
            }
        }
    });
    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_accept_smart_paste(move || {
        let url = std::mem::take(&mut uc_c.borrow_mut().smart_paste_url);
        if let Some(w) = mw.upgrade() {
            w.set_smart_paste_url("".into());
        }
        if !url.is_empty() {
            let _ = tx.send(Command::AddLink(url));
        }
    });
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_dismiss_smart_paste(move || {
        uc_c.borrow_mut().smart_paste_url.clear();
        if let Some(w) = mw.upgrade() {
            w.set_smart_paste_url("".into());
        }
    });

    let tx = cmd_tx.clone();
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_confirm_playlist_import(move || {
        if let Some((title, urls)) = uc_c.borrow_mut().pending_playlist.take() {
            let _ = tx.send(Command::ConfirmAddPlaylistLinks { name: title, urls });
        }
        if let Some(w) = mw.upgrade() {
            w.set_show_playlist_confirm(false);
        }
    });
    let uc_c = uc.clone();
    let mw = win.as_weak();
    win.on_cancel_playlist_import(move || {
        uc_c.borrow_mut().pending_playlist = None;
        if let Some(w) = mw.upgrade() {
            w.set_show_playlist_confirm(false);
        }
    });
}

fn handle_core_event(
    win: &MainWindow,
    mini: Option<&MiniWindow>,
    uc: &Rc<RefCell<UiCache>>,
    toast_timer: &Rc<Timer>,
    vis_driver: &Rc<VisualizerDriver>,
    main_w: &slint::Weak<MainWindow>,
    mini_w: &slint::Weak<MiniWindow>,
    ev: Event,
) {
    match ev {
        Event::PositionChanged {
            position_ms,
            duration_ms,
        } => {
            let dur = if duration_ms > 0 {
                duration_ms
            } else {
                uc.borrow().current_duration_ms
            };
            {
                let mut st = uc.borrow_mut();
                st.current_position_ms = position_ms;
                st.current_duration_ms = dur;
            }
            win.set_elapsed_text(format_duration_ms(Some(position_ms)).into());
            win.set_duration_text(format_duration_ms(Some(dur)).into());
            let ratio = if dur > 0 {
                (position_ms as f32 / dur as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            win.set_progress_ratio(ratio);
        }
        Event::TrackChanged { track, cover_rgba } => {
            let active_id = track.as_ref().map(|t| t.id);
            {
                let mut st = uc.borrow_mut();
                st.current_track = track.clone();
                st.current_position_ms = 0;
                st.current_duration_ms = track.as_ref().and_then(|t| t.duration_ms).unwrap_or(0);
            }
            if let Some(t) = track {
                win.set_current_title(t.title.clone().into());
                win.set_current_artist(t.display_artist().into());
                win.set_current_album(t.display_album().into());
                win.set_duration_text(format_duration_ms(t.duration_ms).into());
                win.set_elapsed_text("0:00".into());
                win.set_progress_ratio(0.0);

                let tech = match t.kind {
                    TrackKind::Local => format!(
                        "{} · {} Hz · {} ch · {} bit · {} kbps",
                        t.format.as_deref().unwrap_or("-"),
                        t.sample_rate.unwrap_or(0),
                        t.channels.unwrap_or(0),
                        t.bit_depth.unwrap_or(16),
                        t.bitrate_kbps.unwrap_or(0),
                    ),
                    TrackKind::Stream => format!(
                        "Stream RAM ({}) · tanpa cache disk",
                        t.source_chip()
                    ),
                };
                win.set_current_tech_summary(tech.into());
                win.set_current_source_detail(
                    t.path
                        .clone()
                        .or(t.source_url.clone())
                        .unwrap_or_default()
                        .into(),
                );
                if let Some(m) = mini {
                    m.set_track_title(t.title.clone().into());
                    m.set_track_artist(t.display_artist().into());
                    m.set_active_lyric("".into());
                }
            } else {
                win.set_current_title("Siap memutar".into());
                win.set_current_artist("Pilih lagu atau tempel tautan stream".into());
                win.set_current_album("".into());
                win.set_duration_text("0:00".into());
                win.set_elapsed_text("0:00".into());
                win.set_progress_ratio(0.0);
                win.set_current_tech_summary("".into());
                win.set_current_source_detail("".into());
                if let Some(m) = mini {
                    m.set_track_title("Siap memutar".into());
                    m.set_track_artist("".into());
                    m.set_active_lyric("".into());
                }
            }
            if let Some((w, h, rgba)) = cover_rgba {
                let buf = SharedPixelBuffer::clone_from_slice(&rgba, w, h);
                win.set_current_cover(Image::from_rgba8(buf));
                if let Some(blur) = oplos_library::make_blurred_backdrop(&rgba, w, h) {
                    let b_buf = SharedPixelBuffer::clone_from_slice(&blur.rgba, blur.width, blur.height);
                    let b_img = Image::from_rgba8(b_buf);
                    win.set_blurred_cover(b_img.clone());
                    if let Some(m) = mini {
                        m.set_blurred_cover(b_img);
                        m.set_has_cover(true);
                    }
                }
                win.set_has_cover(true);
            } else {
                win.set_has_cover(false);
                if let Some(m) = mini {
                    m.set_has_cover(false);
                }
            }
            // Refresh playing indicator in track list
            let cur_tracks = uc.borrow().visible_tracks.clone();
            apply_track_rows(win, &cur_tracks, active_id);
        }
        Event::StateChanged(ps) => {
            let playing = ps == PlayState::Playing;
            if ps == PlayState::Stopped {
                uc.borrow_mut().current_position_ms = 0;
            }
            win.set_is_playing(playing);
            win.set_is_buffering(ps == PlayState::Buffering);
            if let Some(m) = mini {
                m.set_is_playing(playing);
            }
            vis_driver.set_playing(playing, main_w, mini_w);
        }
        Event::VolumeChanged { volume, muted } => {
            win.set_volume(volume);
            win.set_is_muted(muted);
        }
        Event::PlaybackModesChanged { shuffle, repeat } => {
            win.set_shuffle_on(shuffle);
            win.set_repeat_mode(match repeat {
                RepeatMode::Off => 0,
                RepeatMode::All => 1,
                RepeatMode::One => 2,
            });
        }
        Event::CrossfadeChanged(ms) => {
            win.set_crossfade_secs((ms / 1000) as i32);
        }
        Event::EqChanged { state, presets } => {
            uc.borrow_mut().eq_state = state.clone();
            win.set_eq_enabled(state.enabled);
            win.set_eq_auto_preamp(state.auto_preamp);
            win.set_eq_active_preset(state.preset_name.clone().into());
            let preamp = state.effective_preamp_db();
            win.set_eq_preamp_label(
                format!("Auto-preamp anti-clipping ({:+.1} dB)", preamp).into(),
            );
            let pnames: Vec<SharedString> = presets.iter().map(|p| p.name.clone().into()).collect();
            win.set_eq_preset_names(ModelRc::from(Rc::new(VecModel::from(pnames))));

            let labels = ["32", "64", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
            let bands: Vec<EqBandItem> = EQ_FREQUENCIES_HZ
                .iter()
                .enumerate()
                .map(|(i, _)| EqBandItem {
                    index: i as i32,
                    label: labels[i].into(),
                    gain_db: state.gains_db[i],
                })
                .collect();
            win.set_eq_bands(ModelRc::from(Rc::new(VecModel::from(bands))));
        }
        Event::QueueChanged {
            items,
            current_index,
        } => {
            let rows: Vec<QueueRow> = items
                .iter()
                .enumerate()
                .map(|(i, t)| QueueRow {
                    index: i as i32,
                    track_id: t.id as i32,
                    title: t.title.clone().into(),
                    artist: t.display_artist().into(),
                    chip: t.source_chip().into(),
                    duration_text: format_duration_ms(t.duration_ms).into(),
                    is_current: current_index == Some(i),
                })
                .collect();
            win.set_queue_items(ModelRc::from(Rc::new(VecModel::from(rows))));
        }
        Event::DevicesChanged(devs) => {
            let items: Vec<DeviceItem> = devs
                .iter()
                .map(|d| DeviceItem {
                    endpoint_id: d.endpoint_id.clone().into(),
                    name: d.friendly_name.clone().into(),
                    form_factor: match d.form_factor {
                        DeviceFormFactor::Speakers => "speakers".into(),
                        DeviceFormFactor::Headphones => "headphones".into(),
                        DeviceFormFactor::Hdmi => "hdmi".into(),
                        DeviceFormFactor::Unknown => "unknown".into(),
                    },
                    sample_rate_text: format!("{} Hz · {} ch", d.sample_rate, d.channels).into(),
                    is_default: d.is_default,
                    is_active: d.is_active,
                })
                .collect();
            win.set_devices(ModelRc::from(Rc::new(VecModel::from(items))));
        }
        Event::DeviceSwitched {
            active,
            sel,
            switching,
        } => {
            win.set_is_device_switching(switching);
            win.set_follow_windows_default(sel == DeviceSel::FollowWindowsDefault);
            if let Some(d) = active {
                win.set_active_device_name(d.friendly_name.into());
                win.set_active_device_form_factor(match d.form_factor {
                    DeviceFormFactor::Speakers => "speakers".into(),
                    DeviceFormFactor::Headphones => "headphones".into(),
                    DeviceFormFactor::Hdmi => "hdmi".into(),
                    DeviceFormFactor::Unknown => "unknown".into(),
                });
            }
        }
        Event::LibrarySnapshot {
            tracks,
            folders,
            folder_filters,
            active_filter,
            selected_folder,
            counts,
        } => {
            win.set_count_all(counts.0 as i32);
            win.set_count_local(counts.1 as i32);
            win.set_count_stream(counts.2 as i32);
            let fl: Vec<SharedString> = folders.into_iter().map(Into::into).collect();
            win.set_library_folders(ModelRc::from(Rc::new(VecModel::from(fl))));

            let ff_rows: Vec<FolderFilterItem> = folder_filters
                .iter()
                .map(|f| FolderFilterItem {
                    path: f.path.clone().into(),
                    label: f.label.clone().into(),
                    count: f.count as i32,
                    is_subfolder: f.is_subfolder,
                })
                .collect();
            win.set_folder_filters(ModelRc::from(Rc::new(VecModel::from(ff_rows))));

            let filter_idx = match active_filter {
                LibraryFilter::Local => 1,
                LibraryFilter::Stream => 2,
                LibraryFilter::All => 0,
            };
            {
                let mut st = uc.borrow_mut();
                st.folder_filters = folder_filters.clone();
                st.active_filter = active_filter;
                st.selected_folder_path = selected_folder.clone();
            }
            win.set_active_filter(filter_idx);
            win.set_selected_folder_path(selected_folder.as_deref().unwrap_or("").into());

            if uc.borrow().selected_playlist_id.is_none() {
                let title = if let Some(ref sf) = selected_folder {
                    folder_filters
                        .iter()
                        .find(|f| &f.path == sf)
                        .map(|f| f.label.clone())
                        .unwrap_or_else(|| sf.clone())
                } else {
                    match active_filter {
                        LibraryFilter::Local => "Lokal".to_string(),
                        LibraryFilter::Stream => "Stream".to_string(),
                        LibraryFilter::All => "Semua lagu".to_string(),
                    }
                };
                win.set_view_title(title.into());
                uc.borrow_mut().visible_tracks = tracks.clone();
                let active_id = uc.borrow().current_track.as_ref().map(|t| t.id);
                apply_track_rows(win, &tracks, active_id);
            }
        }
        Event::PlaylistTracksLoaded {
            playlist_id,
            tracks,
        } => {
            if let Some(pid) = playlist_id {
                let name = uc
                    .borrow()
                    .playlists
                    .iter()
                    .find(|(id, _)| *id == pid)
                    .map(|(_, n)| n.clone());
                {
                    let mut st = uc.borrow_mut();
                    st.selected_playlist_id = Some(pid);
                    st.selected_folder_path = None;
                }
                win.set_selected_folder_path("".into());
                win.set_selected_playlist_id(pid as i32);
                if let Some(n) = name {
                    win.set_view_title(n.into());
                }
            }
            uc.borrow_mut().visible_tracks = tracks.clone();
            let active_id = uc.borrow().current_track.as_ref().map(|t| t.id);
            apply_track_rows(win, &tracks, active_id);
        }
        Event::PlaylistsSnapshot(pls) => {
            uc.borrow_mut().playlists = pls.iter().map(|p| (p.id, p.name.clone())).collect();
            let items: Vec<PlaylistItem> = pls
                .into_iter()
                .map(|p| PlaylistItem {
                    id: p.id as i32,
                    name: p.name.into(),
                    count: p.track_count as i32,
                })
                .collect();
            win.set_playlists(ModelRc::from(Rc::new(VecModel::from(items))));
        }
        Event::StreamResolving(url) => {
            win.set_toast_is_error(false);
            win.set_toast_text(format!("Mengambil info stream: {url}").into());
        }
        Event::PendingPlaylistConfirmation { title, urls } => {
            let count = urls.len() as i32;
            uc.borrow_mut().pending_playlist = Some((title.clone(), urls));
            win.set_pending_playlist_title(title.into());
            win.set_pending_playlist_count(count);
            win.set_show_playlist_confirm(true);
        }
        Event::StreamHealthChanged { state, message } => {
            if state == StreamHealthState::Degraded {
                win.set_stream_banner_text(
                    message.unwrap_or_else(|| "Streaming bermasalah".into()).into(),
                );
            } else {
                win.set_stream_banner_text("".into());
            }
        }
        Event::LyricsReady {
            track_id: _,
            lyrics,
            status,
        } => {
            win.set_lyrics_status(status.into());
            if let Some(lyr) = lyrics {
                uc.borrow_mut().lyrics_offset_ms = lyr.offset_ms;
                win.set_lyrics_offset_ms(lyr.offset_ms as i32);
                let is_synced = lyr.kind == LyricsKind::Synced;
                let rows: Vec<LyricRow> = lyr
                    .lines
                    .into_iter()
                    .enumerate()
                    .map(|(i, l)| LyricRow {
                        index: i as i32,
                        t_ms: l.t_ms as i32,
                        text: l.text.into(),
                        is_active: false,
                        is_synced,
                    })
                    .collect();
                win.set_lyrics_lines(ModelRc::from(Rc::new(VecModel::from(rows))));
            } else {
                win.set_lyrics_lines(ModelRc::from(Rc::new(VecModel::<LyricRow>::default())));
            }
        }
        Event::LyricsActiveLine(active_idx) => {
            let model = win.get_lyrics_lines();
            let mut active_text = String::new();
            for i in 0..model.row_count() {
                if let Some(mut row) = model.row_data(i) {
                    let is_act = active_idx == Some(i);
                    if is_act {
                        active_text = row.text.to_string();
                    }
                    if row.is_active != is_act {
                        row.is_active = is_act;
                        model.set_row_data(i, row);
                    }
                }
            }
            if let Some(m) = mini {
                m.set_active_lyric(active_text.into());
            }
        }
        Event::YtDlpStatus(st) => {
            let txt = match st {
                YtDlpStatus::Ready {
                    version,
                    js_runtime,
                } => format!("yt-dlp {version} · runtime JS: {js_runtime}"),
                YtDlpStatus::Checking => "Memeriksa pembaruan yt-dlp...".into(),
                YtDlpStatus::Updating => "Memperbarui yt-dlp...".into(),
                YtDlpStatus::Downloading { progress, detail } => {
                    format!("Mengunduh {detail} ({:.0}%)", progress * 100.0)
                }
                YtDlpStatus::Error(e) => format!("yt-dlp bermasalah: {e}"),
            };
            win.set_ytdlp_status_text(txt.into());
        }
        Event::SleepTimerTick { remaining_secs } => {
            if let Some(secs) = remaining_secs {
                let m = secs / 60;
                let s = secs % 60;
                win.set_sleep_timer_label(format!("{m}:{s:02}").into());
            } else {
                win.set_sleep_timer_label("".into());
            }
        }
        Event::ConfigChanged(cfg) => {
            let is_dark = cfg.ui.theme != "light";
            let vis_enabled = cfg.ui.visualizer_enabled;
            {
                let mut st = uc.borrow_mut();
                st.is_dark = is_dark;
                st.visualizer_enabled = vis_enabled;
                st.remember_profiles = cfg.audio.remember_device_profiles;
                st.auto_switch = cfg.audio.auto_switch_device;
                st.silence_enabled = cfg.silence_trim.enabled;
                st.silence_thresh_db = cfg.silence_trim.threshold_db;
                st.silence_min_ms = cfg.silence_trim.min_silence_ms;
                st.lyrics_auto_fetch = cfg.lyrics.auto_fetch;
                st.lyrics_save_sidecar = cfg.lyrics.save_sidecar;
            }
            win.global::<Theme>().set_is_dark(is_dark);
            vis_driver.set_is_dark(is_dark, main_w, mini_w);
            vis_driver.set_enabled(vis_enabled, main_w, mini_w);
            win.set_volume(cfg.audio.volume);
            win.set_crossfade_secs((cfg.audio.crossfade_ms / 1000) as i32);
            win.set_silence_trim_enabled(cfg.silence_trim.enabled);
            win.set_lyrics_auto_fetch(cfg.lyrics.auto_fetch);
            win.set_lyrics_save_sidecar(cfg.lyrics.save_sidecar);
            win.set_remember_device_profiles(cfg.audio.remember_device_profiles);
            win.set_auto_switch_device(cfg.audio.auto_switch_device);
        }
        Event::Toast(kind, msg) => {
            win.set_toast_is_error(matches!(kind, ToastKind::Error | ToastKind::Warning));
            win.set_toast_text(msg.into());
            let mw = win.as_weak();
            toast_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(3500), move || {
                if let Some(w) = mw.upgrade() {
                    w.set_toast_text("".into());
                }
            });
        }
        Event::Error(err) => {
            win.set_toast_is_error(true);
            win.set_toast_text(err.to_string().into());
        }
        _ => {}
    }
}

fn apply_track_rows(win: &MainWindow, tracks: &[TrackInfo], active_id: Option<TrackId>) {
    let rows: Vec<TrackRow> = tracks
        .iter()
        .enumerate()
        .map(|(i, t)| TrackRow {
            id: t.id as i32,
            index: (i + 1) as i32,
            title: t.title.clone().into(),
            artist: t.display_artist().into(),
            album: t.display_album().into(),
            chip: t.source_chip().into(),
            is_stream: t.kind == TrackKind::Stream,
            is_unavailable: t.availability == Availability::Unavailable,
            unavailable_reason: t
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "Tidak tersedia".into())
                .into(),
            duration_text: format_duration_ms(t.duration_ms).into(),
            is_playing: active_id == Some(t.id),
        })
        .collect();
    win.set_tracks(ModelRc::from(Rc::new(VecModel::from(rows))));
}
