//! Brings sound at the rate of an output device down to the rate the model hears.

use crate::audio::SAMPLE_RATE;
use std::f64::consts::PI;

/// Reach of the low-pass filter to either side, in output samples.
const REACH: f64 = 12.0;
/// What passes, as a part of the output's Nyquist frequency.
const PASS: f64 = 0.92;

/// A windowed-sinc resampler for one mono stream.
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Input still needed, and where the next output sample falls in it.
    held: Vec<f32>,
    next: f64,
}

impl Resampler {
    pub fn new(rate: f64) -> Resampler {
        let step = rate / SAMPLE_RATE as f64;
        let reach = (REACH * step.max(1.0)).ceil();
        Resampler {
            step,
            // Silence before the first sample.
            held: vec![0.0; reach as usize],
            next: reach,
        }
    }

    pub fn push(&mut self, samples: &[f32]) -> Vec<f32> {
        self.held.extend_from_slice(samples);
        let scale = self.step.max(1.0);
        let reach = REACH * scale;
        let mut out = Vec::with_capacity((samples.len() as f64 / self.step) as usize + 1);
        while self.next + reach < self.held.len() as f64 {
            let first = (self.next - reach).ceil().max(0.0) as usize;
            let last = (self.next + reach).floor() as usize;
            let (mut sum, mut weight) = (0.0, 0.0);
            for (index, sample) in self.held[first..=last].iter().enumerate() {
                let x = ((first + index) as f64 - self.next) / scale;
                let w = kernel(x);
                sum += f64::from(*sample) * w;
                weight += w;
            }
            out.push((sum / weight) as f32);
            self.next += self.step;
        }
        let drop = (self.next - reach).floor().max(0.0) as usize;
        self.held.drain(..drop.min(self.held.len()));
        self.next -= drop as f64;
        out
    }
}

/// The filter's weight `x` output samples from its centre.
fn kernel(x: f64) -> f64 {
    let sinc = if x.abs() < 1e-9 {
        PASS
    } else {
        (PI * PASS * x).sin() / (PI * x)
    };
    let window = 0.5 + 0.5 * (PI * x / REACH).cos();
    sinc * window
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::rms;

    fn sine(rate: f64, hertz: f64, seconds: f64) -> Vec<f32> {
        (0..(rate * seconds) as usize)
            .map(|i| (2.0 * PI * hertz * i as f64 / rate).sin() as f32)
            .collect()
    }

    fn run(rate: f64, hertz: f64) -> Vec<f32> {
        let mut r = Resampler::new(rate);
        sine(rate, hertz, 1.0)
            .chunks(512)
            .flat_map(|c| r.push(c))
            .collect()
    }

    #[test]
    fn speech_passes_and_what_would_alias_does_not() {
        for rate in [44_100.0, 48_000.0, 96_000.0, 24_000.0] {
            let kept = run(rate, 1000.0);
            assert!(kept.len().abs_diff(SAMPLE_RATE) < 40, "{}", kept.len());
            assert!((rms(&kept[500..15_000]) - 0.707).abs() < 0.02);
        }
        assert!(rms(&run(48_000.0, 11_000.0)[500..15_000]) < 0.01);
    }

    #[test]
    fn the_pieces_join_without_a_seam() {
        let whole = Resampler::new(48_000.0).push(&sine(48_000.0, 440.0, 0.5));
        let mut r = Resampler::new(48_000.0);
        let pieces: Vec<f32> = sine(48_000.0, 440.0, 0.5)
            .chunks(97)
            .flat_map(|c| r.push(c))
            .collect();
        assert_eq!(whole.len(), pieces.len());
        assert!(whole.iter().zip(&pieces).all(|(a, b)| (a - b).abs() < 1e-4));
    }
}
