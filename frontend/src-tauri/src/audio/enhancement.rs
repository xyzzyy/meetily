//! Timing and publication for Enhance. Model input chunks do not define Parakeet or Nemotron rows.
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, Result};
use sqlx::{Connection, SqliteConnection, SqlitePool};

use crate::{
    api::TranscriptSegment,
    database::models::Transcript,
    diarization::finalize::{EnhancementSpeakerAnalysis, EnhancementSpeakerLabels},
    parakeet_engine::model::TimestampedResult,
};

/// Return word spans on the recording timeline. Ends are bounded estimates from
/// token emissions, not uniformly distributed word times.
fn timed_words(
    result: &TimestampedResult,
    offset_ms: f64,
    duration_ms: f64,
) -> Option<Vec<(String, f64, f64)>> {
    if result.tokens.len() != result.timestamps.len() || result.tokens.is_empty() {
        return None;
    }
    let mut times = Vec::with_capacity(result.timestamps.len());
    let mut previous = 0.0;
    for time in &result.timestamps {
        let time = *time as f64 * 1000.0;
        if !time.is_finite() || time < previous || time < 0.0 || time >= duration_ms {
            return None;
        }
        previous = time;
        times.push(time);
    }
    // Take word boundaries from the model's own text. Its spacing rules only
    // change whitespace (" ." joins the previous word, a lone " " separates
    // two tokens), so its non-space characters are exactly the tokens'.
    let mut characters = result.tokens.iter().zip(times).flat_map(|(token, time)| {
        token
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(move |c| (c, time))
    });
    let mut words: Vec<(String, f64, f64)> = Vec::new();
    for word in result.text.split_whitespace() {
        let mut first = None;
        let mut last = 0.0;
        for expected in word.chars() {
            let (actual, time) = characters.next()?;
            if actual != expected {
                return None;
            }
            first.get_or_insert(time);
            last = time;
        }
        words.push((
            word.to_string(),
            offset_ms + first?,
            offset_ms + (last + 160.0).min(duration_ms),
        ));
    }
    if characters.next().is_some() {
        return None;
    }
    for i in 0..words.len().saturating_sub(1) {
        // Two short words may share a quantized token time. Keep a positive span.
        words[i].2 = words[i].2.min(words[i + 1].1.max(words[i].1 + 40.0));
    }
    (!words.is_empty()).then_some(words)
}

pub(crate) fn parakeet_rows(
    result: &TimestampedResult,
    offset_ms: f64,
    duration_ms: f64,
    speakers: Option<&EnhancementSpeakerAnalysis>,
    source: Option<&str>,
) -> Result<Vec<(String, f64, f64)>> {
    let words = timed_words(result, offset_ms, duration_ms).ok_or_else(|| {
        anyhow!(
            "The transcription model returned invalid token times. The saved transcript was kept."
        )
    })?;
    Ok(word_rows(words, speakers, source))
}

/// Group timed words on the recording timeline into rows that end at speaker
/// changes, pauses and sentence ends.
pub(crate) fn word_rows(
    words: Vec<(String, f64, f64)>,
    speakers: Option<&EnhancementSpeakerAnalysis>,
    source: Option<&str>,
) -> Vec<(String, f64, f64)> {
    group_words(words, |start, end| {
        speakers.and_then(|analysis| analysis.speaker_key(start / 1000.0, end / 1000.0, source))
    })
}

/// Nemotron's timed pieces carry the model transcript's spaces and punctuation.
pub(crate) fn nemotron_rows(
    words: Vec<(String, f64, f64)>,
    speakers: Option<&EnhancementSpeakerAnalysis>,
    source: Option<&str>,
) -> Vec<(String, f64, f64)> {
    group_words_with_separator(words, |start, end| {
        speakers.and_then(|analysis| analysis.speaker_key(start / 1000.0, end / 1000.0, source))
    }, "", NEMOTRON_ROW_LIMITS)
        .into_iter()
        .map(|(text, start, end)| (text.trim().to_string(), start, end))
        .collect()
}

struct WordRowLimits {
    pause_ms: f64,
    duration_ms: f64,
}

const DEFAULT_ROW_LIMITS: WordRowLimits = WordRowLimits { pause_ms: 600.0, duration_ms: 6_000.0 };
// Nemotron already supplies sentence boundaries. Allow a midpoint hesitation
// and longer sentences before splitting a row without punctuation.
const NEMOTRON_ROW_LIMITS: WordRowLimits = WordRowLimits { pause_ms: 1_200.0, duration_ms: 15_000.0 };

fn group_words(
    words: Vec<(String, f64, f64)>,
    speaker_key: impl Fn(f64, f64) -> Option<String>,
) -> Vec<(String, f64, f64)> {
    group_words_with_separator(words, speaker_key, " ", DEFAULT_ROW_LIMITS)
}

fn group_words_with_separator(
    words: Vec<(String, f64, f64)>,
    speaker_key: impl Fn(f64, f64) -> Option<String>,
    separator: &str,
    limits: WordRowLimits,
) -> Vec<(String, f64, f64)> {
    let mut rows: Vec<(String, f64, f64)> = Vec::new();
    let mut current_key = None;
    for (text, start, end) in words {
        let key = speaker_key(start, end);
        let split = rows
            .last()
            .map(|row| {
                key != current_key
                    || start - row.2 > limits.pause_ms
                    || end - row.1 > limits.duration_ms
                    || row.0.trim_end().ends_with(['.', '!', '?', '。', '！', '？'])
            })
            .unwrap_or(true);
        if split {
            rows.push((text, start, end));
        } else {
            let row = rows.last_mut().unwrap();
            row.0.push_str(separator);
            row.0.push_str(&text);
            row.2 = row.2.max(end);
        }
        current_key = key;
    }
    rows
}

/// The mixed recording is the fallback. Retained capture tracks stay separate
/// so one input cannot mask speech on the other input.
pub(crate) struct EnhancementAudio {
    pub mixed: super::decoder::DecodedAudio,
    pub tracks: Vec<(String, super::decoder::DecodedAudio)>,
}

