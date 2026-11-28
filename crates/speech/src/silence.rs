//! Silence detection behind a small backend interface.
//!
//! FFmpeg's `silencedetect` is the requested primary backend, but this checkout has no reviewed
//! Android FFmpeg build (see `docs/silence-cut-and-deepgram.md`). Shipping an unreviewed native
//! binary would break the project's licence rules, so the only backend implemented here is the
//! explicitly named [`PcmRmsBackend`]. [`SilenceBackend`] is the seam where a compliant FFmpeg
//! backend can be added later; no part of this module pretends to use FFmpeg.
//!
//! Boundaries are media-time [`Tick`]s, derived from exact 16 kHz sample indices. The caller is
//! responsible for downmixing/resampling; see [`crate::downmix`] and the media reader.

use filmcraft_time::Tick;

use crate::{ProgressFn, SAMPLE_RATE, SpeechError, vad};

/// Length of one analysis frame. The same 10 ms framing as [`vad::frame_db`].
pub const FRAME_MS: u32 = 10;
const FRAME: usize = (SAMPLE_RATE / 100) as usize;

/// User-adjustable silence detection settings. Durations are milliseconds at 16 kHz.
#[derive(Clone, Debug, PartialEq)]
pub struct SilenceConfig {
    /// A frame is silent at or below this level in dBFS. FFmpeg's `silencedetect` default is
    /// -32 dBFS; -35 dBFS is a slightly more conservative starting point for speech.
    pub threshold_db: f32,
    /// Shortest uninterrupted run of silent frames worth cutting.
    pub min_silence_ms: u32,
    /// Audio retained on each side of a cut, so words are not clipped too tightly.
    pub padding_ms: u32,
    /// Do not cut if less than this much audio would remain in total.
    pub min_kept_ms: u32,
    /// Do not cut if the remaining speech between cuts would be shorter than this.
    pub min_audible_ms: u32,
}

impl Default for SilenceConfig {
    fn default() -> Self {
        Self { threshold_db: -35.0, min_silence_ms: 350, padding_ms: 150, min_kept_ms: 1_000, min_audible_ms: 400 }
    }
}

impl SilenceConfig {
    /// Reject values that cannot produce a meaningful analysis (never panic on user input).
    pub fn validate(&self) -> Result<(), SpeechError> {
        let bad = |s: &str| SpeechError::Config(s.into());
        if !self.threshold_db.is_finite() || !(-120.0..=0.0).contains(&self.threshold_db) {
            return Err(bad("The silence level must be between -120 and 0 dB."));
        }
        if self.min_silence_ms < FRAME_MS || self.min_silence_ms > 60_000 {
            return Err(bad("The minimum silence must be between 10 ms and 60 s."));
        }
        if self.padding_ms > 5_000 {
            return Err(bad("Padding cannot be longer than 5 s."));
        }
        if self.min_kept_ms > 3_600_000 || self.min_audible_ms > 3_600_000 {
            return Err(bad("A duration is out of range."));
        }
        Ok(())
    }
}

/// A proposed removal, in media time relative to the start of the analysed audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SilenceRegion {
    pub start: Tick,
    pub end: Tick,
}

impl SilenceRegion {
    pub fn duration(&self) -> Tick {
        Tick(self.end.0.saturating_sub(self.start.0).max(0))
    }
}

/// A silence-detection implementation. `name()` is shown in the UI so a fallback is never
/// mistaken for FFmpeg.
pub trait SilenceBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn detect(&self, pcm: &[f32], cfg: &SilenceConfig, progress: ProgressFn) -> Result<Vec<SilenceRegion>, SpeechError>;
}

/// Native PCM/RMS detector. This is a fallback, **not** FFmpeg.
pub struct PcmRmsBackend;

impl SilenceBackend for PcmRmsBackend {
    fn name(&self) -> &'static str {
        "pcm-rms"
    }

    fn detect(&self, pcm: &[f32], cfg: &SilenceConfig, progress: ProgressFn) -> Result<Vec<SilenceRegion>, SpeechError> {
        let levels = vad::frame_db(pcm);
        detect_levels(&levels, pcm.len(), cfg, progress)
    }
}

