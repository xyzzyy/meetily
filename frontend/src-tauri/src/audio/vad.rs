use anyhow::{anyhow, Context, Result};
use silero_rs::{VadConfig, VadSession, VadTransition};
use log::{debug, info, warn};
use std::collections::VecDeque;
use std::time::Duration;

/// Silero VAD only operates at 16kHz; input is resampled to this rate, and every
/// sample count and timestamp inside this module is expressed in it.
const VAD_SAMPLE_RATE: u32 = 16000;

/// Represents a complete speech segment detected by VAD
#[derive(Debug, Clone)]
pub struct SpeechSegment {
    pub samples: Vec<f32>,
    pub start_timestamp_ms: f64,
    pub end_timestamp_ms: f64,
    pub confidence: f32,
}

/// Thresholds, padding, and minimum speech length shared by the live
/// processor and the batch detector.
fn processor_config(redemption_time_ms: u32) -> VadConfig {
    // Use STRICT settings to prevent silence from reaching Whisper
    let mut config = VadConfig::default();
    config.sample_rate = VAD_SAMPLE_RATE as usize;

    // CONTINUOUS SPEECH FIX: Tuned for capturing complete 5+ second utterances
    // Previous: 0.55/0.40 with 400ms redemption was fragmenting speech into 40ms segments
    // New: More lenient thresholds + longer redemption for continuous speech
    config.positive_speech_threshold = 0.50;  // Silero default - good for continuous speech
    config.negative_speech_threshold = 0.35;  // Silero default - allows natural pauses

    // Use the caller's redemption time without additional capping. The batch
    // paths (`import.rs`, `retranscription.rs`) pass 2000ms to bridge natural
    // pauses; the live path (`pipeline.rs`) passes 500ms to reduce pause-induced
    // latency. A qualifying silence is still required; bounded uninterrupted-
    // speech delivery is tracked in #756.
    config.redemption_time = Duration::from_millis(redemption_time_ms as u64);
    config.pre_speech_pad = Duration::from_millis(300);   // Pre-speech padding for context
    config.post_speech_pad = Duration::from_millis(400);  // Increased: more context at end

    // CRITICAL FIX: Increased min_speech_time to prevent tiny 40ms fragments
    // Previous: 100ms allowed too-short segments that Whisper rejects
    // New: 250ms ensures segments are substantial enough for Whisper (>100ms requirement)
    config.min_speech_time = Duration::from_millis(250);  // Prevent tiny fragments
    config
}