impl std::ops::Deref for EnhancementAudio {
    type Target = super::decoder::DecodedAudio;
    fn deref(&self) -> &Self::Target {
        &self.mixed
    }
}

#[derive(Clone)]
pub(crate) struct RecognitionInput {
    pub segment: super::vad::SpeechSegment,
    pub source: Option<String>,
}

impl std::ops::Deref for RecognitionInput {
    type Target = super::vad::SpeechSegment;
    fn deref(&self) -> &Self::Target {
        &self.segment
    }
}

impl RecognitionInput {
    pub(crate) fn mixed(segment: super::vad::SpeechSegment) -> Self {
        Self {
            segment,
            source: None,
        }
    }
}

/// Prefer the retained lossless capture when it still matches the recording.
/// Both tracks are required so choosing source audio cannot omit one side.
pub(crate) fn decode_enhancement_audio(path: &std::path::Path) -> Result<EnhancementAudio> {
    let can_use_stems = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["mp4", "m4a", "aac"].contains(&e.to_ascii_lowercase().as_str()));
    if can_use_stems {
        if let Some(folder) = path.parent() {
            let microphone = folder.join(".diarization/microphone.flac");
            let system = folder.join(".diarization/system.flac");
            if microphone.is_file() && system.is_file() {
                let sources = (|| -> Result<EnhancementAudio> {
                    let primary_time = std::fs::metadata(path)?.modified()?;
                    for source in [&microphone, &system] {
                        if primary_time
                            .duration_since(std::fs::metadata(source)?.modified()?)
                            .unwrap_or_default()
                            > std::time::Duration::from_secs(5)
                        {
                            return Err(anyhow!(
                                "the recording changed after the retained source audio"
                            ));
                        }
                    }
                    // Probe container duration without decoding the full MP4 (~1.4 GB/hr WAV avoided).
                    let primary_duration = super::decoder::probe_duration_with_ffmpeg(path);
                    let (mic_res, sys_res) = rayon::join(
                        || super::decoder::decode_audio_file(&microphone),
                        || super::decoder::decode_audio_file(&system),
                    );
                    let mic = mic_res?;
                    let sys = sys_res?;
                    let duration_matches = match primary_duration {
                        Some(dur) => (mic.duration_seconds - dur).abs() <= 0.15,
                        None => {
                            let primary = super::decoder::decode_audio_file(path)?;
                            (mic.duration_seconds - primary.duration_seconds).abs() <= 0.1
                        }
                    };
                    if mic.sample_rate != 16000
                        || sys.sample_rate != 16000
                        || mic.channels != 1
                        || sys.channels != 1
                        || mic.samples.len() != sys.samples.len()
                        || mic.samples.is_empty()
                        || !duration_matches
                    {
                        return Err(anyhow!("retained source tracks do not match the recording"));
                    }
                    let samples = mic
                        .samples
                        .iter()
                        .zip(&sys.samples)
                        .map(|(mic, sys)| (mic + sys).clamp(-1.0, 1.0))
                        .collect();
                    Ok(EnhancementAudio {
                        mixed: super::decoder::DecodedAudio {
                            samples,
                            sample_rate: 16000,
                            channels: 1,
                            duration_seconds: mic.duration_seconds,
                        },
                        tracks: vec![("microphone".into(), mic), ("system".into(), sys)],
                    })
                })();
                match sources {
                    Ok(source) => {
                        log::info!(
                            "Enhance is using the retained lossless microphone and system tracks"
                        );
                        return Ok(source);
                    }
                    Err(error) => {
                        log::warn!("Enhance kept the mixed recording because {error}");
                    }
                }
            }
        }
    }
    let primary = super::decoder::decode_audio_file(path)?;
    Ok(EnhancementAudio {
        mixed: primary,
        tracks: Vec::new(),
    })
}

/// Fraction of a track's typical speech level below which audio is faint.
/// On the checked call, echo and noise sat at 3-7%; real speech above 24%.
const FAINT_LEVEL: f64 = 0.15;

fn rms(samples: &[f32]) -> f64 {
    (samples.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / samples.len().max(1) as f64).sqrt()
}

/// Median speech level of one track, used to judge pickup on that track.
fn typical_speech_level(spans: &[super::vad::SpeechSegment]) -> f64 {
    let mut levels: Vec<f64> = spans.iter().map(|span| rms(&span.samples)).collect();
    levels.sort_by(f64::total_cmp);
    levels.get(levels.len() / 2).copied().unwrap_or(0.0)
}

/// Reject pickup of the other capture track. Both rules need the other track
/// to be at least 10 times louder, so quiet speech alone always remains.
/// Pickup is either far below this track's own typical speech level, or very
/// weak with a volume pattern that follows the other track.
fn weak_cross_track_pickup(
    segment: &super::vad::SpeechSegment,
    other: &super::decoder::DecodedAudio,
    typical_level: f64,
) -> bool {
    let from = (segment.start_timestamp_ms * 16.0).round() as usize;
    let to = (segment.end_timestamp_ms * 16.0).round() as usize;
    let Some(reference) = other.samples.get(from..to) else {
        return false;
    };
    let count = segment.samples.len().min(reference.len());
    if count == 0 {
        return false;
    }
    let level = rms(&segment.samples[..count]);
    if level <= 0.0 || rms(&reference[..count]) < level * 10.0 {
        return false;
    }
    if level < typical_level * FAINT_LEVEL {
        return true;
    }
    if level >= 0.01 || count < 16000 {
        return false;
    }
    correlated_envelopes(&segment.samples[..count], &reference[..count], 0.65)
}

/// A loudspeaker can reach the microphone near normal speech level. Require
/// a much closer volume pattern here than for faint pickup. Use one mixed
/// transcription pass when this happens; the microphone can also hold a reply.
fn loud_microphone_pickup(samples: &[f32], from: usize, other: &[f32]) -> bool {
    let Some(reference) = other.get(from..from + samples.len()) else {
        return false;
    };
    // Keep the existing weak-pickup path for a microphone at least ten times
    // quieter than the system input. Either input can be louder otherwise.
    samples.len() >= 16000
        && rms(samples) > rms(reference) * 0.1
        && correlated_envelopes(samples, reference, 0.9)
}