/// Detect from 10 ms dBFS frames collected in bounded chunks. `total_samples` is the length of the
/// audio those frames came from. This lets callers analyse long recordings without keeping the
/// decoded audio in memory.
pub fn detect_levels(levels: &[f32], total_samples: usize, cfg: &SilenceConfig, progress: ProgressFn) -> Result<Vec<SilenceRegion>, SpeechError> {
    detect_levels_at(levels, total_samples, SAMPLE_RATE, cfg, progress)
}

/// As [`detect_levels`], but for 10 ms frames taken at `sample_rate` (e.g. the renderer's rate).
/// Returned bounds are timeline/media [`Tick`]s built with `Tick::from_units`, so the sample rate
/// is converted exactly without resampling.
pub fn detect_levels_at(
    levels: &[f32],
    total_samples: usize,
    sample_rate: u32,
    cfg: &SilenceConfig,
    progress: ProgressFn,
) -> Result<Vec<SilenceRegion>, SpeechError> {
    cfg.validate()?;
    if levels.is_empty() || total_samples == 0 {
        return Ok(Vec::new());
    }
    let frame = (sample_rate.max(1) / 100).max(1) as usize;
    let min_frames = (cfg.min_silence_ms / FRAME_MS).max(1) as usize;
    let pad = (cfg.padding_ms / FRAME_MS) as usize * frame;
    let min_silence = min_frames * frame;
    let min_audible = (cfg.min_audible_ms / FRAME_MS) as usize * frame;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut open: Option<usize> = None;
    for (i, db) in levels.iter().enumerate() {
        if i % 16 == 0 && !progress(0.5 * i as f32 / levels.len().max(1) as f32, "Detecting silence") {
            return Err(SpeechError::Cancelled);
        }
        if *db <= cfg.threshold_db {
            if open.is_none() {
                open = Some(i);
            }
        } else if let Some(a) = open.take() {
            if i.saturating_sub(a) >= min_frames {
                runs.push((a, i));
            }
        }
    }
    if let Some(a) = open {
        if levels.len().saturating_sub(a) >= min_frames {
            runs.push((a, levels.len()));
        }
    }
    if !progress(0.5, "Preparing cuts") {
        return Err(SpeechError::Cancelled);
    }

    // Padding is audio we keep: shrink each detected run symmetrically.
    let mut regions: Vec<SilenceRegion> = Vec::new();
    for &(a, b) in &runs {
        let lo = a.saturating_mul(frame).saturating_add(pad).min(total_samples);
        let hi = b.saturating_mul(frame).saturating_sub(pad).min(total_samples);
        if hi.saturating_sub(lo) >= min_silence.saturating_sub(pad.saturating_mul(2)) && hi > lo {
            regions.push(SilenceRegion {
                start: filmcraft_time::Tick::from_units(lo as i64, i64::from(sample_rate)),
                end: filmcraft_time::Tick::from_units(hi as i64, i64::from(sample_rate)),
            });
        }
        if !progress(0.5 + 0.4 * regions.len() as f32 / runs.len().max(1) as f32, "Preparing cuts") {
            return Err(SpeechError::Cancelled);
        }
    }

    // Keep speech segments long enough. A leading cut only needs speech after it, a trailing cut
    // only needs speech before it, and an interior cut needs both. With one run (including an
    // entirely silent recording) there must be audible sound on at least one side.
    let mut kept: Vec<SilenceRegion> = Vec::new();
    let mut cursor: usize = 0;
    for (i, r) in regions.iter().enumerate() {
        let start = usize::try_from(r.start.to_units_floor(i64::from(sample_rate))).unwrap_or(0);
        let end = usize::try_from(r.end.to_units_floor(i64::from(sample_rate))).unwrap_or(0);
        let before = start.saturating_sub(cursor);
        let next = regions.get(i + 1).map(|n| usize::try_from(n.start.to_units_floor(i64::from(sample_rate))).unwrap_or(0)).unwrap_or(total_samples);
        let after = next.saturating_sub(end);
        let only = regions.len() == 1;
        let ok_before = if only { before >= min_audible || after >= min_audible } else { i == 0 || before >= min_audible };
        let ok_after = if only { ok_before } else { i + 1 == regions.len() || after >= min_audible };
        if ok_before && ok_after {
            cursor = end;
            kept.push(r.clone());
        }
    }
    let cut: usize = kept.iter().fold(0usize, |n, r| n.saturating_add(usize::try_from(r.duration().to_units_floor(i64::from(sample_rate))).unwrap_or(0)));
    if total_samples.saturating_sub(cut) < ((cfg.min_kept_ms / FRAME_MS) as usize * frame) {
        kept.clear();
    }
    progress(1.0, "Done");
    Ok(kept)
}

