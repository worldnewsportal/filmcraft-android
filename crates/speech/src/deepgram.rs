//! Opt-in Deepgram cloud provider (feature `cloud`).
//!
//! Implements the existing [`Transcriber`] trait, so transcripts flow through the unchanged
//! caption pipeline. Audio sent here is mono 16 kHz f32 in memory; it is encoded as a **valid WAV**
//! (16-bit PCM) before upload — raw PCM is never labelled as WAV.
//!
//! Privacy: a `Deepgram` instance only exists after the user has supplied a credential and
//! explicitly chosen the cloud provider. Nothing is uploaded by constructing a transcriber; the
//! request happens only in `transcribe`. Credentials are never written to logs by this module.

use filmcraft_project::{Speaker, Transcript, Word};
use serde_json::Value;

use crate::{Options, SAMPLE_RATE, SpeechError, Transcriber, sample_tick, seconds_tick};

/// Official pre-recorded endpoint, verified 2026-11-28.
pub const ENDPOINT: &str = "https://api.deepgram.com/v1/listen";
/// Bounded request size: 60 s of 16 kHz mono 16-bit PCM ≈ 1.9 MB.
pub const CHUNK_SECONDS: i64 = 60;
const MAX_CHUNK_SAMPLES: usize = (CHUNK_SECONDS as usize) * SAMPLE_RATE as usize;

/// A Deepgram pre-recorded transcriber. The credential is user-supplied and process-local.
pub struct Deepgram {
    credential: String,
    model: String,
    endpoint: String,
}

impl Deepgram {
    /// `credential` is the user's Deepgram API key. Reject characters that could break the
    /// Authorization header; no credential is ever copied into an error message.
    pub fn new(credential: &str, model: &str) -> Result<Self, SpeechError> {
        if credential.trim().is_empty() || credential.chars().any(|c| c.is_control() || c == '\r' || c == '\n') {
            return Err(SpeechError::Config("Enter a valid Deepgram API key.".into()));
        }
        if model.trim().is_empty() || model.chars().any(|c| !c.is_ascii_alphanumeric() && c != '-' && c != '_') {
            return Err(SpeechError::Config("Unknown Deepgram model.".into()));
        }
        Ok(Self { credential: credential.trim().to_owned(), model: model.trim().to_owned(), endpoint: ENDPOINT.into() })
    }

    /// Model choices exposed by the UI. `nova-3` is Deepgram's current general model and supports
    /// Arabic, including the `ar-IQ` locale.
    pub fn models() -> &'static [&'static str] {
        &["nova-3", "nova-2"]
    }
}

impl Transcriber for Deepgram {
    fn id(&self) -> String {
        format!("deepgram-{}", self.model)
    }

    fn transcribe(&self, audio: &[f32], opts: &Options, progress: crate::ProgressFn) -> Result<Transcript, SpeechError> {
        if !progress(0.0, "Sending audio to Deepgram") {
            return Err(SpeechError::Cancelled);
        }
        if audio.is_empty() {
            return Ok(Transcript { language: language_of(opts), source: self.id(), speakers: Vec::new(), words: Vec::new() });
        }
        let agent = crate::models::agent();
        let mut words: Vec<Word> = Vec::new();
        let mut speakers: Vec<Speaker> = Vec::new();
        let mut language = language_of(opts);
        let chunks = audio.len().div_ceil(MAX_CHUNK_SAMPLES).max(1);
        for (n, part) in audio.chunks(MAX_CHUNK_SAMPLES).enumerate() {
            if !progress(n as f32 / chunks as f32, "Sending audio to Deepgram") {
                return Err(SpeechError::Cancelled);
            }
            let offset = (n * MAX_CHUNK_SAMPLES) as i64;
            let body = wav_bytes(part);
            let mut request = agent
                .post(&self.endpoint)
                .header("Authorization", format!("Token {}", self.credential))
                .content_type("audio/wav")
                .query("model", &self.model)
                .query("smart_format", "true");
            if let Some(lang) = &opts.language {
                if !lang.is_empty() && lang != "auto" {
                    request = request.query("language", lang.as_str());
                }
            }
            if opts.diarize {
                request = request.query("diarize", "true");
            }
            let mut response = request.send(body.as_slice()).map_err(deepgram_error)?;
            let text = response.body_mut().read_to_string().map_err(|e| SpeechError::Download(format!("Deepgram response: {e}")))?;
            let mut tr = parse_response(&text, offset, &self.id(), &language_of(opts))?;
            if !tr.language.is_empty() {
                language = tr.language.clone();
            }
            words.append(&mut tr.words);
            for s in tr.speakers {
                if !speakers.iter().any(|x| x.name == s.name) {
                    speakers.push(s);
                }
            }
        }
        let mut out = Transcript { language, source: self.id(), speakers, words };
        out.normalize();
        if !progress(1.0, "Done") {
            return Err(SpeechError::Cancelled);
        }
        Ok(out)
    }
}

