use crate::decoder::LocalDecoder;
use oplos_core::config::SilenceTrimConfig;
use std::path::Path;

const WINDOW_MS: u64 = 50;

pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

pub fn analyze_tail_silence(
    path: &Path,
    duration_ms: i64,
    cfg: &SilenceTrimConfig,
) -> Option<i64> {
    if !cfg.enabled || duration_ms <= 0 {
        return Some(duration_ms);
    }

    let mut dec = LocalDecoder::open(path).ok()?;
    let scan_window_ms = 120_000_i64;
    let start_ms = (duration_ms - scan_window_ms).max(0);
    if start_ms > 0 {
        let _ = dec.seek_ms(start_ms as u64);
    }

    let threshold_lin = db_to_linear(cfg.threshold_db);
    let threshold_sq = threshold_lin * threshold_lin;
    let window_frames = ((48_000 * WINDOW_MS) / 1000) as usize;
    let window_samples = window_frames * 2;

    let mut pcm_buf = vec![0.0_f32; 8192];
    let mut accum_sq = 0.0_f64;
    let mut accum_samples = 0usize;
    let mut current_window_start_ms = start_ms;
    let mut last_audio_end_ms: Option<i64> = None;

    loop {
        let n = dec.read_interleaved_48k(&mut pcm_buf);
        if n == 0 {
            break;
        }
        for &s in &pcm_buf[..n] {
            accum_sq += (s * s) as f64;
            accum_samples += 1;
            if accum_samples >= window_samples {
                let mean_sq = (accum_sq / accum_samples as f64) as f32;
                let win_end = current_window_start_ms + WINDOW_MS as i64;
                if mean_sq >= threshold_sq {
                    last_audio_end_ms = Some(win_end);
                }
                current_window_start_ms = win_end;
                accum_sq = 0.0;
                accum_samples = 0;
            }
        }
    }

    if accum_samples > 0 {
        let mean_sq = (accum_sq / accum_samples as f64) as f32;
        if mean_sq >= threshold_sq {
            let win_len_ms = ((accum_samples / 2) as i64 * 1000) / 48_000;
            last_audio_end_ms = Some(current_window_start_ms + win_len_ms);
        }
    }

    let last_ms = last_audio_end_ms.unwrap_or(duration_ms);
    if duration_ms - last_ms >= cfg.min_silence_ms as i64 {
        Some((last_ms + cfg.tail_pad_ms as i64).min(duration_ms))
    } else {
        Some(duration_ms)
    }
}

pub fn detect_last_audio_in_pcm(
    samples_stereo_48k: &[f32],
    threshold_db: f32,
    min_silence_ms: u64,
    tail_pad_ms: u64,
) -> i64 {
    let total_ms = ((samples_stereo_48k.len() / 2) as i64 * 1000) / 48_000;
    let window_samples = ((48_000 * WINDOW_MS) / 1000) as usize * 2;
    let thresh_sq = db_to_linear(threshold_db).powi(2);

    let mut last_audio_ms = 0_i64;
    for (idx, chunk) in samples_stereo_48k.chunks(window_samples).enumerate() {
        let sum_sq: f64 = chunk.iter().map(|&s| (s * s) as f64).sum();
        let mean_sq = (sum_sq / chunk.len() as f64) as f32;
        if mean_sq >= thresh_sq {
            last_audio_ms = ((idx as i64 + 1) * WINDOW_MS as i64).min(total_ms);
        }
    }

    if total_ms - last_audio_ms >= min_silence_ms as i64 {
        (last_audio_ms + tail_pad_ms as i64).min(total_ms)
    } else {
        total_ms
    }
}

pub struct StreamSilenceMonitor {
    threshold_sq: f32,
    min_silence_samples: usize,
    quiet_samples: usize,
}

impl StreamSilenceMonitor {
    pub fn new(threshold_db: f32, min_silence_ms: u64) -> Self {
        Self {
            threshold_sq: db_to_linear(threshold_db).powi(2),
            min_silence_samples: ((48_000 * min_silence_ms) / 1000) as usize * 2,
            quiet_samples: 0,
        }
    }

    pub fn update(&mut self, buf: &[f32], position_ms: i64, duration_ms: i64) -> bool {
        // Only treat sustained silence as end-of-track in the tail section so quiet mid-song bridges aren't skipped
        let tail_threshold_ms = if duration_ms > 30_000 {
            (duration_ms - 20_000).max((duration_ms * 3) / 4)
        } else {
            (duration_ms * 3) / 4
        };
        if duration_ms <= 0 || position_ms < tail_threshold_ms {
            self.quiet_samples = 0;
            return false;
        }
        let sum_sq: f64 = buf.iter().map(|&s| (s * s) as f64).sum();
        let mean_sq = if buf.is_empty() {
            0.0
        } else {
            (sum_sq / buf.len() as f64) as f32
        };
        if mean_sq < self.threshold_sq {
            self.quiet_samples += buf.len();
            self.quiet_samples >= self.min_silence_samples
        } else {
            self.quiet_samples = 0;
            false
        }
    }

    pub fn reset(&mut self) {
        self.quiet_samples = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_long_trailing_silence_but_preserves_hidden_track() {
        // 2s tone + 6s silence -> should trim around 2500 ms
        let mut pcm = Vec::new();
        for i in 0..(48_000 * 2) {
            let v = (i as f32 * 0.05).sin() * 0.3;
            pcm.push(v);
            pcm.push(v);
        }
        pcm.resize(pcm.len() + 48_000 * 6 * 2, 0.0);
        let trimmed = detect_last_audio_in_pcm(&pcm, -50.0, 4000, 500);
        assert!((2400..=2600).contains(&trimmed), "got {trimmed}");

        // Add hidden track at the end -> should NOT trim middle silence
        for i in 0..48_000 {
            let v = (i as f32 * 0.05).sin() * 0.2;
            pcm.push(v);
            pcm.push(v);
        }
        let total_ms = ((pcm.len() / 2) as i64 * 1000) / 48_000;
        let not_trimmed = detect_last_audio_in_pcm(&pcm, -50.0, 4000, 500);
        assert_eq!(not_trimmed, total_ms);
    }

    #[test]
    fn stream_silence_monitor_ignores_mid_song_quiet_section() {
        let mut mon = StreamSilenceMonitor::new(-50.0, 1000);
        let quiet = vec![0.0_f32; 48_000 * 2 * 2]; // 2 seconds of silence
        // At 60% of a 120s track (72s), quiet bridge must NOT trigger early skip
        assert!(!mon.update(&quiet, 72_000, 120_000));
        // In the final tail (110s of 120s), sustained silence triggers skip
        assert!(mon.update(&quiet, 110_000, 120_000));
    }
}