/// Convenience: detect with the native fallback backend.
pub fn detect_pcm(pcm: &[f32], cfg: &SilenceConfig, progress: ProgressFn) -> Result<Vec<SilenceRegion>, SpeechError> {
    PcmRmsBackend.detect(pcm, cfg, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: usize, amp: f32) -> Vec<f32> {
        (0..seconds * SAMPLE_RATE as usize).map(|i| (i as f32 * 0.07).sin() * amp).collect()
    }

    fn quiet(seconds: usize) -> Vec<f32> {
        vec![0.0; seconds * SAMPLE_RATE as usize]
    }

    fn join(parts: &[Vec<f32>]) -> Vec<f32> {
        let mut out = Vec::new();
        for p in parts {
            out.extend_from_slice(p);
        }
        out
    }

    fn secs(r: &SilenceRegion) -> (f64, f64) {
        (r.start.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64, r.end.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64)
    }

    #[test]
    fn default_config_is_valid() {
        assert!(SilenceConfig::default().validate().is_ok());
        assert!(SilenceConfig { threshold_db: 3.0, ..SilenceConfig::default() }.validate().is_err());
    }

    #[test]
    fn finds_inner_silence_with_padding() {
        let pcm = join(&[tone(2, 0.5), quiet(2), tone(2, 0.5)]);
        let cfg = SilenceConfig { padding_ms: 100, ..SilenceConfig::default() };
        let regions = detect_pcm(&pcm, &cfg, &mut |_, _| true).expect("detection");
        assert_eq!(regions.len(), 1);
        let (a, b) = secs(&regions[0]);
        assert!((a - 1.9).abs() < 0.03 && (b - 4.1).abs() < 0.03, "got {a}..{b}");
        assert_eq!(PcmRmsBackend.name(), "pcm-rms");
    }

    #[test]
    fn finds_leading_and_trailing_silence() {
        let pcm = join(&[quiet(2), tone(2, 0.5), quiet(2)]);
        let regions = detect_pcm(&pcm, &SilenceConfig::default(), &mut |_, _| true).expect("detection");
        assert_eq!(regions.len(), 2);
    }

    #[test]
    fn no_silence_and_full_silence() {
        let speech = tone(4, 0.5);
        assert!(detect_pcm(&speech, &SilenceConfig::default(), &mut |_, _| true).expect("detection").is_empty());
        let quiet = quiet(4);
        assert!(detect_pcm(&quiet, &SilenceConfig::default(), &mut |_, _| true).expect("detection").is_empty());
    }

    #[test]
    fn respects_minimum_silence_and_audible_segment() {
        let pcm = join(&[tone(2, 0.5), quiet(1), tone(1, 0.5), quiet(2), tone(2, 0.5)]);
        let cfg = SilenceConfig { min_silence_ms: 1_500, ..SilenceConfig::default() };
        let regions = detect_pcm(&pcm, &cfg, &mut |_, _| true).expect("detection");
        assert_eq!(regions.len(), 1);
        let (a, b) = secs(&regions[0]);
        assert!((a - 3.15).abs() < 0.05 && (b - 5.85).abs() < 0.05, "got {a}..{b}");
    }

    #[test]
    fn levels_at_another_rate_keep_time_bounds() {
        let rate = 48_000u32;
        let frame = (rate / 100) as usize;
        let mut levels = vec![-6.0f32; 600]; // 6 s of speech
        for l in levels.iter_mut().skip(200).take(200) {
            *l = -80.0; // 2 s of silence from 2 s to 4 s
        }
        let regions = detect_levels_at(&levels, 600 * frame, rate, &SilenceConfig::default(), &mut |_, _| true).expect("detection");
        assert_eq!(regions.len(), 1);
        let (a, b) = secs(&regions[0]);
        assert!((a - 2.15).abs() < 0.05 && (b - 3.85).abs() < 0.05, "got {a}..{b}");
    }

    #[test]
    fn cancellation_is_honoured() {
        let pcm = join(&[tone(2, 0.5), quiet(2), tone(2, 0.5)]);
        assert_eq!(detect_pcm(&pcm, &SilenceConfig::default(), &mut |_, _| false).expect_err("cancelled"), SpeechError::Cancelled);
    }
}