fn language_of(opts: &Options) -> String {
    opts.language.as_deref().filter(|l| !l.is_empty() && *l != "auto").unwrap_or("").to_owned()
}

/// Turn errors into actionable, credential-free messages. The status code is read from the typed
/// ureq error; request headers (and therefore the credential) are never copied into a message.
fn deepgram_error(e: ureq::Error) -> SpeechError {
    if let ureq::Error::StatusCode(code) = &e {
        return match *code {
            401 | 403 => SpeechError::Unavailable("Deepgram rejected the key. Check the credential in Captions.".into()),
            429 => SpeechError::Unavailable("Deepgram is rate-limiting requests. Try again shortly.".into()),
            _ => SpeechError::Unavailable(format!("Deepgram returned HTTP {code}.")),
        };
    }
    if matches!(&e, ureq::Error::Timeout(_)) {
        return SpeechError::Download("Deepgram did not respond in time. Check your connection.".into());
    }
    SpeechError::Download("Deepgram could not be reached. Check your connection and try again.".into())
}

/// Build a valid mono 16-bit PCM WAV from 16 kHz f32 samples.
pub fn wav_bytes(samples: &[f32]) -> Vec<u8> {
    let data = samples.len().saturating_mul(2);
    let mut out = Vec::with_capacity(44 + data);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.saturating_add(data as u32)).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data as u32).to_le_bytes());
    for &v in samples {
        let n = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&n.to_le_bytes());
    }
    out
}