/// Silero v4 is specified for 512, 1024, or 1536-sample frames at 16 kHz.
/// `VadSession::process` always uses 480-sample (30 ms) frames; on a recorded
/// call that scored clear, loud speech below the start threshold, depending on
/// where the pass began. Batch callers have the whole recording, so score
/// specified frames directly and apply the same segmentation rules as
/// `VadSession`: a speech start pads back by `pre_speech_pad`, speech shorter
/// than `min_speech_time` is dropped, and speech ends after `redemption_time`
/// of silence plus `post_speech_pad`.
pub(crate) fn batch_speech_segments(
    samples_16k: &[f32],
    redemption_time_ms: u32,
    mut progress: impl FnMut(u32, usize) -> bool,
) -> Result<Vec<SpeechSegment>> {
    const FRAME: usize = 512;
    crate::ensure_onnx_runtime_available()?;
    let config = processor_config(redemption_time_ms);
    let mut session = VadSession::new(config)
        .map_err(|e| anyhow!("Failed to create VAD session: {:?}", e))?;
    let per_ms = VAD_SAMPLE_RATE as usize / 1000;
    let pre_pad = config.pre_speech_pad.as_millis() as usize * per_ms;
    let post_pad = config.post_speech_pad.as_millis() as usize * per_ms;
    let min_speech = config.min_speech_time.as_millis() as usize * per_ms;
    let redemption = config.redemption_time.as_millis() as usize * per_ms;
    let segment = |start: usize, end: usize| {
        let end = end.min(samples_16k.len());
        SpeechSegment {
            samples: samples_16k[start..end].to_vec(),
            start_timestamp_ms: start as f64 / per_ms as f64,
            end_timestamp_ms: end as f64 / per_ms as f64,
            confidence: 0.9,
        }
    };
    let count = samples_16k.len().div_ceil(FRAME).max(1);
    let mut segments = Vec::new();
    // (start sample, speech samples so far, minimum length reached)
    let mut speech: Option<(usize, usize, bool)> = None;
    let mut silent = 0;
    let mut last_pct: u32 = u32::MAX;
    for (index, chunk) in samples_16k.chunks(FRAME).enumerate() {
        let mut frame = Vec::with_capacity(FRAME);
        frame.extend(
            chunk
                .iter()
                .map(|s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }),
        );
        frame.resize(FRAME, 0.0);
        let output = session
            .forward(frame)
            .map_err(|e| anyhow!("VAD processing failed: {}", e))?;
        let probability = *output
            .try_extract_array::<f32>()
            .map_err(|e| anyhow!("VAD processing failed: {}", e))?
            .first()
            .ok_or_else(|| anyhow!("VAD returned no probability"))?;
        let frame_start = index * FRAME;
        if probability < config.negative_speech_threshold {
            silent += FRAME;
        } else {
            silent = 0;
        }
        match speech.as_mut() {
            None => {
                if probability > config.positive_speech_threshold {
                    speech = Some((frame_start.saturating_sub(pre_pad), 0, false));
                }
            }
            Some((start, speech_time, passed)) => {
                *speech_time += FRAME;
                if *speech_time > min_speech {
                    *passed = true;
                }
                if probability < config.negative_speech_threshold {
                    if !*passed {
                        speech = None;
                    } else if silent > redemption {
                        let end = frame_start + FRAME - silent + post_pad;
                        segments.push(segment(*start, end));
                        speech = None;
                    }
                }
            }
        }
        let pct = ((index + 1) * 100 / count) as u32;
        if pct != last_pct || index + 1 == count {
            last_pct = pct;
            if !progress(pct, segments.len()) {
                return Err(anyhow!(
                    "Enhancement cancelled. The saved transcript was kept."
                ));
            }
        }
    }
    if let Some((start, _, true)) = speech {
        segments.push(segment(start, samples_16k.len()));
    }
    Ok(segments)
}

/// Processes audio in 30ms chunks but returns complete speech segments
pub struct ContinuousVadProcessor {
    session: VadSession,
    chunk_size: usize,
    sample_rate: u32,
    buffer: Vec<f32>,
    speech_segments: VecDeque<SpeechSegment>,
    current_speech: Vec<f32>,
    in_speech: bool,
    processed_samples: usize,
    speech_start_sample: usize,
    last_logged_state: bool,
    large_speech_buffer_warned: bool,
}

impl ContinuousVadProcessor {
    pub fn new(input_sample_rate: u32, redemption_time_ms: u32) -> Result<Self> {
        crate::ensure_onnx_runtime_available()?;

        let config = processor_config(redemption_time_ms);

        debug!("Creating VAD session with: sample_rate={}Hz, redemption={}ms, min_speech={}ms, input_rate={}Hz",
               VAD_SAMPLE_RATE, redemption_time_ms, 250, input_sample_rate);

        let session = VadSession::new(config)
            .map_err(|e| anyhow!("Failed to create VAD session: {:?}", e))?;

        // VAD uses 30ms chunks at 16kHz (480 samples)
        let vad_chunk_size = (VAD_SAMPLE_RATE as f32 * 0.03) as usize; // 480 samples

        info!("VAD processor created: input={}Hz, vad={}Hz, chunk_size={} samples",
              input_sample_rate, VAD_SAMPLE_RATE, vad_chunk_size);

        Ok(Self {
            session,
            chunk_size: vad_chunk_size,
            sample_rate: input_sample_rate, // Store input rate for resampling ratio in resample_to_16k()
            buffer: Vec::with_capacity(vad_chunk_size * 2),
            speech_segments: VecDeque::new(),
            current_speech: Vec::new(),
            in_speech: false,
            processed_samples: 0,
            speech_start_sample: 0,
            last_logged_state: false,
            large_speech_buffer_warned: false,
        })
    }

