//! Phone-side Silence Cut: analyse the mixed timeline sound in bounded chunks, preview the
//! proposed removals, then remove them as one undoable edit.
//!
//! The detector is the explicit `pcm-rms` fallback in `filmcraft-speech`. FFmpeg is not used or
//! claimed here; see `docs/silence-cut-and-deepgram.md` for the blocker and the backend seam.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_edit::{extract, razor};
use filmcraft_engine::Session;
use filmcraft_project::TrackId;
use filmcraft_speech::silence::{PcmRmsBackend, SilenceBackend, SilenceConfig, SilenceRegion, detect_levels_at};
use filmcraft_speech::vad;
use filmcraft_time::{Tick, TimeRange};

use crate::render::{MAX_MIX_FRAMES, Renderer};
use crate::{MobileError, edits};

/// Seconds of mixed audio aimed for per step; the renderer's own window is the hard cap.
const READ_SECONDS: i64 = 8;

/// User settings crossing UniFFI. Durations are milliseconds; `threshold_db` is dBFS.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SilenceSettings {
    pub threshold_db: f64,
    pub min_silence_ms: u32,
    pub padding_ms: u32,
    pub min_kept_ms: u32,
    pub min_audible_ms: u32,
}

impl Default for SilenceSettings {
    fn default() -> Self {
        let d = SilenceConfig::default();
        Self {
            threshold_db: f64::from(d.threshold_db),
            min_silence_ms: d.min_silence_ms,
            padding_ms: d.padding_ms,
            min_kept_ms: d.min_kept_ms,
            min_audible_ms: d.min_audible_ms,
        }
    }
}

impl SilenceSettings {
    fn config(&self) -> Result<SilenceConfig, MobileError> {
        if !self.threshold_db.is_finite() {
            return Err(MobileError::Command("Enter a valid silence level.".into()));
        }
        let cfg = SilenceConfig {
            threshold_db: self.threshold_db as f32,
            min_silence_ms: self.min_silence_ms,
            padding_ms: self.padding_ms,
            min_kept_ms: self.min_kept_ms,
            min_audible_ms: self.min_audible_ms,
        };
        cfg.validate().map_err(|e| MobileError::Command(e.to_string()))?;
        Ok(cfg)
    }
}

/// One proposed removal, in timeline ticks.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SilenceRegionInfo {
    pub start: i64,
    pub duration: i64,
}

/// What the analysis found, including the backend actually used.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SilenceAnalysis {
    pub backend: String,
    pub regions: Vec<SilenceRegionInfo>,
}

/// Progress of an analysis job.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SilenceStatus {
    pub progress: f64,
    pub stage: String,
    pub finished: bool,
    pub error: Option<String>,
    pub analysis: Option<SilenceAnalysis>,
}

/// A background analysis job, polled from the editor like caption jobs.
pub(crate) struct SilenceJob {
    progress: AtomicU64,
    stage: Mutex<String>,
    cancel: AtomicBool,
    result: Mutex<Option<Result<Vec<SilenceRegion>, String>>>,
}

impl SilenceJob {
    fn set(&self, fraction: f64, stage: Option<&str>) {
        self.progress.store(fraction.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        if let Some(s) = stage {
            *self.stage.lock().unwrap_or_else(PoisonError::into_inner) = s.to_owned();
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Start analysing the mixed sound of the open sequence.
pub(crate) fn start(s: &Session, settings: &SilenceSettings) -> Result<Arc<SilenceJob>, MobileError> {
    let cfg = settings.config()?;
    let seq = s.active_sequence().ok_or(MobileError::NoSequence)?;
    let total_ticks = seq.duration();
    let renderer = Arc::new(Renderer::of(s)?);
    let sr = renderer.sample_rate().max(1);
    let total = total_ticks.to_units_floor(i64::from(sr)).max(0);
    if total == 0 {
        return Err(MobileError::Command("There's no sound to analyse.".into()));
    }
    let job = Arc::new(SilenceJob {
        progress: AtomicU64::new(0),
        stage: Mutex::new("Getting ready…".into()),
        cancel: AtomicBool::new(false),
        result: Mutex::new(None),
    });
    let j = job.clone();
    std::thread::Builder::new()
        .name("filmcraft-silence".into())
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listen(&j, &renderer, total, sr, &cfg)))
                .unwrap_or_else(|_| Err("Silence analysis failed.".to_string()));
            *j.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        })
        .map_err(|e| MobileError::Command(format!("Analysis couldn't start: {e}")))?;
    Ok(job)
}

