//! Kaldi-compatible log mel filterbanks (25 ms frames every 10 ms, no edge padding, no dither),
//! with a Hamming window: the front end SenseVoice was trained on.

use std::f32::consts::PI;

const FRAME: usize = 400;
const SHIFT: usize = 160;
const NFFT: usize = 512;
const PREEMPH: f32 = 0.97;

pub(crate) struct Fbank {
    window: Vec<f32>,
    /// Per mel bin: first FFT bin and its weights.
    banks: Vec<(usize, Vec<f32>)>,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

fn mel(hz: f32) -> f32 {
    1127.0 * (1.0 + hz / 700.0).ln()
}

impl Fbank {
    pub(crate) fn new(bins: usize, low_hz: f32) -> Fbank {
        let window = (0..FRAME)
            .map(|i| {
                let a = 2.0 * PI * i as f32 / (FRAME - 1) as f32;
                0.54 - 0.46 * a.cos()
            })
            .collect();
        let nyquist = crate::SAMPLE_RATE as f32 / 2.0;
        let (lo, hi) = (mel(low_hz), mel(nyquist));
        let delta = (hi - lo) / (bins + 1) as f32;
        let bin_hz = crate::SAMPLE_RATE as f32 / NFFT as f32;
        let banks = (0..bins)
            .map(|b| {
                let left = lo + b as f32 * delta;
                let (center, right) = (left + delta, left + 2.0 * delta);
                let mut first = None;
                let mut weights = Vec::new();
                for k in 0..NFFT / 2 {
                    let m = mel(k as f32 * bin_hz);
                    if m > left && m < right {
                        first.get_or_insert(k);
                        weights.push(if m <= center { (m - left) / (center - left) } else { (right - m) / (right - center) });
                    } else if first.is_some() {
                        break;
                    }
                }
                (first.unwrap_or(0), weights)
            })
            .collect();
        let cos = (0..NFFT / 2).map(|k| (2.0 * PI * k as f32 / NFFT as f32).cos()).collect();
        let sin = (0..NFFT / 2).map(|k| -(2.0 * PI * k as f32 / NFFT as f32).sin()).collect();
        Fbank { window, banks, cos, sin }
    }

    pub(crate) fn bins(&self) -> usize {
        self.banks.len()
    }

    /// Frames of `samples` (−1..1), row-major `frames × bins`.
    pub(crate) fn compute(&self, samples: &[f32]) -> (usize, Vec<f32>) {
        if samples.len() < FRAME {
            return (0, Vec::new());
        }
        let frames = 1 + (samples.len() - FRAME) / SHIFT;
        let bins = self.bins();
        let mut out = Vec::with_capacity(frames * bins);
        let mut re = vec![0f32; NFFT];
        let mut im = vec![0f32; NFFT];
        let mut power = vec![0f32; NFFT / 2];
        for f in 0..frames {
            let chunk = &samples[f * SHIFT..f * SHIFT + FRAME];
            let mean = chunk.iter().sum::<f32>() * 32768.0 / FRAME as f32;
            for (r, s) in re.iter_mut().zip(chunk) {
                *r = s * 32768.0 - mean;
            }
            for i in (1..FRAME).rev() {
                re[i] -= PREEMPH * re[i - 1];
            }
            re[0] -= PREEMPH * re[0];
            for (r, w) in re.iter_mut().zip(&self.window) {
                *r *= w;
            }
            re[FRAME..].fill(0.0);
            im.fill(0.0);
            self.fft(&mut re, &mut im);
            for (k, p) in power.iter_mut().enumerate() {
                *p = re[k] * re[k] + im[k] * im[k];
            }
            for (first, weights) in &self.banks {
                let e: f32 = weights.iter().zip(&power[*first..]).map(|(w, p)| w * p).sum();
                out.push(e.max(f32::EPSILON).ln());
            }
        }
        (frames, out)
    }

    /// In-place radix-2 FFT of length [`NFFT`].
    fn fft(&self, re: &mut [f32], im: &mut [f32]) {
        let n = NFFT;
        let mut j = 0;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (wr, wi) = (self.cos[k * step], self.sin[k * step]);
                    let (a, b) = (start + k, start + k + len / 2);
                    let tr = re[b] * wr - im[b] * wi;
                    let ti = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            len <<= 1;
        }
    }
}