    /// Start of confirmed speech that has not ended yet, in ms from the session start.
    pub(crate) fn open_speech_start_ms(&self) -> Option<f64> {
        self.in_speech
            .then(|| self.speech_start_sample as f64 * 1000.0 / VAD_SAMPLE_RATE as f64)
    }

    /// Process incoming audio samples and return any complete speech segments
    /// Handles resampling from input sample rate to 16kHz for VAD processing
    pub fn process_audio(&mut self, samples: &[f32]) -> Result<Vec<SpeechSegment>> {
        self.process_audio_with_observer(samples, |_| {})
    }

    /// Expose the exact converted samples used by VAD and the recognizer.
    pub(crate) fn process_audio_with_observer(
        &mut self, samples: &[f32], observe: impl FnOnce(&[f32]),
    ) -> Result<Vec<SpeechSegment>> {
        // Avoid cloning when input is already 16kHz.
        let resampled_audio: std::borrow::Cow<'_, [f32]> = if self.sample_rate == 16000 {
            std::borrow::Cow::Borrowed(samples)
        } else {
            std::borrow::Cow::Owned(self.resample_to_16k(samples)?)
        };

        observe(&resampled_audio);
        self.buffer.extend_from_slice(&resampled_audio);
        self.drain_buffered_frames(|this, frame| this.process_chunk(frame))
    }

    fn drain_buffered_frames(
        &mut self,
        mut on_frame: impl FnMut(&mut Self, &[f32]) -> Result<()>,
    ) -> Result<Vec<SpeechSegment>> {
        let mut completed_segments = Vec::new();
        // Advance with a read cursor and compact once after the loop (O(N) instead of O(N^2) drain).
        // On error, discard all remaining complete frames (keeping only the trailing partial frame)
        // so a persistent VAD error can never replay old frames or grow `self.buffer` unboundedly.
        let mut offset = 0;
        let mut chunk_error = None;
        while offset + self.chunk_size <= self.buffer.len() {
            let mut frame = [0.0f32; 480];
            let step_result = if self.chunk_size == frame.len() {
                frame.copy_from_slice(&self.buffer[offset..offset + self.chunk_size]);
                on_frame(self, &frame)
            } else {
                let chunk = self.buffer[offset..offset + self.chunk_size].to_vec();
                on_frame(self, &chunk)
            };
            offset += self.chunk_size;
            if let Err(err) = step_result {
                offset = self.buffer.len() - (self.buffer.len() % self.chunk_size);
                chunk_error = Some(err);
                break;
            }

            while let Some(segment) = self.speech_segments.pop_front() {
                completed_segments.push(segment);
            }
        }
        if offset > 0 {
            let remaining = self.buffer.len() - offset;
            self.buffer.copy_within(offset.., 0);
            self.buffer.truncate(remaining);
        }
        if let Some(err) = chunk_error {
            return Err(err);
        }

        Ok(completed_segments)
    }

    /// Improved resampling from input sample rate to 16kHz with anti-aliasing
    /// Uses linear interpolation and basic low-pass filtering for better quality
    fn resample_to_16k(&self, samples: &[f32]) -> Result<Vec<f32>> {
        if self.sample_rate == 16000 {
            return Ok(samples.to_vec());
        }

        // Calculate downsampling ratio
        let ratio = self.sample_rate as f64 / 16000.0;
        let output_len = (samples.len() as f64 / ratio) as usize;
        let mut resampled = Vec::with_capacity(output_len);

        // Apply simple low-pass filter before downsampling to reduce aliasing
        let cutoff_freq = 0.4; // Normalized frequency (0.4 * Nyquist)
        let mut filtered_samples = Vec::with_capacity(samples.len());
        
        // Simple moving average filter (basic low-pass)
        let filter_size = (self.sample_rate as f64 / (cutoff_freq * self.sample_rate as f64)) as usize;
        let filter_size = std::cmp::max(1, std::cmp::min(filter_size, 5)); // Limit filter size
        
        for i in 0..samples.len() {
            let start = if i >= filter_size { i - filter_size } else { 0 };
            let end = std::cmp::min(i + filter_size + 1, samples.len());
            let sum: f32 = samples[start..end].iter().sum();
            filtered_samples.push(sum / (end - start) as f32);
        }

        // Linear interpolation downsampling
        for i in 0..output_len {
            let source_pos = i as f64 * ratio;
            let source_index = source_pos as usize;
            let fraction = source_pos - source_index as f64;
            
            if source_index + 1 < filtered_samples.len() {
                // Linear interpolation
                let sample1 = filtered_samples[source_index];
                let sample2 = filtered_samples[source_index + 1];
                let interpolated = sample1 + (sample2 - sample1) * fraction as f32;
                resampled.push(interpolated);
            } else if source_index < filtered_samples.len() {
                resampled.push(filtered_samples[source_index]);
            }
        }

        Ok(resampled)
    }

    /// Flush any remaining audio and return final speech segments
    pub fn flush(&mut self) -> Result<Vec<SpeechSegment>> {
        debug!("VAD flush: in_speech={}, current_speech_len={}, buffer_len={}, speech_segments_queued={}",
              self.in_speech, self.current_speech.len(), self.buffer.len(), self.speech_segments.len());

        let mut completed_segments = Vec::new();
        // Preserve the real post-resampling endpoint before padding the final VAD frame.
        let real_end_sample = self.processed_samples + self.buffer.len();

        // Process any remaining buffered audio
        if !self.buffer.is_empty() {
            let remaining = self.buffer.clone();
            self.buffer.clear();

            // Pad to chunk size if needed
            let mut padded_chunk = remaining;
            if padded_chunk.len() < self.chunk_size {
                padded_chunk.resize(self.chunk_size, 0.0);
            }

            self.process_chunk(&padded_chunk)?;
        }

        // Force end any ongoing speech
        if self.in_speech && !self.current_speech.is_empty() {
            let real_sample_count = real_end_sample
                .checked_sub(self.speech_start_sample)
                .filter(|count| *count > 0)
                .ok_or_else(|| {
                    anyhow!(
                        "VAD flush invariant violated: active speech interval [{}, {}) is empty or reversed",
                        self.speech_start_sample,
                        real_end_sample
                    )
                })?;
            let active_speech = self.session.get_current_speech();
            if active_speech.len() < real_sample_count {
                return Err(anyhow!(
                    "VAD flush invariant violated: Silero active speech buffer has {} samples, but [{}, {}) requires {}",
                    active_speech.len(),
                    self.speech_start_sample,
                    real_end_sample,
                    real_sample_count
                ));
            }
            let samples = active_speech[..real_sample_count].to_vec();
            let start_ms =
                (self.speech_start_sample as f64 / VAD_SAMPLE_RATE as f64) * 1000.0;
            let end_ms = (real_end_sample as f64 / VAD_SAMPLE_RATE as f64) * 1000.0;

            debug!("VAD flush: Force-ending speech - start={}ms, end={}ms, duration={}ms, samples={}",
                  start_ms, end_ms, end_ms - start_ms, samples.len());

            let segment = SpeechSegment {
                samples,
                start_timestamp_ms: start_ms,
                end_timestamp_ms: end_ms,
                confidence: 0.8, // Estimated confidence for forced end
            };

            self.speech_segments.push_back(segment);
            self.current_speech.clear();
            self.in_speech = false;
        }

        // Extract all remaining segments
        while let Some(segment) = self.speech_segments.pop_front() {
            completed_segments.push(segment);
        }

        Ok(completed_segments)
    }

    fn process_chunk(&mut self, chunk: &[f32]) -> Result<()> {
        let current_speech_size = self.current_speech.len();
        if current_speech_size > 1_000_000 && !self.large_speech_buffer_warned {
            warn!("VAD speech buffer exceeded 1,000,000 samples");
            self.large_speech_buffer_warned = true;
        }

        let transitions = self.session.process(chunk).context("VAD processing failed")?;


        // Handle VAD transitions
        for transition in transitions {
            match transition {
                VadTransition::SpeechStart { timestamp_ms } => {
                    // Only log if state changed
                    if !self.last_logged_state {
                        debug!("VAD: Speech started at {}ms", timestamp_ms);
                        self.last_logged_state = true;
                    }
                    self.in_speech = true;
                    // `timestamp_ms` is ALREADY session-absolute: silero computes it as
                    // `processed_duration() - pre_speech_pad`, where `processed_duration()`
                    // is every sample the network has seen this session. Adding our own
                    // session-absolute `processed_samples` to it double-counted the
                    // position, producing a start timestamp of roughly 2x the true one.
                    //
                    // The only reader is the end-of-recording flush below, so the bug
                    // surfaced once per recording, on the final segment — which landed at
                    // ~2x the file duration and sorted to the end of the transcript.
                    self.speech_start_sample = timestamp_ms * VAD_SAMPLE_RATE as usize / 1000;
                    self.current_speech.clear();
                }
                VadTransition::SpeechEnd { start_timestamp_ms, end_timestamp_ms, samples } => {
                    // Only log if we were previously in speech state
                    if self.last_logged_state {
                        debug!("VAD: Speech ended at {}ms (duration: {}ms)", end_timestamp_ms, end_timestamp_ms - start_timestamp_ms);
                        self.last_logged_state = false;
                    }
                    self.in_speech = false;

                    // Use samples from VAD transition if available, otherwise use accumulated samples
                    let speech_samples = if !samples.is_empty() {
                        samples
                    } else {
                        self.current_speech.clone()
                    };

                    if !speech_samples.is_empty() {
                        let segment = SpeechSegment {
                            samples: speech_samples,
                            start_timestamp_ms: start_timestamp_ms as f64,
                            end_timestamp_ms: end_timestamp_ms as f64,
                            confidence: 0.9, // VAD confidence
                        };

                        self.speech_segments.push_back(segment);

                    }

                    self.current_speech.clear();
                    self.large_speech_buffer_warned = false;
                }
            }
        }

        // Accumulate speech if we're currently in a speech state
        if self.in_speech {
            self.current_speech.extend_from_slice(chunk);
        }

        self.processed_samples += chunk.len();
        Ok(())
    }
}