/// Parse a pre-recorded response into provider-agnostic words. Pure function: tests use fixtures.
/// `offset_samples` is the start of this chunk, so word times stay correct across chunking.
pub fn parse_response(json: &str, offset_samples: i64, source: &str, fallback_language: &str) -> Result<Transcript, SpeechError> {
    let root: Value = serde_json::from_str(json).map_err(|e| SpeechError::Download(format!("Deepgram's reply couldn't be read: {e}")))?;
    let channels = root.pointer("/results/channels").and_then(Value::as_array);
    let alt = channels.and_then(|c| c.first()).and_then(|c| c.get("alternatives")).and_then(Value::as_array).and_then(|a| a.first());
    let Some(alt) = alt else {
        return if root.get("err_msg").is_some() || root.get("error").is_some() {
            Err(SpeechError::Unavailable("Deepgram rejected the request.".into()))
        } else {
            Ok(Transcript { language: fallback_language.into(), source: source.into(), speakers: Vec::new(), words: Vec::new() })
        };
    };
    let language = alt.get("language").and_then(Value::as_str).unwrap_or(fallback_language).to_owned();
    let mut speakers: Vec<Speaker> = Vec::new();
    let mut words: Vec<Word> = Vec::new();
    if let Some(list) = alt.get("words").and_then(Value::as_array) {
        for w in list {
            let Some(text) = w.get("punctuated_word").and_then(Value::as_str).or_else(|| w.get("word").and_then(Value::as_str)) else {
                continue;
            };
            let (Some(start), Some(end)) = (w.get("start").and_then(Value::as_f64), w.get("end").and_then(Value::as_f64)) else {
                continue;
            };
            if !start.is_finite() || !end.is_finite() || end <= start {
                continue;
            }
            let a = offset_samples.saturating_add((start * SAMPLE_RATE as f64).round() as i64);
            let b = offset_samples.saturating_add((end * SAMPLE_RATE as f64).round() as i64);
            let mut word = Word::new(text, sample_tick(a), sample_tick(b));
            word.confidence = w.get("confidence").and_then(Value::as_f64).unwrap_or(1.0).clamp(0.0, 1.0) as f32;
            if let Some(speaker) = w.get("speaker").and_then(Value::as_u64) {
                let idx = speaker.min(99) as usize;
                while speakers.len() <= idx {
                    speakers.push(Speaker { name: format!("Speaker {}", speakers.len() + 1) });
                }
                word.speaker = Some(idx as u32);
            }
            words.push(word);
        }
    }
    Ok(Transcript { language, source: source.into(), speakers, words })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "metadata": {"duration": 3.0},
      "results": {"channels": [{
        "alternatives": [{
          "language": "ar",
          "transcript": "مرحبا بالعالم",
          "words": [
            {"word": "مرحبا", "punctuated_word": "مرحبا،", "start": 0.08, "end": 0.32, "confidence": 0.98, "speaker": 0},
            {"word": "بالعالم", "punctuated_word": "بالعالم.", "start": 0.32, "end": 0.9, "confidence": 0.91, "speaker": 1}
          ]
        }]
      }]}
    }"#;

    #[test]
    fn wav_header_and_samples_are_valid() {
        let wav = wav_bytes(&[0.0, 1.0, -1.0]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 6);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 50);
    }

    #[test]
    fn parses_arabic_words_times_confidence_and_speakers() {
        let t = parse_response(FIXTURE, 0, "deepgram-nova-3", "en").expect("fixture");
        assert_eq!(t.language, "ar");
        assert_eq!(t.source, "deepgram-nova-3");
        assert_eq!(t.words.len(), 2);
        assert_eq!(t.words[0].text, "مرحبا،");
        assert_eq!(t.words[0].start, seconds_tick(0.08));
        assert_eq!(t.words[0].end, seconds_tick(0.32));
        assert!((t.words[0].confidence - 0.98).abs() < 0.001);
        assert_eq!(t.speakers.len(), 2);
        assert_eq!(t.words[1].speaker, Some(1));
    }

    #[test]
    fn chunk_offset_is_preserved() {
        let offset = (CHUNK_SECONDS * SAMPLE_RATE as i64) as i64;
        let t = parse_response(FIXTURE, offset, "deepgram-nova-3", "en").expect("fixture");
        assert_eq!(t.words[0].start, sample_tick(offset + (0.08 * SAMPLE_RATE as f64).round() as i64));
    }

    #[test]
    fn malformed_and_empty_replies_do_not_panic() {
        assert!(parse_response("not json", 0, "x", "en").is_err());
        let t = parse_response(r#"{"results":{"channels":[]}}"#, 0, "x", "en").expect("empty");
        assert!(t.words.is_empty());
        assert!(parse_response(r#"{"err_msg":"bad key"}"#, 0, "x", "en").is_err());
    }

    #[test]
    fn rejects_bad_credentials_and_models() {
        assert!(Deepgram::new("", "nova-3").is_err());
        assert!(Deepgram::new("key\ninjection", "nova-3").is_err());
        assert!(Deepgram::new("key", "bad model").is_err());
        assert_eq!(Deepgram::new("key", "nova-3").expect("valid").id(), "deepgram-nova-3");
    }
}