/// Read mixed stereo sound in bounded steps, keeping only 10 ms level frames.
fn listen(job: &SilenceJob, renderer: &Renderer, total_frames: i64, sr: u32, cfg: &SilenceConfig) -> Result<Vec<SilenceRegion>, String> {
    // One analysis frame is exactly 10 ms, at any sample rate. Keep every read a whole number of
    // frames and below Renderer::mix's window, or the levels would not line up with timeline time.
    let frame = (i64::from(sr) / 100).max(1);
    let cap = (i64::from(MAX_MIX_FRAMES) / frame) * frame;
    let step = (READ_SECONDS * i64::from(sr)).min(cap).max(frame);
    let mut levels: Vec<f32> = Vec::new();
    let mut at = 0i64;
    job.set(0.0, Some("Listening for silence…"));
    while at < total_frames {
        if job.cancelled() {
            return Err("cancelled".into());
        }
        let n = (total_frames - at).min(step).max(1) as u32;
        let bytes = renderer.mix(at, n);
        let mut left = Vec::with_capacity(n as usize);
        let mut right = Vec::with_capacity(n as usize);
        for pair in bytes.chunks_exact(8) {
            let l = f32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]);
            let r = f32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]);
            left.push(l);
            right.push(r);
        }
        levels.extend_from_slice(&vad::frame_db_at(&filmcraft_speech::downmix(&[left, right]), frame as usize));
        at = at.saturating_add(i64::from(n));
        job.set(0.8 * at as f64 / total_frames as f64, None);
    }
    if job.cancelled() {
        return Err("cancelled".into());
    }
    let mut progress = |f: f32, stage: &str| {
        job.set(0.8 + 0.2 * f64::from(f.clamp(0.0, 1.0)), Some(stage));
        !job.cancelled()
    };
    detect_levels_at(&levels, total_frames as usize, sr, cfg, &mut progress)
        .map_err(|e| if e == filmcraft_speech::SpeechError::Cancelled { "cancelled".to_string() } else { e.to_string() })
}

/// Poll `job`. On completion the analysis is returned once and the job may be dropped.
pub(crate) fn status(job: &SilenceJob) -> SilenceStatus {
    let result = job.result.lock().unwrap_or_else(PoisonError::into_inner).take();
    let progress = f64::from_bits(job.progress.load(Ordering::Relaxed));
    let stage = job.stage.lock().unwrap_or_else(PoisonError::into_inner).clone();
    match result {
        Some(Ok(regions)) => SilenceStatus {
            progress: 1.0,
            stage: "Done".into(),
            finished: true,
            error: None,
            analysis: Some(SilenceAnalysis {
                backend: PcmRmsBackend.name().to_owned(),
                regions: regions.iter().map(|r| SilenceRegionInfo { start: r.start.0, duration: r.duration().0 }).collect(),
            }),
        },
        Some(Err(e)) => SilenceStatus { progress, stage, finished: true, error: Some(e), analysis: None },
        None => SilenceStatus { progress, stage, finished: false, error: None, analysis: None },
    }
}

/// Apply previewed regions as ONE undoable edit. Time is removed from every unlocked video and
/// audio track, so linked sound, captions and later clips stay in sync.
pub(crate) fn apply(s: &mut Session, regions: &[SilenceRegionInfo]) -> Result<u32, MobileError> {
    if regions.is_empty() {
        return Err(MobileError::Command("Analyse the sound first.".into()));
    }
    let mut ranges: Vec<TimeRange> = Vec::new();
    for r in regions {
        let start = Tick(r.start.max(0));
        let duration = Tick(r.duration.max(0));
        if duration <= Tick::ZERO {
            continue;
        }
        ranges.push(TimeRange::new(start, duration));
    }
    if ranges.is_empty() {
        return Err(MobileError::Command("There are no cuts to apply.".into()));
    }
    // Later ranges first: closing a gap cannot move an earlier range.
    ranges.sort_by_key(|r| std::cmp::Reverse(r.start));
    let applied = s.edit_sequence("Silence Cut", |q, ctx, _| {
        let tracks: Vec<TrackId> = q.video_tracks.iter().chain(q.audio_tracks.iter()).filter(|t| !t.locked).map(|t| t.id).collect();
        if tracks.is_empty() {
            return Ok(0);
        }
        let mut n = 0u32;
        for range in ranges {
            let a = q.settings.frame_rate.snap(range.start);
            let b = q.settings.frame_rate.snap(range.end());
            if b <= a {
                continue;
            }
            razor(q, &tracks, a, ctx);
            razor(q, &tracks, b, ctx);
            let cut = TimeRange::new(a, b - a);
            extract(q, &tracks, cut, ctx);
            n = n.saturating_add(1);
        }
        Ok(n)
    })?;
    edits::settle(s);
    Ok(applied)
}