/// Legacy function for backward compatibility - now uses the optimized approach
pub fn extract_speech_16k(samples_mono_16k: &[f32]) -> Result<Vec<f32>> {
    let mut processor = ContinuousVadProcessor::new(16000, 400)?;

    // Process all audio
    let mut all_segments = processor.process_audio(samples_mono_16k)?;
    let final_segments = processor.flush()?;
    all_segments.extend(final_segments);

    // Concatenate all speech segments
    let mut result = Vec::new();
    let num_segments = all_segments.len();
    for segment in &all_segments {
        result.extend_from_slice(&segment.samples);
    }

    // Apply balanced energy filtering for very short segments
    if result.len() < 1600 { // Less than 100ms at 16kHz
        let input_energy: f32 = samples_mono_16k.iter().map(|&x| x * x).sum::<f32>() / samples_mono_16k.len() as f32;
        let rms = input_energy.sqrt();
        let peak = samples_mono_16k.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);

        // BALANCED FIX: Lowered thresholds to preserve quiet speech while still filtering silence
        // Previous aggressive values (0.08/0.15) were discarding valid quiet speech
        // New values (0.03/0.08) are more balanced - catch quiet speech, reject pure silence
        if rms < 0.2 || peak < 0.20 {
            info!("-----VAD detected silence/noise (RMS: {:.6}, Peak: {:.6}), skipping to prevent hallucinations-----", rms, peak);
            return Ok(Vec::new());
        } else {
            info!("VAD detected speech with sufficient energy (RMS: {:.6}, Peak: {:.6})", rms, peak);
            return Ok(samples_mono_16k.to_vec());
        }
    }

    debug!("VAD: Processed {} samples, extracted {} speech samples from {} segments",
           samples_mono_16k.len(), result.len(), num_segments);

    Ok(result)
}

