//! A recording and its preprocessing: convert to 16 kHz mono, trim leading/trailing silence, encode as WAV.
//! All recognition engines take 16 kHz mono (the native sample rate of the Whisper family).

pub const TARGET_RATE: u32 = 16_000;
/// Silence ≈ 0.002, speech ≈ 0.05+ (thresholds measured in the Swift version). This is an absolute floor; the actual threshold rises with the noise floor
pub const RMS_THRESHOLD: f32 = 0.01;
/// Window length for level analysis (ms)
const WINDOW_MS: usize = 20;
/// A voiced window must be at least this many times louder than the noise floor (about 6 dB), otherwise it's just the noise fluctuating
const ABOVE_FLOOR: f32 = 2.0;
/// Cumulative voiced duration (ms) needed to decide "someone spoke". A keystroke or a bump on the mic is only 20-50 ms
const MIN_VOICED_MS: usize = 100;
/// If the loudest window over the floor (20th percentile) is below this ratio, the level is flat throughout: fans, air conditioning, white noise and other
/// steady noise, rather than fluctuating speech. White noise RMS over 20 ms windows varies only a few percent; speech usually 10x or more
const MIN_DYNAMIC_RANGE: f32 = 2.0;

#[derive(Debug, Clone, Default)]
pub struct AudioClip {
    /// Mono f32, [-1, 1]
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl AudioClip {
    pub fn duration_secs(&self) -> f32 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.samples.len() as f32 / self.sample_rate as f32
    }

    /// Resample to 16 kHz by linear interpolation. Speech recognition isn't sensitive to this distortion; not worth pulling in a heavy resampling library.
    pub fn to_16k(&self) -> AudioClip {
        if self.sample_rate == TARGET_RATE || self.samples.is_empty() || self.sample_rate == 0 {
            return self.clone();
        }
        let ratio = self.sample_rate as f64 / TARGET_RATE as f64;
        let out_len = (self.samples.len() as f64 / ratio).floor() as usize;
        let last = self.samples.len() - 1;
        let samples = (0..out_len)
            .map(|i| {
                let pos = i as f64 * ratio;
                let idx = pos.floor() as usize;
                let frac = (pos - idx as f64) as f32;
                let a = self.samples[idx.min(last)];
                let b = self.samples[(idx + 1).min(last)];
                a + (b - a) * frac
            })
            .collect();
        AudioClip { samples, sample_rate: TARGET_RATE }
    }

    /// Trim the leading/trailing parts with no voice using 20 ms windows, keeping 200 ms of margin at each end (to avoid clipping the onset).
    /// Returns None when it's silent throughout, only steady noise, or the voiced part is so short it looks like an accidental tap -- the caller then
    /// reports "no sound heard" directly instead of running recognition for nothing (Whisper "hallucinates" subtitle boilerplate from pure noise).
    pub fn trim_silence(&self) -> Option<AudioClip> {
        let window = (self.sample_rate as usize * WINDOW_MS / 1000).max(1);
        let levels: Vec<f32> = self.samples.chunks(window).map(rms).collect();
        let voiced = speech_mask(&levels)?;
        let first = voiced.iter().position(|v| *v)?;
        let last = voiced.iter().rposition(|v| *v)?;
        let pad = 200 / WINDOW_MS; // 200 ms
        let start = first.saturating_sub(pad) * window;
        let end = ((last + 1 + pad) * window).min(self.samples.len());
        Some(AudioClip {
            samples: self.samples[start..end].to_vec(),
            sample_rate: self.sample_rate,
        })
    }

    /// 16-bit PCM WAV (used for HTTP upload / external commands)
    pub fn to_wav_bytes(&self) -> anyhow::Result<Vec<u8>> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: self.sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = hound::WavWriter::new(&mut cursor, spec)?;
            for s in &self.samples {
                writer.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
            }
            writer.finalize()?;
        }
        Ok(cursor.into_inner())
    }
}

