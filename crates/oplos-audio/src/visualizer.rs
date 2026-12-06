use std::f32::consts::PI;
use std::sync::atomic::{AtomicU32, Ordering};

pub const VIS_BANDS: usize = 16;
pub const VIS_WAVE_POINTS: usize = 64;
const VIS_BLOCK_FRAMES: usize = 480;
const SAMPLE_RATE_HZ: f32 = 48_000.0;

const BAND_FREQS_HZ: [f32; VIS_BANDS] = [
    60.0, 95.0, 145.0, 220.0, 330.0, 480.0, 700.0, 1000.0, 1450.0, 2100.0, 3000.0, 4300.0, 6200.0,
    8800.0, 12500.0, 16500.0,
];

#[derive(Debug, Clone, Copy)]
pub struct VisualizerSnapshot {
    pub bands: [f32; VIS_BANDS],
    pub wave: [f32; VIS_WAVE_POINTS],
    pub bass: f32,
    pub mid: f32,
    pub high: f32,
    pub rms: f32,
}

impl Default for VisualizerSnapshot {
    fn default() -> Self {
        Self {
            bands: [0.0; VIS_BANDS],
            wave: [0.0; VIS_WAVE_POINTS],
            bass: 0.0,
            mid: 0.0,
            high: 0.0,
            rms: 0.0,
        }
    }
}

/// Lock-free atomic telemetry shared between the audio mixer thread and the UI thread.
pub struct VisualizerTelemetry {
    bands: [AtomicU32; VIS_BANDS],
    wave: [AtomicU32; VIS_WAVE_POINTS],
    bass: AtomicU32,
    mid: AtomicU32,
    high: AtomicU32,
    rms: AtomicU32,
}

impl Default for VisualizerTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualizerTelemetry {
    pub fn new() -> Self {
        Self {
            bands: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            wave: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            bass: AtomicU32::new(0.0_f32.to_bits()),
            mid: AtomicU32::new(0.0_f32.to_bits()),
            high: AtomicU32::new(0.0_f32.to_bits()),
            rms: AtomicU32::new(0.0_f32.to_bits()),
        }
    }