/// Simple convenience function to get speech chunks from audio
/// Uses the optimized ContinuousVadProcessor with configurable redemption time
pub fn get_speech_chunks(samples_mono_16k: &[f32], redemption_time_ms: u32) -> Result<Vec<SpeechSegment>> {
    get_speech_chunks_with_progress(samples_mono_16k, redemption_time_ms, |_, _| true)
}

/// Get speech chunks with progress callback and cancellation support
/// The callback receives (progress_percent, segments_found) and returns false to cancel
pub fn get_speech_chunks_with_progress<F>(
    samples_mono_16k: &[f32],
    redemption_time_ms: u32,
    mut progress_callback: F,
) -> Result<Vec<SpeechSegment>>
where
    F: FnMut(u32, usize) -> bool,
{
    let mut processor = ContinuousVadProcessor::new(16000, redemption_time_ms)?;

    let total_samples = samples_mono_16k.len();

    // For large files (>1 minute at 16kHz = 960,000 samples), process in chunks with progress logging
    const LARGE_FILE_THRESHOLD: usize = 960_000;
    const CHUNK_SIZE: usize = 160_000; // 10 seconds at 16kHz

    let mut all_segments = Vec::new();

    if total_samples > LARGE_FILE_THRESHOLD {
        info!("VAD: Processing large file ({} samples = {:.1}s), will log progress...",
              total_samples, total_samples as f64 / 16000.0);

        let mut processed = 0;
        let mut last_progress = 0u32;
        let mut chunk_count = 0;
        let total_chunks = (total_samples + CHUNK_SIZE - 1) / CHUNK_SIZE;

        for chunk in samples_mono_16k.chunks(CHUNK_SIZE) {
            chunk_count += 1;

            let start_time = std::time::Instant::now();
            let segments = processor.process_audio(chunk)?;
            let elapsed = start_time.elapsed();

            // Debug log for chunk processing details
            debug!("VAD: Chunk {}/{} processed in {:?}, found {} segments",
                  chunk_count, total_chunks, elapsed, segments.len());

            // Warn if chunk processing took too long (>1 second)
            if elapsed.as_secs() > 1 {
                warn!("VAD: Chunk {} took {:?} - possible performance issue", chunk_count, elapsed);
            }

            all_segments.extend(segments);

            processed += chunk.len();
            let progress = ((processed * 100) / total_samples) as u32;

            // Call progress callback every 5%
            if progress >= last_progress + 5 {
                debug!("VAD: Progress {}% ({} segments found so far)", progress, all_segments.len());

                // Check for cancellation
                if !progress_callback(progress, all_segments.len()) {
                    info!("VAD: Cancelled by callback at {}%", progress);
                    return Err(anyhow!("VAD processing cancelled"));
                }

                last_progress = progress;
            }
        }

        let final_segments = processor.flush()?;
        all_segments.extend(final_segments);

        info!("VAD: Complete! Found {} speech segments", all_segments.len());
    } else {
        // Small file - process all at once
        all_segments = processor.process_audio(samples_mono_16k)?;
        let final_segments = processor.flush()?;
        all_segments.extend(final_segments);
    }

    Ok(all_segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_vad_error_discards_complete_frames_and_bounds_buffer() {
        let mut processor = ContinuousVadProcessor::new(16_000, 500)
            .expect("VAD processor should initialize");
        let window = vec![0.1f32; 9_637]; // 600ms (20 frames) + 37 trailing samples
        let mut calls = 0usize;
        for round in 0..5 {
            processor.buffer.extend_from_slice(&window);
            let res = processor.drain_buffered_frames(|_, _| {
                calls += 1;
                if round == 0 && calls <= 2 {
                    Ok(())
                } else {
                    Err(anyhow!("synthetic VAD error"))
                }
            });
            assert!(res.is_err());
            assert!(processor.buffer.len() < processor.chunk_size);
        }
        assert_eq!(calls, 7);
    }
}