/// Decide window by window which windows contain voice (`levels` is the RMS of each 20 ms window).
/// Returns None when no voice can be found: silent throughout; flat level throughout (steady noise); voiced windows total under 100 ms.
/// The threshold isn't hard-coded: the 20th percentile level is taken as the noise floor and voiced windows must stand well above it, so fan noise or
/// white noise raising the overall level past the absolute threshold isn't mistaken for speech.
pub(crate) fn speech_mask(levels: &[f32]) -> Option<Vec<bool>> {
    if levels.is_empty() {
        return None;
    }
    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[(sorted.len() - 1) / 5];
    let peak = sorted[sorted.len() - 1];
    if peak < RMS_THRESHOLD {
        log::debug!("voice: all silence (peak rms {peak:.4})");
        return None;
    }
    if peak < floor * MIN_DYNAMIC_RANGE {
        log::info!("voice: steady noise, not speech (floor {floor:.4}, peak {peak:.4})");
        return None;
    }
    let threshold = RMS_THRESHOLD.max(floor * ABOVE_FLOOR);
    let mask: Vec<bool> = levels.iter().map(|l| *l >= threshold).collect();
    let voiced_ms = mask.iter().filter(|v| **v).count() * WINDOW_MS;
    if voiced_ms < MIN_VOICED_MS {
        log::info!("voice: only {voiced_ms} ms above {threshold:.4}, treating as a click");
        return None;
    }
    Some(mask)
}

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(len: usize, amp: f32) -> Vec<f32> {
        (0..len).map(|i| amp * (i as f32 * 0.3).sin()).collect()
    }

    #[test]
    fn resamples_48k_to_16k() {
        let clip = AudioClip { samples: vec![0.5; 48_000], sample_rate: 48_000 };
        let out = clip.to_16k();
        assert_eq!(out.sample_rate, 16_000);
        assert_eq!(out.samples.len(), 16_000);
        assert!((out.duration_secs() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn trims_leading_and_trailing_silence() {
        let mut samples = vec![0.0; 16_000];
        samples.extend(tone(8_000, 0.3));
        samples.extend(vec![0.0; 16_000]);
        let clip = AudioClip { samples, sample_rate: 16_000 };
        let trimmed = clip.trim_silence().unwrap();
        // 0.5 s of speech + 0.2 s margin at each end
        assert!((trimmed.duration_secs() - 0.9).abs() < 0.05, "{}", trimmed.duration_secs());
    }

    #[test]
    fn all_silence_is_none() {
        let clip = AudioClip { samples: vec![0.001; 16_000], sample_rate: 16_000 };
        assert!(clip.trim_silence().is_none());
    }

    /// Deterministic pseudo-random white noise (LCG), amplitude ±amp
    fn white_noise(len: usize, amp: f32) -> Vec<f32> {
        let mut x: u32 = 0x1234_5678;
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((x >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * amp
            })
            .collect()
    }

    #[test]
    fn steady_noise_above_threshold_is_none() {
        // White noise RMS ≈ amp/√3 ≈ 0.035, well above the absolute threshold 0.01, but the level is flat
        let clip = AudioClip { samples: white_noise(3 * 16_000, 0.06), sample_rate: 16_000 };
        assert!(rms(&clip.samples) > RMS_THRESHOLD);
        assert!(clip.trim_silence().is_none());
    }

    #[test]
    fn speech_over_noise_is_kept() {
        // 1 s noise + 0.5 s speech over noise + 1 s noise
        let noise = white_noise(40_000, 0.03);
        let mut samples = noise[..16_000].to_vec();
        samples.extend(noise[16_000..24_000].iter().zip(tone(8_000, 0.3)).map(|(n, t)| n + t));
        samples.extend(&noise[24_000..]);
        let clip = AudioClip { samples, sample_rate: 16_000 };
        let trimmed = clip.trim_silence().expect("speech should survive background noise");
        assert!((trimmed.duration_secs() - 0.9).abs() < 0.05, "{}", trimmed.duration_secs());
    }

    #[test]
    fn short_word_in_long_hold_is_kept() {
        // Held for 6 s but spoke only 0.3 s: the voiced fraction is small, but it mustn't be discarded as noise
        let mut samples = vec![0.0; 3 * 16_000];
        samples.extend(tone(4_800, 0.2));
        samples.extend(vec![0.0; 3 * 16_000]);
        let clip = AudioClip { samples, sample_rate: 16_000 };
        assert!(clip.trim_silence().is_some());
    }

    #[test]
    fn single_click_is_none() {
        // A 30 ms keystroke
        let mut samples = vec![0.0; 16_000];
        samples.extend(tone(480, 0.5));
        samples.extend(vec![0.0; 16_000]);
        let clip = AudioClip { samples, sample_rate: 16_000 };
        assert!(clip.trim_silence().is_none());
    }

    #[test]
    fn encodes_wav() {
        let clip = AudioClip { samples: tone(1600, 0.5), sample_rate: 16_000 };
        let bytes = clip.to_wav_bytes().unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(bytes.len(), 44 + 1600 * 2);
    }
}