fn correlated_envelopes(samples: &[f32], reference: &[f32], threshold: f64) -> bool {
    const FRAME: usize = 160; // 10 ms at 16 kHz
    let envelope = |samples: &[f32]| samples.chunks_exact(FRAME).map(rms).collect::<Vec<_>>();
    let local = envelope(samples);
    let remote = envelope(reference);
    for lag in -50i32..=50 {
        // Allow capture and playback delay up to 500 ms.
        let a = lag.max(0) as usize;
        let b = (-lag).max(0) as usize;
        let n = local
            .len()
            .saturating_sub(a)
            .min(remote.len().saturating_sub(b));
        if n < 100 {
            continue;
        }
        let mut x = 0.0;
        let mut y = 0.0;
        let mut xx = 0.0;
        let mut yy = 0.0;
        let mut xy = 0.0;
        for i in 0..n {
            let u = local[a + i];
            let v = remote[b + i];
            x += u;
            y += v;
            xx += u * u;
            yy += v * v;
            xy += u * v;
        }
        let n = n as f64;
        let variance = (xx - x * x / n) * (yy - y * y / n);
        if variance > 1e-20 && (xy - x * y / n) / variance.sqrt() >= threshold {
            return true;
        }
    }
    false
}

/// Share the recognition choice with speaker analysis so source-tagged speech
/// keeps its source windows, including real simultaneous microphone speech.
pub(crate) fn use_mixed_capture(audio: &EnhancementAudio) -> bool {
    if audio.tracks.is_empty() {
        return true;
    }
    // A microphone with loud pickup can also hold independent local replies.
    // Decode the complete mix once; do not remove microphone speech based on
    // a volume pattern averaged across a reply. Check fixed six-second windows
    // before VAD so this choice does not depend on a model's input context.
    let mic = audio
        .tracks
        .iter()
        .find(|(source, _)| source == "microphone");
    let system = audio.tracks.iter().find(|(source, _)| source == "system");
    if let (Some((_, mic)), Some((_, system))) = (mic, system) {
        const WINDOW: usize = 6 * 16000;
        return mic
            .samples
            .chunks(WINDOW)
            .enumerate()
            .any(|(index, samples)| {
                loud_microphone_pickup(samples, index * WINDOW, &system.samples)
            });
    }
    false
}

pub(crate) fn recognition_inputs_with_mode(
    audio: &EnhancementAudio,
    engine: super::common::BatchEngine,
    pause_ms: u32,
    known_speech: &[Transcript],
    use_mixed: bool,
    mut progress: impl FnMut(u32, usize) -> bool,
) -> Result<Vec<RecognitionInput>> {
    let policy = engine.enhancement_input_policy();
    let mixed_inputs = |progress: &mut dyn FnMut(u32, usize) -> bool| {
        Ok(recognition_speech_segments_with_context(
            &audio.mixed,
            pause_ms,
            known_speech,
            policy.context_target_ms,
            progress,
        )?
        .into_iter()
        .map(RecognitionInput::mixed)
        .collect())
    };
    if use_mixed {
        return mixed_inputs(&mut progress);
    }
    let mut inputs = Vec::new();
    // Joined context includes pauses. Recovery must measure coverage by the
    // speech a track actually holds, or a quiet row on the other track that
    // falls in such a pause would count as covered and never be decoded.
    let mut speech_ranges = Vec::new();
    let mut track_levels = Vec::new();
    for (index, (source, track)) in audio.tracks.iter().enumerate() {
        let (detected, converted) = detected_speech(track, pause_ms, &[], |percent, count| {
            progress(
                (index as u32 * 100 + percent) / audio.tracks.len() as u32,
                count,
            )
        })?;
        let spans = speech_context(&detected, &converted);
        let other = &audio.tracks[1 - index].1;
        // Pickup detection uses the same short analysis windows for every
        // engine. The recognizer's context size must not change that evidence.
        let typical_level = typical_speech_level(&spans);
        track_levels.push((source.as_str(), track.samples.as_slice(), typical_level));
        let retained: Vec<_> = spans
            .into_iter()
            .filter(|segment| !weak_cross_track_pickup(segment, other, typical_level))
            .collect();
        speech_ranges.extend(
            detected
                .iter()
                .filter(|span| {
                    retained.iter().any(|window| {
                        window.start_timestamp_ms <= span.start_timestamp_ms
                            && span.end_timestamp_ms <= window.end_timestamp_ms
                    })
                })
                .map(|span| (span.start_timestamp_ms, span.end_timestamp_ms)),
        );
        inputs.extend(
            speech_context_with_target(&retained, &track.samples, policy.context_target_ms)
                .into_iter()
                .map(|segment| RecognitionInput {
                    segment,
                    source: Some(source.clone()),
                }),
        );
    }
    // Quiet speech missed on both inputs still gets a recognition pass. Do not
    // copy all baseline regions onto both tracks: this would decode silence.
    let mixed: std::borrow::Cow<'_, [f32]> =
        if audio.mixed.sample_rate == 16000 && audio.mixed.channels == 1 {
            std::borrow::Cow::Borrowed(&audio.mixed.samples)
        } else {
            std::borrow::Cow::Owned(audio.mixed.to_whisper_format())
        };
    let mut missed = Vec::new();
    for row in known_speech {
        let (Some(start), Some(end)) = (row.audio_start_time, row.audio_end_time) else {
            continue;
        };
        if !start.is_finite()
            || !end.is_finite()
            || start < 0.0
            || end <= start
            || !row.transcript.chars().any(char::is_alphanumeric)
            || uncovered_ms(start * 1000.0, end * 1000.0, speech_ranges.iter().copied())
                < MIN_RECOVERY_MS
        {
            continue;
        }
        let from = ((start - 1.0).max(0.0) * 16000.0).round() as usize;
        let to = (((end + 1.0) * 16000.0).round() as usize).min(mixed.len());
        if let Some(samples) = mixed.get(from..to).filter(|samples| !samples.is_empty()) {
            missed.push(super::vad::SpeechSegment {
                samples: samples.to_vec(),
                start_timestamp_ms: from as f64 / 16.0,
                end_timestamp_ms: to as f64 / 16.0,
                confidence: 0.0,
            });
        }
    }
    // The recovery padding and joined context can reach track speech. The mix
    // contains both tracks, so decode only the audio no track speech covers.
    let input_ranges: Vec<_> = inputs
        .iter()
        .map(|input| {
            (
                input.source.clone().unwrap_or_default(),
                input.start_timestamp_ms,
                input.end_timestamp_ms,
            )
        })
        .collect();
    inputs.extend(
        speech_context_with_target(&missed, &mixed, policy.context_target_ms)
            .iter()
            .flat_map(|segment| outside_inputs(segment, &speech_ranges, &mixed))
            // Clipping can leave slivers of padding next to a track input.
            .filter(|piece| piece.end_timestamp_ms - piece.start_timestamp_ms >= MIN_RECOVERY_MS)
            // A piece inside a track's joined input is a pause of that track.
            .filter(|piece| {
                let covering: Vec<&str> = input_ranges
                    .iter()
                    .filter(|(_, a, b)| {
                        *a < piece.end_timestamp_ms && *b > piece.start_timestamp_ms
                    })
                    .map(|(source, _, _)| source.as_str())
                    .collect();
                covering.is_empty() || decode_recovered_pause(piece, &covering, &track_levels)
            })
            .map(RecognitionInput::mixed),
    );
    inputs.sort_by(|a, b| {
        a.start_timestamp_ms
            .total_cmp(&b.start_timestamp_ms)
            .then(a.source.cmp(&b.source))
    });
    Ok(inputs)
}

