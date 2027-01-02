use anyhow::{anyhow, Context, Result};
use silero_rs::{VadConfig, VadSession, VadTransition};
use log::{debug, info, warn};
use std::collections::VecDeque;
use std::time::Duration;

/// Silero VAD only operates at 16kHz; input is resampled to this rate, and every
/// sample count and timestamp inside this module is expressed in it.
const VAD_SAMPLE_RATE: u32 = 16000;

/// Live `VadSession::process` frame size: 30 ms at 16 kHz (480 samples).
const VAD_FRAME_SAMPLES: usize = (VAD_SAMPLE_RATE as usize * 30) / 1000;

/// First delay after repeated VAD session failures. The first failed session is
/// replaced at once so a transient failure keeps the following frames. Later
/// failures back off up to the cap, so a persistent failure does not rebuild
/// the ONNX session on every audio window.
const VAD_RETRY_BACKOFF_BASE_SAMPLES: usize = VAD_SAMPLE_RATE as usize; // 1 s
const VAD_RETRY_BACKOFF_MAX_SAMPLES: usize = VAD_SAMPLE_RATE as usize * 30; // 30 s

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

/// VAD speech segments and active speech duration from a single Silero pass.
pub(crate) struct SpeechAnalysis {
    pub segments: Vec<SpeechSegment>,
    pub speech_seconds: f64,
}

/// Analyze 16 kHz audio with Silero VAD to get speech segments and total active
/// speech duration in one pass.
pub(crate) fn analyze_speech(
    samples_16k: &[f32],
    redemption_time_ms: u32,
) -> Result<SpeechAnalysis> {
    analyze_speech_with_progress(samples_16k, redemption_time_ms, |_, _| true)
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
    progress: impl FnMut(u32, usize) -> bool,
) -> Result<Vec<SpeechSegment>> {
    Ok(analyze_speech_with_progress(samples_16k, redemption_time_ms, progress)?.segments)
}

/// Check if batch speech detection should call the progress/cancel callback.
/// Calls at every percent change, at the end, and at least every 100 frames
/// (3.2 s at 16 kHz) so long files stay responsive to cancellation.
fn should_report_progress(index: usize, count: usize, pct: u32, last_pct: u32) -> bool {
    index % 100 == 0 || pct != last_pct || index + 1 == count
}