    pub fn clear(&self) {
        let zero = 0.0_f32.to_bits();
        for b in &self.bands {
            b.store(zero, Ordering::Relaxed);
        }
        for w in &self.wave {
            w.store(zero, Ordering::Relaxed);
        }
        self.bass.store(zero, Ordering::Relaxed);
        self.mid.store(zero, Ordering::Relaxed);
        self.high.store(zero, Ordering::Relaxed);
        self.rms.store(zero, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> VisualizerSnapshot {
        let mut bands = [0.0_f32; VIS_BANDS];
        for (dst, src) in bands.iter_mut().zip(self.bands.iter()) {
            *dst = f32::from_bits(src.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        }
        let mut wave = [0.0_f32; VIS_WAVE_POINTS];
        for (dst, src) in wave.iter_mut().zip(self.wave.iter()) {
            *dst = f32::from_bits(src.load(Ordering::Relaxed)).clamp(-1.0, 1.0);
        }
        VisualizerSnapshot {
            bands,
            wave,
            bass: f32::from_bits(self.bass.load(Ordering::Relaxed)).clamp(0.0, 1.0),
            mid: f32::from_bits(self.mid.load(Ordering::Relaxed)).clamp(0.0, 1.0),
            high: f32::from_bits(self.high.load(Ordering::Relaxed)).clamp(0.0, 1.0),
            rms: f32::from_bits(self.rms.load(Ordering::Relaxed)).clamp(0.0, 1.0),
        }
    }

    fn store_all(
        &self,
        bands: &[f32; VIS_BANDS],
        wave: &[f32; VIS_WAVE_POINTS],
        bass: f32,
        mid: f32,
        high: f32,
        rms: f32,
    ) {
        for (dst, &val) in self.bands.iter().zip(bands.iter()) {
            dst.store(val.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
        for (dst, &val) in self.wave.iter().zip(wave.iter()) {
            dst.store(val.clamp(-1.0, 1.0).to_bits(), Ordering::Relaxed);
        }
        self.bass.store(bass.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        self.mid.store(mid.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        self.high.store(high.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        self.rms.store(rms.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

/// Zero-allocation Goertzel spectrum + smoothed waveform analyzer owned by the mixer thread.
pub struct VisualizerAnalyzer {
    coeffs: [f32; VIS_BANDS],
    hann: [f32; VIS_BLOCK_FRAMES],
    smoothed: [f32; VIS_BANDS],
    smoothed_wave: [f32; VIS_WAVE_POINTS],
    wave_agc_peak: f32,
    smoothed_rms: f32,
}

impl Default for VisualizerAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualizerAnalyzer {
    pub fn new() -> Self {
        let mut coeffs = [0.0_f32; VIS_BANDS];
        for (i, &freq) in BAND_FREQS_HZ.iter().enumerate() {
            let omega = 2.0 * PI * freq / SAMPLE_RATE_HZ;
            coeffs[i] = 2.0 * omega.cos();
        }

        let mut hann = [0.0_f32; VIS_BLOCK_FRAMES];
        let denom = (VIS_BLOCK_FRAMES - 1) as f32;
        for (n, dst) in hann.iter_mut().enumerate() {
            *dst = 0.5 * (1.0 - (2.0 * PI * n as f32 / denom).cos());
        }

        Self {
            coeffs,
            hann,
            smoothed: [0.0; VIS_BANDS],
            smoothed_wave: [0.0; VIS_WAVE_POINTS],
            wave_agc_peak: 0.15,
            smoothed_rms: 0.0,
        }
    }

    /// Analyzes an interleaved stereo 48 kHz block and publishes smoothed levels without allocating.
    pub fn process_interleaved(&mut self, interleaved: &[f32], out: &VisualizerTelemetry) {
        let frames = (interleaved.len() / 2).min(VIS_BLOCK_FRAMES);
        if frames == 0 {
            self.decay(out);
            return;
        }

        let mut raw_mono = [0.0_f32; VIS_BLOCK_FRAMES];
        let mut mono = [0.0_f32; VIS_BLOCK_FRAMES];
        let mut sum_sq = 0.0_f32;
        for (i, frame) in interleaved.chunks_exact(2).take(frames).enumerate() {
            let m = 0.5 * (frame[0] + frame[1]);
            sum_sq += m * m;
            raw_mono[i] = m;
            mono[i] = m * self.hann[i];
        }

        let raw_rms = (sum_sq / frames as f32).sqrt();
        let rms_db = 20.0 * (raw_rms + 1e-5).log10();
        let norm_rms = ((rms_db + 50.0) / 44.0).clamp(0.0, 1.0);
        let rms_alpha = if norm_rms > self.smoothed_rms { 0.45 } else { 0.16 };
        self.smoothed_rms += (norm_rms - self.smoothed_rms) * rms_alpha;

        // Downsample raw mono block into 64 smooth waveform points with gentle AGC + spatial smoothing
        let mut wave_a = [0.0_f32; VIS_WAVE_POINTS];
        let mut block_peak = 0.0_f32;
        for (w_idx, dst) in wave_a.iter_mut().enumerate() {
            let start = (w_idx * frames) / VIS_WAVE_POINTS;
            let end = (((w_idx + 1) * frames) / VIS_WAVE_POINTS).max(start + 1).min(frames);
            let mut acc = 0.0_f32;
            for &s in &raw_mono[start..end] {
                acc += s;
            }
            let avg = acc / (end - start) as f32;
            block_peak = block_peak.max(avg.abs());
            *dst = avg;
        }

        let agc_target = block_peak.max(0.04);
        let agc_alpha = if agc_target > self.wave_agc_peak { 0.25 } else { 0.03 };
        self.wave_agc_peak += (agc_target - self.wave_agc_peak) * agc_alpha;
        let inv_gain = (0.85 / self.wave_agc_peak.max(0.04)).min(10.0);
        for v in &mut wave_a {
            *v = (*v * inv_gain).clamp(-1.0, 1.0);
        }

        // Two-pass 3-tap spatial smoothing for rounded crests/valleys like a soft oscilloscope wave
        let mut wave_b = [0.0_f32; VIS_WAVE_POINTS];
        for _ in 0..2 {
            for i in 0..VIS_WAVE_POINTS {
                let prev = wave_a[i.saturating_sub(1)];
                let curr = wave_a[i];
                let next = wave_a[(i + 1).min(VIS_WAVE_POINTS - 1)];
                wave_b[i] = prev * 0.22 + curr * 0.56 + next * 0.22;
            }
            wave_a = wave_b;
        }

        for (dst, &target) in self.smoothed_wave.iter_mut().zip(wave_a.iter()) {
            *dst += (target - *dst) * 0.52;
        }

        let norm_scale = (frames as f32 * 0.25).max(1.0);
        for (b, &coeff) in self.coeffs.iter().enumerate() {
            let mut s1 = 0.0_f32;
            let mut s2 = 0.0_f32;
            for &sample in &mono[..frames] {
                let s0 = sample + coeff * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let power = (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0);
            let amp = power.sqrt() / norm_scale;
            let db = 20.0 * (amp + 1e-5).log10();
            let tilt_boost = (b as f32 / (VIS_BANDS - 1) as f32) * 6.0;
            let level = ((db + 52.0 + tilt_boost) / 46.0).clamp(0.0, 1.0);

            let alpha = if level > self.smoothed[b] { 0.55 } else { 0.18 };
            self.smoothed[b] += (level - self.smoothed[b]) * alpha;
        }

        let bass = (self.smoothed[0] + self.smoothed[1] + self.smoothed[2] + self.smoothed[3]) * 0.25;
        let mid = (self.smoothed[4]
            + self.smoothed[5]
            + self.smoothed[6]
            + self.smoothed[7]
            + self.smoothed[8]
            + self.smoothed[9]
            + self.smoothed[10])
            / 7.0;
        let high = (self.smoothed[11]
            + self.smoothed[12]
            + self.smoothed[13]
            + self.smoothed[14]
            + self.smoothed[15])
            / 5.0;

        out.store_all(
            &self.smoothed,
            &self.smoothed_wave,
            bass,
            mid,
            high,
            self.smoothed_rms,
        );
    }

    pub fn decay(&mut self, out: &VisualizerTelemetry) {
        self.smoothed_rms *= 0.80;
        if self.smoothed_rms < 0.002 {
            self.smoothed_rms = 0.0;
        }
        for s in &mut self.smoothed {
            *s *= 0.80;
            if *s < 0.002 {
                *s = 0.0;
            }
        }
        for w in &mut self.smoothed_wave {
            *w *= 0.78;
            if w.abs() < 0.002 {
                *w = 0.0;
            }
        }
        let bass = (self.smoothed[0] + self.smoothed[1] + self.smoothed[2] + self.smoothed[3]) * 0.25;
        let mid = (self.smoothed[4]
            + self.smoothed[5]
            + self.smoothed[6]
            + self.smoothed[7]
            + self.smoothed[8]
            + self.smoothed[9]
            + self.smoothed[10])
            / 7.0;
        let high = (self.smoothed[11]
            + self.smoothed[12]
            + self.smoothed[13]
            + self.smoothed[14]
            + self.smoothed[15])
            / 5.0;
        out.store_all(
            &self.smoothed,
            &self.smoothed_wave,
            bass,
            mid,
            high,
            self.smoothed_rms,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_stereo(freq_hz: f32, amp: f32, frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let s = amp * (2.0 * PI * freq_hz * n as f32 / SAMPLE_RATE_HZ).sin();
            out.push(s);
            out.push(s);
        }
        out
    }

    #[test]
    fn silence_stays_zero() {
        let mut analyzer = VisualizerAnalyzer::new();
        let telemetry = VisualizerTelemetry::new();
        let block = vec![0.0_f32; VIS_BLOCK_FRAMES * 2];
        analyzer.process_interleaved(&block, &telemetry);
        let snap = telemetry.snapshot();
        assert_eq!(snap.rms, 0.0);
        assert!(snap.bands.iter().all(|&b| b == 0.0));
        assert!(snap.wave.iter().all(|&w| w == 0.0));
    }

    #[test]
    fn waveform_tracks_sine_signal() {
        let mut analyzer = VisualizerAnalyzer::new();
        let telemetry = VisualizerTelemetry::new();
        let block = sine_stereo(300.0, 0.5, VIS_BLOCK_FRAMES);
        for _ in 0..4 {
            analyzer.process_interleaved(&block, &telemetry);
        }
        let snap = telemetry.snapshot();
        let max_amp = snap.wave.iter().fold(0.0_f32, |acc, &v| acc.max(v.abs()));
        assert!(max_amp > 0.2, "expected noticeable waveform amplitude, got {max_amp}");
    }

    #[test]
    fn low_vs_high_tone_separation() {
        let telemetry = VisualizerTelemetry::new();

        let mut low_analyzer = VisualizerAnalyzer::new();
        let low_block = sine_stereo(100.0, 0.5, VIS_BLOCK_FRAMES);
        for _ in 0..8 {
            low_analyzer.process_interleaved(&low_block, &telemetry);
        }
        let low_snap = telemetry.snapshot();
        assert!(low_snap.bass > low_snap.high, "expected bass {} > high {}", low_snap.bass, low_snap.high);

        let mut high_analyzer = VisualizerAnalyzer::new();
        let high_block = sine_stereo(4300.0, 0.5, VIS_BLOCK_FRAMES);
        for _ in 0..8 {
            high_analyzer.process_interleaved(&high_block, &telemetry);
        }
        let high_snap = telemetry.snapshot();
        assert!(high_snap.high > high_snap.bass || high_snap.mid > high_snap.bass);
    }
}