/// Recover a live row whose speech no input covers, including the uncovered
/// part of a row an input only partly overlaps. Gaps shorter than this are
/// pauses between inputs; decoding them alone invites invented text.
const MIN_RECOVERY_MS: f64 = 500.0;

fn uncovered_ms(start_ms: f64, end_ms: f64, spans: impl IntoIterator<Item = (f64, f64)>) -> f64 {
    let mut covered: Vec<_> = spans
        .into_iter()
        .map(|(a, b)| (a.max(start_ms), b.min(end_ms)))
        .filter(|(a, b)| b > a)
        .collect();
    covered.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut cursor = start_ms;
    let mut free = 0.0;
    for (a, b) in covered {
        free += (a - cursor).max(0.0);
        cursor = cursor.max(b);
    }
    free + (end_ms - cursor).max(0.0)
}

/// Decide whether to decode a recovered piece that lies inside the joined
/// input of the `covering` tracks. Live row times are estimates and
/// recognizers invent text for silence, so a track must be audible there.
/// That track must not be a covering one: its input already holds the audio,
/// and the mix would decode its words a second time.
fn decode_recovered_pause(
    piece: &super::vad::SpeechSegment,
    covering: &[&str],
    tracks: &[(&str, &[f32], f64)],
) -> bool {
    let mut audible_tracks = tracks
        .iter()
        .filter(|(_, samples, typical)| audible(piece, samples, *typical))
        .map(|(source, _, _)| *source)
        .peekable();
    audible_tracks.peek().is_some() && audible_tracks.all(|source| !covering.contains(&source))
}

/// The track reaches the level below which pickup counts as faint. A track
/// with no detected speech has no level to compare against, so it never
/// counts as audible.
fn audible(piece: &super::vad::SpeechSegment, samples: &[f32], typical: f64) -> bool {
    let from = (piece.start_timestamp_ms * 16.0).round() as usize;
    let to = (piece.end_timestamp_ms * 16.0).round() as usize;
    typical > 0.0
        && samples
            .get(from..to.min(samples.len()))
            .filter(|window| !window.is_empty())
            .is_some_and(|window| rms(window) >= typical * FAINT_LEVEL)
}