fn analyze_speech_with_progress(
    samples_16k: &[f32],
    redemption_time_ms: u32,
    mut progress: impl FnMut(u32, usize) -> bool,
) -> Result<SpeechAnalysis> {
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
    let mut active_speech_samples = 0usize;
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
            active_speech_samples += chunk.len();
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
        // The callback is also the cancel check. One percent of a long file is
        // many seconds of audio, so also call it every 100 frames (3.2 s).
        let pct = ((index + 1) * 100 / count) as u32;
        if should_report_progress(index, count, pct, last_pct) {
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
    Ok(SpeechAnalysis {
        segments,
        speech_seconds: active_speech_samples as f64 / VAD_SAMPLE_RATE as f64,
    })
}

/// Processes audio in 30ms chunks but returns complete speech segments
pub struct ContinuousVadProcessor {
    session: VadSession,
    config: VadConfig,
    /// Samples processed before `session` started. Silero counts from zero in
    /// each session.
    session_start_sample: usize,
    /// `session` failed and could not be replaced yet.
    session_failed: bool,
    /// Consecutive failed sessions since the last successful frame. Spaces out
    /// session replacement attempts while inference keeps failing.
    failed_sessions: u32,
    /// `processed_samples` at which the failed session may be replaced again.
    retry_not_before_sample: usize,
    #[cfg(test)]
    replacement_attempts: usize,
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
        let vad_chunk_size = VAD_FRAME_SAMPLES;

        info!("VAD processor created: input={}Hz, vad={}Hz, chunk_size={} samples",
              input_sample_rate, VAD_SAMPLE_RATE, vad_chunk_size);

        Ok(Self {
            session,
            config,
            session_start_sample: 0,
            session_failed: false,
            failed_sessions: 0,
            retry_not_before_sample: 0,
            #[cfg(test)]
            replacement_attempts: 0,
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

    /// Make the session fail, and every replacement of it.
    #[cfg(test)]
    pub(super) fn fail_session_for_test(&mut self) {
        // Silero rejects this rate.
        self.config.sample_rate = 44_100;
        self.session_failed = true;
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

    /// Run `on_frame` for each complete frame in the buffer. A failed frame does
    /// not stop the frames after it. After an error, the completed segments stay
    /// queued for `take_completed_segments`.
    fn drain_buffered_frames(
        &mut self,
        mut on_frame: impl FnMut(&mut Self, &[f32]) -> Result<()>,
    ) -> Result<Vec<SpeechSegment>> {
        // Advance with a read cursor and compact once after the loop (O(N) instead of O(N^2) drain).
        let mut offset = 0;
        let mut first_error = None;
        let mut replacement_tried = false;
        while offset + self.chunk_size <= self.buffer.len() {
            let mut frame = [0.0f32; VAD_FRAME_SAMPLES];
            frame.copy_from_slice(&self.buffer[offset..offset + self.chunk_size]);
            offset += self.chunk_size;

            // A new session loads the model again, so try to replace it at most
            // once for each call and only when its retry delay has passed.
            // Without a session, only advance the clock.
            if self.session_failed {
                if !replacement_tried
                    && self.processed_samples >= self.retry_not_before_sample
                {
                    replacement_tried = true;
                    if let Err(err) = self.replace_session() {
                        first_error.get_or_insert(err);
                    }
                }
                if self.session_failed {
                    if !replacement_tried {
                        first_error.get_or_insert_with(|| {
                            anyhow!("VAD session failed; waiting before retry")
                        });
                    }
                    self.processed_samples += frame.len();
                    continue;
                }
            }
            if let Err(err) = on_frame(self, &frame) {
                self.abandon_session(frame.len());
                first_error.get_or_insert(err);
            }
        }
        if offset > 0 {
            let remaining = self.buffer.len() - offset;
            self.buffer.copy_within(offset.., 0);
            self.buffer.truncate(remaining);
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(self.take_completed_segments()),
        }
    }

    /// Segments that are complete but not yet returned. Call this after an error.
    pub(crate) fn take_completed_segments(&mut self) -> Vec<SpeechSegment> {
        self.speech_segments.drain(..).collect()
    }

    /// Keep the open speech and the clock after a failed frame. Silero keeps the
    /// audio of a failed frame and tries it again on each later call, so the
    /// session must not be used again.
    fn abandon_session(&mut self, frame_len: usize) {
        if self.in_speech {
            let samples = self.processed_samples.saturating_sub(self.speech_start_sample);
            let active_speech = self.session.get_current_speech();
            let samples = active_speech[..samples.min(active_speech.len())].to_vec();
            self.push_forced_segment(samples, self.processed_samples);
        }
        self.last_logged_state = false;
        self.large_speech_buffer_warned = false;
        self.processed_samples += frame_len;
        self.session_failed = true;
        self.note_session_failure(true);
    }

    /// Count a failed session and schedule the next replacement. Only the first
    /// failure retries at once; later failures wait with exponential backoff.
    fn note_session_failure(&mut self, immediate_retry_allowed: bool) {
        self.failed_sessions = self.failed_sessions.saturating_add(1);
        if immediate_retry_allowed && self.failed_sessions == 1 {
            self.retry_not_before_sample = self.processed_samples;
            return;
        }
        // failed_sessions == 1 with immediate_retry_allowed returned above,
        // so the first delayed retry (failed_sessions == 2) uses shift 0 (1 s).
        let shift = self.failed_sessions.saturating_sub(2).min(5);
        let delay = (VAD_RETRY_BACKOFF_BASE_SAMPLES << shift)
            .min(VAD_RETRY_BACKOFF_MAX_SAMPLES);
        self.retry_not_before_sample = self.processed_samples.saturating_add(delay);
    }

    fn replace_session(&mut self) -> Result<()> {
        #[cfg(test)]
        {
            self.replacement_attempts += 1;
        }
        match VadSession::new(self.config) {
            Ok(session) => {
                self.session = session;
                self.session_start_sample = self.processed_samples;
                self.session_failed = false;
                Ok(())
            }
            Err(e) => {
                self.note_session_failure(false);
                Err(anyhow!("Could not replace the failed VAD session: {e:?}"))
            }
        }
    }

    /// End the open speech before Silero reports its end.
    fn push_forced_segment(&mut self, samples: Vec<f32>, end_sample: usize) {
        if !samples.is_empty() {
            let per_ms = VAD_SAMPLE_RATE as f64 / 1000.0;
            self.speech_segments.push_back(SpeechSegment {
                samples,
                start_timestamp_ms: self.speech_start_sample as f64 / per_ms,
                end_timestamp_ms: end_sample as f64 / per_ms,
                confidence: 0.8, // Estimated confidence for forced end
            });
        }
        self.current_speech.clear();
        self.in_speech = false;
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

            if self.session_failed {
                self.replace_session()?;
            }
            if let Err(error) = self.process_chunk(&padded_chunk) {
                self.abandon_session(padded_chunk.len());
                return Err(error);
            }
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
            debug!("VAD flush: Force-ending speech at sample {}, samples={}",
                  real_end_sample, samples.len());
            self.push_forced_segment(samples, real_end_sample);
        }

        Ok(self.take_completed_segments())
    }

    fn process_chunk(&mut self, chunk: &[f32]) -> Result<()> {
        let current_speech_size = self.current_speech.len();
        if current_speech_size > 1_000_000 && !self.large_speech_buffer_warned {
            warn!("VAD speech buffer exceeded 1,000,000 samples");
            self.large_speech_buffer_warned = true;
        }

        let transitions = self.session.process(chunk).context("VAD processing failed")?;
        self.failed_sessions = 0;
        self.retry_not_before_sample = 0;
        let session_start_ms = self.session_start_sample * 1000 / VAD_SAMPLE_RATE as usize;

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
                    // `timestamp_ms` counts from the start of the Silero session.
                    // It is ALREADY session-absolute: silero computes it as
                    // `processed_duration() - pre_speech_pad`, where `processed_duration()`
                    // is every sample the network has seen this session. Adding our own
                    // session-absolute `processed_samples` to it double-counted the
                    // position, producing a start timestamp of roughly 2x the true one.
                    //
                    // The only reader is the end-of-recording flush below, so the bug
                    // surfaced once per recording, on the final segment — which landed at
                    // ~2x the file duration and sorted to the end of the transcript.
                    self.speech_start_sample =
                        (session_start_ms + timestamp_ms) * VAD_SAMPLE_RATE as usize / 1000;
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
                            start_timestamp_ms: (session_start_ms + start_timestamp_ms) as f64,
                            end_timestamp_ms: (session_start_ms + end_timestamp_ms) as f64,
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

    /// Generate synthetic speech-like audio with alternating speech/silence
    fn generate_test_audio_with_speech(duration_seconds: f32, sample_rate: u32) -> Vec<f32> {
        let total_samples = (duration_seconds * sample_rate as f32) as usize;
        let mut samples = vec![0.0f32; total_samples];

        // Create speech-like patterns: bursts of sine waves with varying amplitude
        // Speech every 10 seconds for 5 seconds
        let speech_interval = 10.0; // seconds between speech starts
        let speech_duration = 5.0;  // seconds of speech

        for i in 0..total_samples {
            let time = i as f32 / sample_rate as f32;
            let cycle_time = time % speech_interval;

            // Speech occurs in the first `speech_duration` seconds of each cycle
            if cycle_time < speech_duration {
                // Generate speech-like signal: multiple frequencies with amplitude modulation
                let freq1 = 200.0 + (time * 50.0).sin() * 100.0; // Varying fundamental
                let freq2 = freq1 * 2.0; // Harmonic
                let freq3 = freq1 * 3.0; // Another harmonic

                let amplitude = 0.3 + 0.1 * (time * 5.0).sin(); // Amplitude modulation
                samples[i] = amplitude * (
                    0.5 * (2.0 * std::f32::consts::PI * freq1 * time).sin() +
                    0.3 * (2.0 * std::f32::consts::PI * freq2 * time).sin() +
                    0.2 * (2.0 * std::f32::consts::PI * freq3 * time).sin()
                );
            }
            // else: silence (already 0.0)
        }

        samples
    }

    #[test]
    fn test_vad_chunked_vs_single_processing() {
        // Generate 60 seconds of audio with speech patterns at 16kHz
        let audio = generate_test_audio_with_speech(60.0, 16000);
        println!("Generated {} samples ({:.1}s)", audio.len(), audio.len() as f32 / 16000.0);

        // Process all at once (like small files)
        let segments_single = get_speech_chunks(&audio, 2000).expect("Single processing failed");
        println!("Single processing found {} segments", segments_single.len());

        // Process in chunks (like large files)
        let segments_chunked = get_speech_chunks_with_progress(&audio, 2000, |progress, segments| {
            println!("Chunked progress: {}%, {} segments", progress, segments);
            true // Don't cancel
        }).expect("Chunked processing failed");
        println!("Chunked processing found {} segments", segments_chunked.len());

        // Both should find the same number of segments (approximately)
        // Allow some variance due to chunk boundary effects
        let diff = (segments_single.len() as i32 - segments_chunked.len() as i32).abs();
        assert!(diff <= 1,
            "Chunked and single processing found different segment counts: {} vs {} (diff: {})",
            segments_single.len(), segments_chunked.len(), diff);
    }

    #[test]
    fn test_vad_large_file_progress() {
        // Generate 120 seconds (2 minutes) of audio - triggers large file threshold
        let audio = generate_test_audio_with_speech(120.0, 16000);
        let total_samples = audio.len();
        println!("Generated {} samples ({:.1}s)", total_samples, total_samples as f32 / 16000.0);

        // This should trigger the large file path (>960,000 samples)
        assert!(total_samples > 960_000, "Audio should be large enough to trigger chunked processing");

        let mut progress_updates = Vec::new();
        let segments = get_speech_chunks_with_progress(&audio, 2000, |progress, segments| {
            progress_updates.push((progress, segments));
            true // Don't cancel
        }).expect("Processing failed");

        println!("Found {} segments with {} progress updates", segments.len(), progress_updates.len());

        // The synthetic signal is not real speech, so Silero may merge it into
        // one long segment. This test is specifically for the large-file path:
        // it must still emit speech and report monotonic progress through 100%.
        assert!(!segments.is_empty(), "Expected at least one speech segment");
        assert!(
            segments.iter().all(|segment| !segment.samples.is_empty()
                && segment.end_timestamp_ms > segment.start_timestamp_ms),
            "Expected all speech segments to contain audio with positive duration"
        );

        // Should have received progress updates
        assert!(!progress_updates.is_empty(), "Expected progress updates for large file");
        assert_eq!(
            progress_updates.last().map(|(progress, _)| *progress),
            Some(100),
            "Expected progress to reach 100%"
        );
        assert!(
            progress_updates
                .windows(2)
                .all(|pair| pair[0].0 < pair[1].0),
            "Expected progress updates to increase monotonically: {:?}",
            progress_updates
        );
    }

    #[test]
    fn test_vad_cancellation() {
        let audio = generate_test_audio_with_speech(120.0, 16000);

        // Cancel at 50%
        let result = get_speech_chunks_with_progress(&audio, 2000, |progress, _| {
            progress < 50 // Cancel when reaching 50%
        });

        // Should return error due to cancellation
        assert!(result.is_err(), "Expected cancellation error");
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("cancelled"), "Error should mention cancellation: {}", err_msg);
    }

    #[test]
    fn test_vad_continuous_processor_state_across_chunks() {
        // Test that VAD state is correctly maintained across chunk boundaries
        let mut processor = ContinuousVadProcessor::new(16000, 2000).expect("Failed to create processor");

        // Generate audio with a speech segment that spans a chunk boundary
        let chunk_size = 160_000; // 10 seconds
        let audio = generate_test_audio_with_speech(30.0, 16000); // 30 seconds

        // Process in 10-second chunks
        let mut all_segments = Vec::new();
        for (i, chunk) in audio.chunks(chunk_size).enumerate() {
            let segments = processor.process_audio(chunk).expect("Processing failed");
            println!("Chunk {}: processed {} samples, found {} segments", i, chunk.len(), segments.len());
            all_segments.extend(segments);
        }

        // Flush remaining
        let final_segments = processor.flush().expect("Flush failed");
        all_segments.extend(final_segments);

        println!("Total segments found: {}", all_segments.len());

        // Should find speech segments
        assert!(all_segments.len() >= 1, "Expected at least 1 speech segment");
    }

    #[test]
    fn test_vad_400ms_vs_2000ms_segmentation() {
        // Demonstrates why 2000ms redemption is needed for batch processing:
        // 400ms creates excessive fragmentation, 2000ms bridges natural pauses.
        //
        // Audio pattern: 60s with 5s speech / 5s silence cycles
        // Natural pauses within speech (sentence gaps) are 500ms-1.5s
        let audio = generate_test_audio_with_speech(60.0, 16000);

        let segments_400 = get_speech_chunks(&audio, 400).expect("400ms processing failed");
        let segments_2000 = get_speech_chunks(&audio, 2000).expect("2000ms processing failed");

        println!(
            "400ms redemption: {} segments, 2000ms redemption: {} segments",
            segments_400.len(),
            segments_2000.len()
        );

        // 2000ms should produce fewer or equal segments (bridges more pauses)
        assert!(
            segments_2000.len() <= segments_400.len(),
            "2000ms redemption ({} segments) should not produce more segments than 400ms ({} segments)",
            segments_2000.len(),
            segments_400.len()
        );

        // Verify segments have reasonable durations with 2000ms
        for (i, seg) in segments_2000.iter().enumerate() {
            let duration_ms = seg.end_timestamp_ms - seg.start_timestamp_ms;
            println!("2000ms segment {}: {:.0}ms duration", i, duration_ms);
            // Each segment should be at least 250ms (min_speech_time)
            assert!(duration_ms >= 200.0, "Segment {} too short: {:.0}ms", i, duration_ms);
        }
    }
    /// Leading silence, then speech that runs to the end of the buffer.
    ///
    /// This is the shape that matters for the flush path: an utterance that begins
    /// late in a long session and is still in progress when recording stops.
    fn generate_late_speech_audio(
        silence_seconds: f32,
        speech_seconds: f32,
        sample_rate: u32,
    ) -> Vec<f32> {
        let silence_samples = (silence_seconds * sample_rate as f32) as usize;
        let speech = generate_test_audio_with_speech(speech_seconds, sample_rate);

        let mut samples = vec![0.0f32; silence_samples];
        samples.extend_from_slice(&speech);
        samples
    }

    /// `speech_start_sample` records where the current utterance began, so it can
    /// never point past the number of samples the VAD has actually seen.
    ///
    /// It used to, because it was computed as `processed_samples + timestamp_ms` where
    /// silero's `timestamp_ms` is ALREADY session-absolute
    /// (`processed_duration() - pre_speech_pad`), which doubled the position. The only
    /// reader is the force-end branch in `flush()`, so in production the corruption
    /// escaped as one phantom segment per recording, timestamped past the end of the
    /// audio. The error grows with how late the utterance starts, which is why it took
    /// a long recording to surface.
    #[test]
    fn test_speech_start_sample_never_exceeds_processed_samples() {
        // 20s of silence, then 3s of speech still running when the buffer ends.
        let audio = generate_late_speech_audio(20.0, 3.0, 16000);

        let mut processor =
            ContinuousVadProcessor::new(16000, 2000).expect("Failed to create processor");
        processor
            .process_audio(&audio)
            .expect("process_audio failed");

        assert!(
            processor.in_speech,
            "expected to still be mid-speech at the end of the buffer; the invariant \
             below would not be exercised otherwise"
        );

        assert!(
            processor.speech_start_sample <= processor.processed_samples,
            "speech_start_sample ({}) is past processed_samples ({}) - \
             session-absolute timestamp double-count regression. \
             In seconds: start={:.2}s vs processed={:.2}s",
            processor.speech_start_sample,
            processor.processed_samples,
            processor.speech_start_sample as f64 / VAD_SAMPLE_RATE as f64,
            processor.processed_samples as f64 / VAD_SAMPLE_RATE as f64,
        );
    }

    /// A forced segment's timestamps and samples must describe the same real audio interval.
    #[test]
    fn test_flush_segment_timestamps_stay_within_audio_duration() {
        let audio = generate_late_speech_audio(20.0, 3.0, 16000);
        let audio_duration_ms = (audio.len() as f64 / VAD_SAMPLE_RATE as f64) * 1000.0;

        assert_eq!(audio.len(), 368_000);
        assert_eq!(
            audio.len() % 480,
            320,
            "fixture must require 160 samples of terminal VAD padding"
        );

        let mut processor =
            ContinuousVadProcessor::new(16000, 2000).expect("Failed to create processor");

        let segments = processor
            .process_audio(&audio)
            .expect("process_audio failed");
        assert!(
            segments.is_empty(),
            "process_audio completed a segment, so flush() would not exercise force-end"
        );
        assert!(
            processor.in_speech,
            "expected to still be mid-speech before flush()"
        );

        let flushed = processor.flush().expect("flush failed");
        assert_eq!(
            flushed.len(),
            1,
            "force-end must emit exactly one segment"
        );

        let segment = &flushed[0];
        let start_sample = ((segment.start_timestamp_ms / 1000.0)
            * VAD_SAMPLE_RATE as f64)
            .round() as usize;

        assert!(
            segment.start_timestamp_ms <= audio_duration_ms,
            "segment starts at {:.0}ms, beyond the {:.0}ms of audio supplied",
            segment.start_timestamp_ms,
            audio_duration_ms
        );
        assert_eq!(
            segment.end_timestamp_ms, 23_000.0,
            "forced segment must end at the real audio endpoint"
        );
        assert!(
            segment.end_timestamp_ms <= audio_duration_ms,
            "segment ends at {:.0}ms, beyond the {:.0}ms of audio supplied",
            segment.end_timestamp_ms,
            audio_duration_ms
        );
        assert!(
            segment.end_timestamp_ms >= segment.start_timestamp_ms,
            "segment ends before it starts: {:.0}ms -> {:.0}ms",
            segment.start_timestamp_ms,
            segment.end_timestamp_ms
        );
        assert_eq!(
            segment.samples.as_slice(),
            &audio[start_sample..],
            "forced payload must contain the exact real audio interval named by its timestamps"
        );
        assert_eq!(segment.samples.len(), audio.len() - start_sample);

        let timestamp_sample_count = (((segment.end_timestamp_ms
            - segment.start_timestamp_ms)
            / 1000.0)
            * VAD_SAMPLE_RATE as f64)
            .round() as usize;
        assert_eq!(
            timestamp_sample_count,
            segment.samples.len(),
            "timestamp duration and payload length must describe the same sample interval"
        );

        let payload_end_ms = segment.start_timestamp_ms
            + (segment.samples.len() as f64 / VAD_SAMPLE_RATE as f64) * 1000.0;
        assert!(
            (payload_end_ms - segment.end_timestamp_ms).abs() < 0.001,
            "payload ends at {payload_end_ms:.3}ms, timestamp ends at {:.3}ms",
            segment.end_timestamp_ms
        );

        assert!(
            processor.flush().expect("second flush failed").is_empty(),
            "flush() must not emit the same forced segment twice"
        );
    }

    const FRAME: usize = 480;

    #[test]
    fn a_failed_frame_keeps_the_other_frames_and_completed_speech() {
        let mut processor = ContinuousVadProcessor::new(16_000, 500).unwrap();
        processor.buffer = vec![0.0; 20 * FRAME + 37];
        let mut calls = 0;
        let result = processor.drain_buffered_frames(|this, frame| {
            calls += 1;
            if calls == 2 {
                return Err(anyhow!("synthetic VAD error"));
            }
            if calls == 1 {
                this.speech_segments.push_back(SpeechSegment {
                    samples: vec![0.25; FRAME],
                    start_timestamp_ms: 0.0,
                    end_timestamp_ms: 30.0,
                    confidence: 0.9,
                });
            }
            this.process_chunk(frame)
        });

        assert!(result.is_err());
        assert_eq!(calls, 20);
        assert_eq!(processor.processed_samples, 20 * FRAME);
        assert_eq!(processor.buffer.len(), 37);
        assert_eq!(processor.take_completed_segments().len(), 1);
    }

    #[test]
    fn repeated_vad_errors_do_not_collect_audio_in_silero() {
        let mut processor = ContinuousVadProcessor::new(16_000, 500).unwrap();
        for round in 1..=20 {
            processor.buffer.extend_from_slice(&[0.0; 20 * FRAME]);
            // Silero keeps the audio and then fails.
            let result = processor.drain_buffered_frames(|this, frame| {
                this.session.process(frame)?;
                Err(anyhow!("synthetic VAD error"))
            });
            assert!(result.is_err());
            assert!(processor.buffer.is_empty());
            assert!(processor.session.session_audio_samples() <= FRAME);
            assert_eq!(processor.processed_samples, round * 20 * FRAME);
        }
    }

    #[test]
    fn a_failed_session_replacement_backs_off_and_is_reported() {
        let mut processor = ContinuousVadProcessor::new(16_000, 500).unwrap();
        // Silero rejects this rate, so no new session can start.
        processor.config.sample_rate = 44_100;
        processor.buffer = vec![0.0; 20 * FRAME];
        let result =
            processor.drain_buffered_frames(|_, _| Err(anyhow!("synthetic VAD error")));
        assert!(result.is_err());
        assert_eq!(processor.replacement_attempts, 1);

        // The next window (320 ms) is inside the 1 s backoff: the clock still
        // advances and the error is reported, but the session is not rebuilt again.
        assert!(processor.process_audio(&[0.0; 10 * FRAME]).is_err());
        assert_eq!(processor.replacement_attempts, 1);
        assert_eq!(processor.processed_samples, 30 * FRAME);
        assert!(processor.buffer.is_empty());

        // Stop still reports the flush failure and tries once more.
        processor.buffer = vec![0.0; 100];
        assert!(processor.flush().is_err());
        assert_eq!(processor.replacement_attempts, 2);
    }

    #[test]
    fn persistent_inference_failure_backs_off_session_replacement() {
        let mut processor = ContinuousVadProcessor::new(16_000, 500).unwrap();
        const WINDOWS: usize = 16; // 9.6 s of 600 ms audio windows.
        const FRAMES_PER_WINDOW: usize = 20;
        for _ in 0..WINDOWS {
            processor
                .buffer
                .extend_from_slice(&[0.0; FRAMES_PER_WINDOW * FRAME]);
            let result = processor.drain_buffered_frames(|_, _| {
                Err(anyhow!("synthetic VAD inference failure"))
            });
            assert!(result.is_err());
        }
        assert_eq!(
            processor.processed_samples,
            WINDOWS * FRAMES_PER_WINDOW * FRAME
        );
        assert!(
            (2..=4).contains(&processor.replacement_attempts),
            "rebuilt the VAD session {} times in {WINDOWS} windows",
            processor.replacement_attempts
        );
    }

    #[test]
    fn a_transient_inference_failure_recovers_on_the_next_window() {
        let mut processor = ContinuousVadProcessor::new(16_000, 500).unwrap();
        processor.buffer.resize(FRAME, 0.0);
        let result = processor.drain_buffered_frames(|_, _| {
            Err(anyhow!("synthetic VAD inference failure"))
        });
        assert!(result.is_err());
        assert_eq!(processor.replacement_attempts, 0);

        let audio = generate_test_audio_with_speech(3.0, 16000);
        let mut segments = processor.process_audio(&audio).unwrap();
        segments.extend(processor.flush().unwrap());
        assert_eq!(processor.replacement_attempts, 1);
        assert!(!segments.is_empty());
        assert_eq!(processor.processed_samples, FRAME + audio.len());
    }

    #[test]
    fn speech_timestamps_follow_the_recording_clock_after_an_error() {
        let audio = generate_late_speech_audio(20.0, 3.0, 16000);
        let mut processor = ContinuousVadProcessor::new(16_000, 2000).unwrap();
        processor.buffer = audio[..200 * FRAME].to_vec();
        let mut calls = 0;
        let result = processor.drain_buffered_frames(|this, frame| {
            calls += 1;
            if calls == 100 {
                return Err(anyhow!("synthetic VAD error"));
            }
            this.process_chunk(frame)
        });
        assert!(result.is_err());

        let mut segments = processor.process_audio(&audio[200 * FRAME..]).unwrap();
        segments.extend(processor.flush().unwrap());

        assert_eq!(segments.len(), 1);
        // The samples must be the audio that the timestamps name, in the
        // recording and not in the new Silero session.
        let start = (segments[0].start_timestamp_ms * 16.0) as usize;
        assert!(start >= 19 * 16_000, "start was sample {start}");
        assert_eq!(segments[0].end_timestamp_ms, 23_000.0);
        assert_eq!(segments[0].samples, audio[start..]);
    }

    #[test]
    fn a_vad_error_during_speech_keeps_the_speech_before_it() {
        let audio = generate_test_audio_with_speech(3.0, 16000);
        let mut processor = ContinuousVadProcessor::new(16_000, 2000).unwrap();
        assert!(processor.process_audio(&audio).unwrap().is_empty());
        let start_ms = processor.open_speech_start_ms().expect("speech is open");
        let processed = processor.processed_samples;

        processor.buffer.resize(FRAME, 0.0);
        let result =
            processor.drain_buffered_frames(|_, _| Err(anyhow!("synthetic VAD error")));
        assert!(result.is_err());

        let segments = processor.take_completed_segments();
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].start_timestamp_ms, start_ms);
        assert_eq!(segments[0].end_timestamp_ms, processed as f64 / 16.0);
        let start = (start_ms * 16.0) as usize;
        assert_eq!(segments[0].samples, audio[start..processed]);
    }

    #[test]
    fn note_session_failure_backs_off_from_one_second_to_thirty_seconds() {
        let mut processor = ContinuousVadProcessor::new(16_000, 500).unwrap();
        let expected_seconds = [0, 1, 2, 4, 8, 16, 30, 30];
        let mut actual_seconds = Vec::with_capacity(expected_seconds.len());
        for _ in 0..expected_seconds.len() {
            processor.note_session_failure(true);
            actual_seconds.push(
                (processor.retry_not_before_sample - processor.processed_samples)
                    / VAD_SAMPLE_RATE as usize,
            );
        }
        assert_eq!(actual_seconds, expected_seconds);
    }

    #[test]
    fn batch_detection_checks_for_cancel_at_least_every_100_frames() {
        const COUNT: usize = 12_500;
        let mut last_pct = u32::MAX;
        let mut last_check = 0usize;
        let mut max_interval = 0usize;
        for index in 0..COUNT {
            let pct = ((index + 1) * 100 / COUNT) as u32;
            if should_report_progress(index, COUNT, pct, last_pct) {
                last_pct = pct;
                max_interval = max_interval.max(index - last_check);
                last_check = index;
            }
        }
        assert_eq!(last_check, COUNT - 1);
        assert!(
            max_interval <= 100,
            "cancel check interval reached {max_interval} frames"
        );
    }
}
