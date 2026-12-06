use oplos_core::{EqState, EQ_FREQUENCIES_HZ};
use std::f32::consts::PI;

pub const INTERNAL_SAMPLE_RATE: f32 = 48_000.0;
const Q_FACTOR: f32 = 1.414_213_5; // sqrt(2), 1-octave bandwidth

#[derive(Clone, Copy, Default)]
pub struct BiquadCoeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl BiquadCoeffs {
    pub fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    pub fn peaking(sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.05 {
            return Self::identity();
        }
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    pub fn magnitude_db(&self, sample_rate: f32, freq_hz: f32) -> f32 {
        let w = 2.0 * PI * freq_hz / sample_rate;
        let cw = w.cos();
        let sw = w.sin();
        let c2w = (2.0 * w).cos();
        let s2w = (2.0 * w).sin();

        let num_re = self.b0 + self.b1 * cw + self.b2 * c2w;
        let num_im = -self.b1 * sw - self.b2 * s2w;
        let den_re = 1.0 + self.a1 * cw + self.a2 * c2w;
        let den_im = -self.a1 * sw - self.a2 * s2w;

        let num_sq = num_re * num_re + num_im * num_im;
        let den_sq = (den_re * den_re + den_im * den_im).max(1e-12);
        10.0 * (num_sq / den_sq).log10()
    }
}

#[derive(Clone, Copy, Default)]
struct BiquadState {
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl BiquadState {
    #[inline]
    fn process_stereo(&mut self, c: &BiquadCoeffs, l: f32, r: f32) -> (f32, f32) {
        let out_l = c.b0 * l + self.z1_l;
        self.z1_l = c.b1 * l - c.a1 * out_l + self.z2_l;
        self.z2_l = c.b2 * l - c.a2 * out_l;

        let out_r = c.b0 * r + self.z1_r;
        self.z1_r = c.b1 * r - c.a1 * out_r + self.z2_r;
        self.z2_r = c.b2 * r - c.a2 * out_r;
        (out_l, out_r)
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

pub struct Equalizer10 {
    sample_rate: f32,
    bypass: bool,
    current_preamp: f32,
    target_preamp: f32,
    current_coeffs: [BiquadCoeffs; 10],
    target_coeffs: [BiquadCoeffs; 10],
    states: [BiquadState; 10],
    smooth_alpha: f32,
}

impl Equalizer10 {
    pub fn new(sample_rate: f32) -> Self {
        let smooth_alpha = 1.0 - (-1.0 / (0.010 * sample_rate)).exp(); // 10 ms smoothing
        Self {
            sample_rate,
            bypass: true,
            current_preamp: 1.0,
            target_preamp: 1.0,
            current_coeffs: [BiquadCoeffs::identity(); 10],
            target_coeffs: [BiquadCoeffs::identity(); 10],
            states: [BiquadState::default(); 10],
            smooth_alpha,
        }
    }

    pub fn update_from_state(&mut self, state: &EqState) {
        if state.is_flat() {
            self.bypass = true;
            self.target_preamp = 1.0;
            for c in &mut self.target_coeffs {
                *c = BiquadCoeffs::identity();
            }
            return;
        }
        self.bypass = false;
        let preamp_db = state.effective_preamp_db();
        self.target_preamp = 10.0_f32.powf(preamp_db / 20.0);
        for (i, &freq) in EQ_FREQUENCIES_HZ.iter().enumerate() {
            let gain = state.gains_db[i].clamp(-12.0, 12.0);
            self.target_coeffs[i] = BiquadCoeffs::peaking(self.sample_rate, freq, Q_FACTOR, gain);
        }
    }

    pub fn reset(&mut self) {
        for s in &mut self.states {
            s.reset();
        }
    }

    #[inline]
    pub fn process_interleaved(&mut self, buf: &mut [f32]) {
        if self.bypass {
            return;
        }
        let a = self.smooth_alpha;
        for frame in buf.chunks_exact_mut(2) {
            self.current_preamp += (self.target_preamp - self.current_preamp) * a;
            let mut l = frame[0] * self.current_preamp;
            let mut r = frame[1] * self.current_preamp;

            for i in 0..10 {
                let c = &mut self.current_coeffs[i];
                let t = &self.target_coeffs[i];
                c.b0 += (t.b0 - c.b0) * a;
                c.b1 += (t.b1 - c.b1) * a;
                c.b2 += (t.b2 - c.b2) * a;
                c.a1 += (t.a1 - c.a1) * a;
                c.a2 += (t.a2 - c.a2) * a;
                (l, r) = self.states[i].process_stereo(c, l, r);
            }

            frame[0] = l;
            frame[1] = r;
        }
    }
}

pub struct PeakLimiter {
    threshold: f32,
    envelope: f32,
    attack_coeff: f32,
    release_coeff: f32,
}

impl PeakLimiter {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            threshold: 0.966, // -0.3 dBFS
            envelope: 0.0,
            attack_coeff: (-1.0 / (0.001 * sample_rate)).exp(),
            release_coeff: (-1.0 / (0.080 * sample_rate)).exp(),
        }
    }

    #[inline]
    pub fn process_interleaved(&mut self, buf: &mut [f32]) {
        for frame in buf.chunks_exact_mut(2) {
            let peak = frame[0].abs().max(frame[1].abs());
            let coeff = if peak > self.envelope {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.envelope = coeff * self.envelope + (1.0 - coeff) * peak;

            let gain = if self.envelope > self.threshold {
                self.threshold / self.envelope
            } else {
                1.0
            };
            frame[0] = (frame[0] * gain).clamp(-0.995, 0.995);
            frame[1] = (frame[1] * gain).clamp(-0.995, 0.995);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn biquad_matches_target_gain_at_center() {
        let c = BiquadCoeffs::peaking(48_000.0, 1000.0, Q_FACTOR, 6.0);
        let mag = c.magnitude_db(48_000.0, 1000.0);
        assert!((mag - 6.0).abs() < 0.05, "expected ~6 dB, got {mag}");
        let dc = c.magnitude_db(48_000.0, 20.0);
        assert!(dc.abs() < 0.2, "expected ~0 dB far from center, got {dc}");
    }
}