/// Remove the time ranges in `taken` from a 16 kHz span of `audio`.
fn outside_inputs(
    segment: &super::vad::SpeechSegment,
    taken: &[(f64, f64)],
    audio: &[f32],
) -> Vec<super::vad::SpeechSegment> {
    let mut covered: Vec<_> = taken
        .iter()
        .copied()
        .filter(|(start, end)| {
            *end > segment.start_timestamp_ms && *start < segment.end_timestamp_ms
        })
        .collect();
    covered.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut free = Vec::new();
    let mut cursor = segment.start_timestamp_ms;
    for (start, end) in covered {
        if start > cursor {
            free.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if cursor < segment.end_timestamp_ms {
        free.push((cursor, segment.end_timestamp_ms));
    }
    free.into_iter()
        .filter_map(|(start, end)| {
            let from = (start * 16.0).round() as usize;
            let to = ((end * 16.0).round() as usize).min(audio.len());
            (from < to).then(|| super::vad::SpeechSegment {
                samples: audio[from..to].to_vec(),
                start_timestamp_ms: start,
                end_timestamp_ms: end,
                confidence: segment.confidence,
            })
        })
        .collect()
}

fn recognition_speech_segments_with_context(
    decoded: &super::decoder::DecodedAudio,
    pause_ms: u32,
    known_speech: &[Transcript],
    context_target_ms: f64,
    progress: impl FnMut(u32, usize) -> bool,
) -> Result<Vec<super::vad::SpeechSegment>> {
    let (spans, converted) = detected_speech(decoded, pause_ms, known_speech, progress)?;
    Ok(speech_context_with_target(
        &spans,
        &converted,
        context_target_ms,
    ))
}

/// Detected speech spans, without joined context, and the 16 kHz audio they
/// were cut from.
fn detected_speech(
    decoded: &super::decoder::DecodedAudio,
    pause_ms: u32,
    known_speech: &[Transcript],
    mut progress: impl FnMut(u32, usize) -> bool,
) -> Result<(Vec<super::vad::SpeechSegment>, Vec<f32>)> {
    let converted = decoded.to_whisper_format();
    let mut spans = super::vad::batch_speech_segments(&converted, pause_ms, &mut progress)?;
    for row in known_speech {
        let (Some(start), Some(end)) = (row.audio_start_time, row.audio_end_time) else {
            continue;
        };
        if !start.is_finite()
            || !end.is_finite()
            || start < 0.0
            || end <= start
            || !row.transcript.chars().any(char::is_alphanumeric)
        {
            continue;
        }
        // Recovered audio overlapping a span merges with it below.
        if uncovered_ms(
            start * 1000.0,
            end * 1000.0,
            spans
                .iter()
                .map(|span| (span.start_timestamp_ms, span.end_timestamp_ms)),
        ) < MIN_RECOVERY_MS
        {
            continue;
        }
        // A live transcription is evidence that this region needs another
        // recognition pass, even if saved-audio VAD did not detect it.
        let from = ((start - 1.0).max(0.0) * 16000.0).round() as usize;
        let to = (((end + 1.0) * 16000.0).round() as usize).min(converted.len());
        if let Some(samples) = converted.get(from..to).filter(|s| !s.is_empty()) {
            spans.push(super::vad::SpeechSegment {
                samples: samples.to_vec(),
                start_timestamp_ms: from as f64 / 16.0,
                end_timestamp_ms: to as f64 / 16.0,
                confidence: 0.0,
            });
        }
    }
    spans.sort_by(|a, b| a.start_timestamp_ms.total_cmp(&b.start_timestamp_ms));
    let mut distinct: Vec<super::vad::SpeechSegment> = Vec::new();
    for span in spans {
        if let Some(previous) = distinct.last_mut() {
            if span.start_timestamp_ms <= previous.end_timestamp_ms {
                let end = previous.end_timestamp_ms.max(span.end_timestamp_ms);
                let from = (previous.start_timestamp_ms * 16.0).round() as usize;
                let to = ((end * 16.0).round() as usize).min(converted.len());
                previous.samples = converted[from..to].to_vec();
                previous.end_timestamp_ms = end;
                continue;
            }
        }
        distinct.push(span);
    }
    Ok((distinct, converted))
}

/// Rows without word times span their whole input. More words than the audio
/// can hold is not a transcription of it: on a 1.1-second clip Whisper returned
/// a nine-word caption credit. Real speech on the checked call stayed under
/// 5 words per second.
pub(crate) fn untimed_row(text: String, start_ms: f64, end_ms: f64) -> Option<(String, f64, f64)> {
    const MAX_WORDS_PER_SECOND: f64 = 6.0;
    let words = text.split_whitespace().count();
    if words == 0 {
        return None;
    }
    let seconds = ((end_ms - start_ms) / 1000.0).max(0.0);
    if words >= 4 && words as f64 > seconds * MAX_WORDS_PER_SECOND {
        log::warn!(
            "Discarding {words} words decoded from {seconds:.1}s of audio at {:.1}s: more than speech can hold",
            start_ms / 1000.0
        );
        return None;
    }
    Some((text, start_ms, end_ms))
}

/// Longest pause that recognition context joins across.
pub(crate) const CONTEXT_MAX_GAP_MS: f64 = 4_000.0;

/// Give short recognition inputs nearby speech context. Keep the original audio
/// between spans, including pauses; do not concatenate isolated speech bursts.
pub(crate) fn speech_context(
    segments: &[super::vad::SpeechSegment],
    audio: &[f32],
) -> Vec<super::vad::SpeechSegment> {
    speech_context_with_target(segments, audio, 8_000.0)
}

fn speech_context_with_target(
    segments: &[super::vad::SpeechSegment],
    audio: &[f32],
    context_target_ms: f64,
) -> Vec<super::vad::SpeechSegment> {
    let mut grouped: Vec<super::vad::SpeechSegment> = Vec::new();
    for segment in segments {
        if let Some(previous) = grouped.last_mut() {
            // Overlapping spans always merge, so no audio is decoded twice.
            // Recovered baseline regions can overlap or contain each other.
            let overlaps = segment.start_timestamp_ms <= previous.end_timestamp_ms;
            if overlaps
                || (previous.end_timestamp_ms - previous.start_timestamp_ms < context_target_ms
                    && segment.start_timestamp_ms - previous.end_timestamp_ms <= CONTEXT_MAX_GAP_MS)
            {
                let end_ms = previous.end_timestamp_ms.max(segment.end_timestamp_ms);
                let start = (previous.start_timestamp_ms.max(0.0) * 16.0).round() as usize;
                let end = (end_ms.max(0.0) * 16.0).round() as usize;
                if let Some(samples) = audio.get(start..end) {
                    previous.samples = samples.to_vec();
                    previous.end_timestamp_ms = end_ms;
                    previous.confidence = previous.confidence.min(segment.confidence);
                    continue;
                }
            }
        }
        grouped.push(segment.clone());
    }
    grouped
}

/// Bound long input at quiet points, independently of speaker estimates.
/// Remove any context overlap so Enhance cannot repeat words.
pub(crate) fn input_chunks(
    segment: &super::vad::SpeechSegment,
    max_samples: usize,
) -> Vec<super::vad::SpeechSegment> {
    let duration = segment.end_timestamp_ms - segment.start_timestamp_ms;
    if segment.samples.is_empty() || duration <= 0.0 {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut cursor = segment.start_timestamp_ms;
    if max_samples == 0 {
        return Vec::new();
    }
    let split_target = max_samples
        .saturating_sub(4 * 16_000)
        .max(max_samples / 2)
        .max(1);
    for mut chunk in super::common::split_segment_at_silence(segment, split_target) {
        if chunk.start_timestamp_ms < cursor {
            let trim = ((cursor - chunk.start_timestamp_ms)
                / (chunk.end_timestamp_ms - chunk.start_timestamp_ms)
                * chunk.samples.len() as f64)
                .round() as usize;
            chunk.samples.drain(..trim.min(chunk.samples.len()));
            chunk.start_timestamp_ms = cursor;
        }
        cursor = chunk.end_timestamp_ms;
        // The search target is soft; the backend's input limit is strict.
        // Splitting the final slice also covers small future backend budgets.
        let ms_per_sample =
            (chunk.end_timestamp_ms - chunk.start_timestamp_ms) / chunk.samples.len().max(1) as f64;
        for (index, samples) in chunk.samples.chunks(max_samples).enumerate() {
            let start = chunk.start_timestamp_ms + (index * max_samples) as f64 * ms_per_sample;
            chunks.push(super::vad::SpeechSegment {
                samples: samples.to_vec(),
                start_timestamp_ms: start,
                end_timestamp_ms: start + samples.len() as f64 * ms_per_sample,
                confidence: chunk.confidence,
            });
        }
    }
    chunks
}

pub(crate) fn transcript_rows(meeting_id: &str, segments: &[TranscriptSegment]) -> Vec<Transcript> {
    segments
        .iter()
        .map(|segment| Transcript {
            id: segment.id.clone(),
            meeting_id: meeting_id.to_string(),
            transcript: segment.text.clone(),
            timestamp: segment.timestamp.clone(),
            summary: None,
            action_items: None,
            key_points: None,
            audio_start_time: segment.audio_start_time,
            audio_end_time: segment.audio_end_time,
            duration: segment.duration,
        })
        .collect()
}

// Separate WAL databases cannot share a crash-atomic commit. Persist the
// publication intent first, then commit core rows, then speaker data. Startup
// resolves the intent before it serves transcript data. FULL synchronization
// makes each step durable before the next database is changed.
const CORE_ROWS: &str = "SELECT id, meeting_id, transcript, timestamp, summary, action_items, key_points,
    audio_start_time, audio_end_time, duration FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time, id";

async fn durable_connection(pool: &SqlitePool) -> Result<SqliteConnection> {
    Ok(SqliteConnection::connect_with(
        &pool
            .connect_options()
            .as_ref()
            .clone()
            .synchronous(sqlx::sqlite::SqliteSynchronous::Full),
    )
    .await?)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum SpeakerChange {
    Undo {
        restore_speakers: String,
        restore_core: String,
        undo_id: String,
    },
    Preserve { preserve_speakers: bool },
    Labels(EnhancementSpeakerLabels),
}

/// Transfer saved labels by their audio coverage without running speaker analysis.
/// Keep the original speaker intervals, status, names, profiles and colors.
async fn preserve_speaker_labels(
    connection: &mut SqliteConnection,
    meeting_id: &str,
    original_rows: &str,
    proposed_rows: &str,
) -> Result<bool> {
    let mut snapshot: serde_json::Value = serde_json::from_str(
        &super::enhancement_review::speaker_snapshot_on(connection, meeting_id).await?,
    )?;
    let metadata = snapshot["transcript_speakers"].as_array().unwrap();
    if metadata.is_empty() && snapshot["speaker_segments"].as_array().unwrap().is_empty() {
        return Ok(false);
    }
    let original: Vec<Transcript> = serde_json::from_str(original_rows)?;
    let proposed: Vec<Transcript> = serde_json::from_str(proposed_rows)?;
    let mut groups = std::collections::BTreeMap::<String, (serde_json::Value, Vec<(f64, f64)>)>::new();
    for row in metadata {
        let old = original.iter().find(|old| row["transcript_id"].as_str() == Some(old.id.as_str()));
        let start = row["audio_start_time"].as_f64().or_else(|| old.and_then(|old| old.audio_start_time));
        let end = row["audio_end_time"].as_f64().or_else(|| old.and_then(|old| old.audio_end_time));
        if let (Some(start), Some(end)) = (start, end) {
            let key = serde_json::to_string(&serde_json::json!([
                row["speaker_id"], row["speaker_label"], row["is_overlap"], row["candidate_speaker_ids"],
                row["speaker_profile_id"], row["speaker_source"], row["speaker_color"],
                row["diarization_status"], row["diarization_method"],
            ]))?;
            groups.entry(key).or_insert_with(|| (row.clone(), Vec::new())).1.push((start * 1000.0, end * 1000.0));
        }
    }
    let mut remapped = Vec::new();
    for row in proposed {
        let (Some(start), Some(end)) = (row.audio_start_time, row.audio_end_time) else { continue; };
        let duration = (end - start) * 1000.0;
        if duration <= 0.0 { continue; }
        let mut matches = groups.values().filter(|(_, spans)| {
            duration - uncovered_ms(start * 1000.0, end * 1000.0, spans.iter().copied()) > duration / 2.0
        });
        if let Some((saved, _)) = matches.next() {
            // Conflicting majorities need review; do not guess a speaker.
            if matches.next().is_some() { continue; }
            let mut saved = saved.clone();
            saved["transcript_id"] = serde_json::json!(row.id);
            saved["audio_start_time"] = serde_json::json!(start);
            saved["audio_end_time"] = serde_json::json!(end);
            remapped.push(saved);
        }
    }
    if remapped.is_empty() && !metadata.is_empty() {
        return Err(anyhow!("Saved speaker labels could not be matched to the enhanced rows. The saved transcript was kept. Enable speaker assignment to try again."));
    }
    snapshot["transcript_speakers"] = serde_json::json!(remapped);
    if snapshot["meeting_diarization_status"].as_array().unwrap().is_empty() {
        snapshot["meeting_diarization_status"] = serde_json::json!([{
            "meeting_id": meeting_id, "current_status": "none", "progress": 0,
        }]);
    }
    super::enhancement_review::restore_speakers(connection, meeting_id, &serde_json::to_string(&snapshot)?).await?;
    Ok(true)
}

async fn write_speakers(
    connection: &mut SqliteConnection,
    meeting_id: &str,
    change: Option<&SpeakerChange>,
    original_rows: &str,
    proposed_rows: &str,
) -> Result<()> {
    if let Some(SpeakerChange::Undo {
        restore_speakers,
        undo_id,
        ..
    }) = change
    {
        super::enhancement_review::restore_speakers(connection, meeting_id, restore_speakers)
            .await?;
        sqlx::query("UPDATE enhancement_reviews SET state='undone' WHERE id=? AND meeting_id=?")
            .bind(undo_id)
            .bind(meeting_id)
            .execute(&mut *connection)
            .await?;
    } else if let Some(SpeakerChange::Labels(labels)) = change {
        labels.write(connection, meeting_id).await?;
    } else if !matches!(change, Some(SpeakerChange::Preserve { preserve_speakers: true }))
        || !preserve_speaker_labels(connection, meeting_id, original_rows, proposed_rows).await? {
        for table in ["transcript_speakers", "speaker_segments"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE meeting_id = ?"))
                .bind(meeting_id)
                .execute(&mut *connection)
                .await?;
        }
        sqlx::query("INSERT INTO meeting_diarization_status (meeting_id, current_status, progress)
            VALUES (?, 'none', 0) ON CONFLICT(meeting_id) DO UPDATE SET current_status = 'none', progress = 0,
            failure_reason = NULL, run_id = NULL, assigned_coverage = NULL, transcription_success_rate = NULL,
            updated_at = CURRENT_TIMESTAMP").bind(meeting_id).execute(&mut *connection).await?;
    }
    let snapshot = super::enhancement_review::speaker_snapshot_on(connection, meeting_id).await?;
    sqlx::query("UPDATE enhancement_reviews SET state = 'applied', applied_speakers = ? WHERE meeting_id = ? AND state = 'pending' AND json_extract(payload, '$.publication_rows') = ?")
        .bind(snapshot).bind(meeting_id).bind(proposed_rows).execute(&mut *connection).await?;
    sqlx::query("DELETE FROM enhancement_publications WHERE meeting_id = ?")
        .bind(meeting_id)
        .execute(connection)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Publication {
    meeting_id: String,
    original_rows: String,
    proposed_rows: String,
    core_backup: String,
    speaker_labels: Option<String>,
}

async fn remove_intent(feature: &SqlitePool, meeting_id: &str) -> Result<()> {
    let mut connection = durable_connection(feature).await?;
    sqlx::query("DELETE FROM enhancement_publications WHERE meeting_id = ?")
        .bind(meeting_id)
        .execute(&mut connection)
        .await?;
    Ok(())
}

pub(crate) async fn reconcile_publications(core: &SqlitePool, feature: &SqlitePool) -> Result<()> {
    let pending: Vec<Publication> = sqlx::query_as("SELECT * FROM enhancement_publications")
        .fetch_all(feature)
        .await?;
    for publication in pending {
        let meeting_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM meetings WHERE id = ?)")
                .bind(&publication.meeting_id)
                .fetch_one(core)
                .await?;
        if !meeting_exists {
            // Deletion is authoritative, including a stop between core
            // deletion and feature-store cleanup. Never recreate the meeting.
            remove_intent(feature, &publication.meeting_id).await?;
            continue;
        }
        let actual: Vec<Transcript> = sqlx::query_as(CORE_ROWS)
            .bind(&publication.meeting_id)
            .fetch_all(core)
            .await?;
        let actual = serde_json::to_string(&actual)?;
        if actual == publication.original_rows {
            // The core write never committed. Old speaker data is untouched.
            remove_intent(feature, &publication.meeting_id).await?;
        } else if actual == publication.proposed_rows {
            let labels = publication
                .speaker_labels
                .as_deref()
                .map(serde_json::from_str::<SpeakerChange>)
                .transpose()?;
            let mut connection = durable_connection(feature).await?;
            let mut tx = connection.begin().await?;
            write_speakers(
                &mut tx,
                &publication.meeting_id,
                labels.as_ref(),
                &publication.original_rows,
                &publication.proposed_rows,
            )
            .await?;
            tx.commit().await?;
        } else {
            log::warn!("Enhance recovery could not match the saved transcript for {}; current transcript retained and speaker review required", publication.meeting_id);
            let mut connection = durable_connection(feature).await?;
            let mut tx = connection.begin().await?;
            sqlx::query("INSERT INTO meeting_diarization_status (meeting_id, current_status, progress, failure_reason)
                VALUES (?, 'needs_review', 0, ?)
                ON CONFLICT(meeting_id) DO UPDATE SET current_status = 'needs_review', progress = 0,
                    failure_reason = excluded.failure_reason, assigned_coverage = NULL,
                    transcription_success_rate = NULL, updated_at = CURRENT_TIMESTAMP")
                .bind(&publication.meeting_id)
                .bind("Enhance recovery could not match the saved transcript. The current transcript was kept. Review the speaker labels or run speaker identification again.")
                .execute(&mut *tx).await?;
            sqlx::query("DELETE FROM enhancement_publications WHERE meeting_id = ?")
                .bind(&publication.meeting_id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
    }
    Ok(())
}

async fn restore_core(core: &SqlitePool, publication: &Publication) -> Result<()> {
    let mut connection = durable_connection(core).await?;
    let mut tx = connection.begin().await?;
    let actual: Vec<Transcript> = sqlx::query_as(CORE_ROWS)
        .bind(&publication.meeting_id)
        .fetch_all(&mut *tx)
        .await?;
    if serde_json::to_string(&actual)? != publication.proposed_rows {
        return Err(anyhow!(
            "The transcript changed before Enhance recovery. The recovery record was kept."
        ));
    }
    sqlx::query("DELETE FROM transcripts WHERE meeting_id = ?")
        .bind(&publication.meeting_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, summary, action_items, key_points,
            audio_start_time, audio_end_time, duration, speaker)
        SELECT json_extract(value, '$.id'), json_extract(value, '$.meeting_id'), json_extract(value, '$.transcript'),
            json_extract(value, '$.timestamp'), json_extract(value, '$.summary'), json_extract(value, '$.action_items'),
            json_extract(value, '$.key_points'), json_extract(value, '$.audio_start_time'), json_extract(value, '$.audio_end_time'),
            json_extract(value, '$.duration'), json_extract(value, '$.speaker') FROM json_each(?)")
        .bind(&publication.core_backup).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn publish_with_speaker_policy(
    core: &SqlitePool,
    feature: &SqlitePool,
    meeting_id: &str,
    original: &[Transcript],
    segments: &[TranscriptSegment],
    labels: Option<&EnhancementSpeakerLabels>,
    preserve_speakers: bool,
    cancelled: &AtomicBool,
) -> Result<()> {
    let change = match labels {
        Some(labels) => Some(serde_json::to_string(labels)?),
        None if preserve_speakers => Some(serde_json::to_string(&SpeakerChange::Preserve { preserve_speakers: true })?),
        None => None,
    };
    publish_change(
        core,
        feature,
        meeting_id,
        original,
        segments,
        change,
        cancelled,
    )
    .await
}

pub(crate) async fn publish_undo(
    core: &SqlitePool,
    feature: &SqlitePool,
    meeting_id: &str,
    original: &[Transcript],
    proposal: &super::enhancement_review::Proposal,
    id: &str,
) -> Result<()> {
    let change = SpeakerChange::Undo {
        restore_speakers: proposal.speaker_backup.clone(),
        restore_core: serde_json::to_string(&proposal.core_backup)?,
        undo_id: id.into(),
    };
    publish_change(
        core,
        feature,
        meeting_id,
        original,
        &super::enhancement_review::original_segments(proposal)?,
        Some(serde_json::to_string(&change)?),
        &AtomicBool::new(false),
    )
    .await
}

async fn publish_change(
    core: &SqlitePool,
    feature: &SqlitePool,
    meeting_id: &str,
    original: &[Transcript],
    segments: &[TranscriptSegment],
    speaker_change: Option<String>,
    cancelled: &AtomicBool,
) -> Result<()> {
    let change = speaker_change
        .as_deref()
        .map(serde_json::from_str::<SpeakerChange>)
        .transpose()?;
    if segments.is_empty() && !matches!(change, Some(SpeakerChange::Undo { .. })) {
        return Err(anyhow!(
            "No transcript text was found. The saved transcript was kept."
        ));
    }
    let mut core_connection = durable_connection(core).await?;
    let mut core_tx = core_connection.begin().await?;
    let current: Vec<Transcript> = sqlx::query_as(CORE_ROWS)
        .bind(meeting_id)
        .fetch_all(&mut *core_tx)
        .await?;
    if serde_json::to_string(&current)? != serde_json::to_string(original)? {
        return Err(anyhow!(
            "The transcript changed during enhancement. The saved transcript was kept."
        ));
    }
    let backup: Vec<crate::diarization::finalize::CoreTranscriptBackup> = sqlx::query_as(
        "SELECT id, meeting_id, transcript, timestamp, summary, action_items, key_points,
        audio_start_time, audio_end_time, duration, speaker FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time, id",
    ).bind(meeting_id).fetch_all(&mut *core_tx).await?;
    let mut proposed: Vec<Transcript> =
        if let Some(SpeakerChange::Undo { restore_core, .. }) = &change {
            serde_json::from_str(restore_core)?
        } else {
            transcript_rows(meeting_id, segments)
        };
    proposed.sort_by(|a, b| {
        a.audio_start_time
            .partial_cmp(&b.audio_start_time)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    let publication = Publication {
        meeting_id: meeting_id.into(),
        original_rows: serde_json::to_string(original)?,
        proposed_rows: serde_json::to_string(&proposed)?,
        core_backup: serde_json::to_string(&backup)?,
        speaker_labels: speaker_change,
    };
    let mut feature_connection = durable_connection(feature).await?;
    sqlx::query("INSERT INTO enhancement_publications (meeting_id, original_rows, proposed_rows, core_backup, speaker_labels)
        VALUES (?, ?, ?, ?, ?)")
        .bind(meeting_id).bind(&publication.original_rows).bind(&publication.proposed_rows)
        .bind(&publication.core_backup).bind(&publication.speaker_labels)
        .execute(&mut feature_connection).await?;
    let mut feature_tx = feature_connection.begin().await?;
    let prepared: Result<()> = async {
        // Validate and prepare speaker writes before changing the transcript.
        // These writes and removal of the recovery record commit together.
        write_speakers(&mut feature_tx, meeting_id, change.as_ref(), &publication.original_rows, &publication.proposed_rows).await?;
        sqlx::query("DELETE FROM transcripts WHERE meeting_id = ?")
            .bind(meeting_id).execute(&mut *core_tx).await?;
        if let Some(SpeakerChange::Undo{restore_core,..})=&change {
            sqlx::query("INSERT INTO transcripts (id,meeting_id,transcript,timestamp,summary,action_items,key_points,audio_start_time,audio_end_time,duration,speaker)
                SELECT json_extract(value,'$.id'),json_extract(value,'$.meeting_id'),json_extract(value,'$.transcript'),json_extract(value,'$.timestamp'),
                json_extract(value,'$.summary'),json_extract(value,'$.action_items'),json_extract(value,'$.key_points'),json_extract(value,'$.audio_start_time'),
                json_extract(value,'$.audio_end_time'),json_extract(value,'$.duration'),json_extract(value,'$.speaker') FROM json_each(?)")
                .bind(restore_core).execute(&mut *core_tx).await?;
        } else {
        for segment in segments {
            sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration)
                VALUES (?, ?, ?, ?, ?, ?, ?)").bind(&segment.id).bind(meeting_id).bind(&segment.text).bind(&segment.timestamp)
                .bind(segment.audio_start_time).bind(segment.audio_end_time).bind(segment.duration).execute(&mut *core_tx).await?;
        }
        }
        if cancelled.load(Ordering::SeqCst) {
            return Err(anyhow!("Enhancement cancelled. The saved transcript was kept."));
        }
        Ok(())
    }.await;
    if let Err(error) = prepared {
        feature_tx.rollback().await?;
        core_tx.rollback().await?;
        remove_intent(feature, meeting_id).await?;
        return Err(error);
    }
    if let Err(error) = core_tx.commit().await {
        feature_tx.rollback().await?;
        // A failed COMMIT can be ambiguous. Resolve from the durable rows.
        reconcile_publications(core, feature).await?;
        let actual = crate::diarization::finalize::load_transcripts(core, meeting_id).await?;
        if serde_json::to_string(&actual)? == publication.proposed_rows {
            return Ok(());
        }
        return Err(error.into());
    }
    if let Err(error) = feature_tx.commit().await {
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM enhancement_publications WHERE meeting_id = ?)",
        )
        .bind(meeting_id)
        .fetch_one(feature)
        .await?;
        if !pending {
            return Ok(());
        }
        restore_core(core, &publication).await?;
        remove_intent(feature, meeting_id).await?;
        return Err(error.into());
    }
    Ok(())
}
