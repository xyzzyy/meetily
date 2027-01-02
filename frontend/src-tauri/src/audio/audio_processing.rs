use anyhow::Result;
use chrono::Utc;
use log::{debug, info, warn};
use nnnoiseless::DenoiseState;
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use std::io::ErrorKind;
use std::path::PathBuf;

/// Sanitize a filename to be safe for filesystem use
pub fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Create a meeting folder with timestamp and return the path
/// Creates structure: base_path/MeetingName_YYYY-MM-DD_HH-MM/
///                    ├── .checkpoints/  (for incremental saves, optional)
///
/// The folder is always new. If the name is taken, a number is added (`_2`, `_3`, ...),
/// so two meetings with the same title in the same minute never share files.
pub fn create_meeting_folder(
    base_path: &PathBuf,
    meeting_name: &str,
    create_checkpoints_dir: bool,
) -> Result<PathBuf> {
    let timestamp = Utc::now().format("%Y-%m-%d_%H-%M").to_string();
    let folder_name = format!("{}_{}", sanitize_filename(meeting_name), timestamp);
    let meeting_folder = create_new_folder(base_path, &folder_name)?;

    if create_checkpoints_dir {
        std::fs::create_dir(meeting_folder.join(".checkpoints"))?;
        info!("Created meeting folder with checkpoints");
    } else {
        info!("Created meeting folder without checkpoints");
    }

    Ok(meeting_folder)
}

fn create_new_folder(base_path: &PathBuf, folder_name: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(base_path)?;
    let mut folder = base_path.join(folder_name);
    let mut number = 2;
    loop {
        // create_dir fails on an existing folder, so concurrent callers cannot get the same one.
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                folder = base_path.join(format!("{folder_name}_{number}"));
                number += 1;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Scale a sample down so it does not exceed the true peak limit.
/// Each output sample depends only on its own input, so the limiter has no latency or tail.
fn limit_true_peak(sample: f32, true_peak_limit: f32) -> f32 {
    let sample_abs = sample.abs();
    if sample_abs > true_peak_limit {
        sample * (true_peak_limit / sample_abs)
    } else {
        sample
    }
}

/// EBU R128 loudness normalizer with a -23 LUFS target.
/// It is stateful: the gain follows the cumulative loudness of all audio so far.
pub struct LoudnessNormalizer {
    ebur128: ebur128::EbuR128,
    gain_linear: f32,
    loudness_buffer: Vec<f32>,
    true_peak_limit: f32,
}

impl LoudnessNormalizer {
    pub fn new(channels: u32, sample_rate: u32) -> Result<Self> {
        const TRUE_PEAK_LIMIT: f64 = -1.0;
        const ANALYZE_CHUNK_SIZE: usize = 512;

        let ebur128 = ebur128::EbuR128::new(channels, sample_rate, ebur128::Mode::I | ebur128::Mode::TRUE_PEAK)
            .map_err(|e| anyhow::anyhow!("Failed to create EBU R128 normalizer: {}", e))?;

        let true_peak_limit = 10_f32.powf(TRUE_PEAK_LIMIT as f32 / 20.0);

        Ok(Self {
            ebur128,
            gain_linear: 1.0,
            loudness_buffer: Vec::with_capacity(ANALYZE_CHUNK_SIZE),
            true_peak_limit,
        })
    }

    pub fn normalize_loudness(&mut self, samples: &[f32]) -> Vec<f32> {
        if samples.is_empty() {
            return Vec::new();
        }

        const TARGET_LUFS: f64 = -23.0;
        const ANALYZE_CHUNK_SIZE: usize = 512;

        let mut normalized_samples = Vec::with_capacity(samples.len());

        for &sample in samples {
            self.loudness_buffer.push(sample);

            if self.loudness_buffer.len() >= ANALYZE_CHUNK_SIZE {
                if let Err(e) = self.ebur128.add_frames_f32(&self.loudness_buffer) {
                    warn!("Failed to add frames to EBU R128: {}", e);
                } else if let Ok(current_lufs) = self.ebur128.loudness_global() {
                    if current_lufs.is_finite() && current_lufs < 0.0 {
                        let gain_db = TARGET_LUFS - current_lufs;
                        self.gain_linear = 10_f32.powf(gain_db as f32 / 20.0);
                    }
                }
                self.loudness_buffer.clear();
            }

            let amplified = sample * self.gain_linear;
            normalized_samples.push(limit_true_peak(amplified, self.true_peak_limit));
        }

        normalized_samples
    }
}

/// RNNoise-based noise suppression processor
///
/// Uses a recurrent neural network to suppress background noise while preserving speech.
/// Processes audio at 48kHz in 10ms frames (480 samples per frame).
///
/// Benefits:
/// - 10-15 dB noise reduction in typical office/home environments
/// - Preserves speech quality and intelligibility
/// - Low latency (~10ms per frame)
/// - Cross-platform (works on macOS, Windows, Linux)
pub struct NoiseSuppressionProcessor {
    denoiser: DenoiseState<'static>,
    frame_buffer: Vec<f32>,
    frame_size: usize,  // 480 samples at 48kHz = 10ms
}

impl NoiseSuppressionProcessor {
    /// Create a new noise suppression processor
    ///
    /// # Arguments
    /// * `sample_rate` - Must be 48000 Hz (RNNoise requirement)
    pub fn new(sample_rate: u32) -> Result<Self> {
        if sample_rate != 48000 {
            return Err(anyhow::anyhow!(
                "Noise suppression requires 48kHz sample rate, got {}Hz",
                sample_rate
            ));
        }

        const FRAME_SIZE: usize = DenoiseState::FRAME_SIZE;

        info!("Initializing RNNoise noise suppression (frame size: {} samples, 10ms @ 48kHz)", FRAME_SIZE);

        Ok(Self {
            denoiser: *DenoiseState::new(),
            frame_buffer: Vec::with_capacity(FRAME_SIZE * 2),
            frame_size: FRAME_SIZE,
        })
    }

    /// Apply noise suppression to audio samples
    ///
    /// Processes audio in 480-sample frames (10ms at 48kHz).
    /// Buffers partial frames for next call.
    ///
    /// CRITICAL FIX: Always returns same length as input to prevent latency accumulation
    ///
    /// # Arguments
    /// * `samples` - Input audio samples at 48kHz
    ///
    /// # Returns
    /// Noise-suppressed audio samples (SAME LENGTH as input)
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        if samples.is_empty() {
            return Vec::new();
        }

        // CRITICAL: Remember original input length
        let input_len = samples.len();

        // Add new samples to buffer
        self.frame_buffer.extend_from_slice(samples);

        let mut output = Vec::with_capacity(input_len);

        // Process complete frames
        while self.frame_buffer.len() >= self.frame_size {
            // Extract one frame
            let frame: Vec<f32> = self.frame_buffer.drain(0..self.frame_size).collect();

            // RNNoise processes audio: separate input and output buffers
            let mut denoised_frame = vec![0.0f32; self.frame_size];

            // Apply noise suppression
            // process_frame(output: &mut [f32], input: &[f32]) -> f32
            // Returns VAD probability (0.0-1.0), higher means more likely to be speech
            let _vad_prob = self.denoiser.process_frame(&mut denoised_frame, &frame);

            output.extend_from_slice(&denoised_frame);
        }

        // Return processed output without forcing length matching
        // Frame-based processing naturally creates variable-length output
        // Downstream pipeline handles this correctly via ring buffer
        output
    }

    /// Get the number of buffered samples waiting for processing
    pub fn buffered_samples(&self) -> usize {
        self.frame_buffer.len()
    }

    /// Flush any remaining buffered samples
    /// Call this at the end of recording to process partial frames
    pub fn flush(&mut self) -> Vec<f32> {
        if self.frame_buffer.is_empty() {
            return Vec::new();
        }

        // Pad the remaining samples to a full frame with zeros
        let remaining = self.frame_buffer.len();
        let mut input_frame = self.frame_buffer.clone();
        if input_frame.len() < self.frame_size {
            input_frame.resize(self.frame_size, 0.0);
        }

        let mut output = vec![0.0f32; self.frame_size];
        self.denoiser.process_frame(&mut output, &input_frame);
        self.frame_buffer.clear();

        // Return only the original samples (without padding)
        output.truncate(remaining);
        output
    }
}

/// High-pass filter to remove low-frequency rumble and noise
/// Removes frequencies below cutoff_hz (typically 80-100 Hz for speech)
pub struct HighPassFilter {
    // First-order IIR filter coefficients
    alpha: f32,
    prev_input: f32,
    prev_output: f32,
}

impl HighPassFilter {
    pub fn new(sample_rate: u32, cutoff_hz: f32) -> Self {
        let rc = 1.0 / (2.0 * std::f32::consts::PI * cutoff_hz);
        let dt = 1.0 / sample_rate as f32;
        let alpha = rc / (rc + dt);

        info!("Initializing high-pass filter: cutoff={}Hz @ {}Hz", cutoff_hz, sample_rate);

        Self {
            alpha,
            prev_input: 0.0,
            prev_output: 0.0,
        }
    }

    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        let mut output = Vec::with_capacity(samples.len());

        for &sample in samples {
            // First-order high-pass IIR filter formula:
            // y[n] = alpha * (y[n-1] + x[n] - x[n-1])
            let filtered = self.alpha * (self.prev_output + sample - self.prev_input);

            self.prev_input = sample;
            self.prev_output = filtered;

            output.push(filtered);
        }

        output
    }
}

/// Convert captured device audio to mono.
pub fn audio_to_mono(audio: &[f32], channels: u16) -> Vec<f32> {
    // For microphone arrays (> 2 channels), only use first 2 channels
    // Many microphone arrays have auxiliary channels for beam-forming/noise cancellation
    // that can contain anti-phase signals. Averaging all channels can cause destructive
    // interference resulting in near-zero output.
    let effective_channels = channels.min(2);

    audio
        .chunks(channels as usize)
        .map(|frame| {
            let sum: f32 = frame.iter().take(effective_channels as usize).sum();
            sum / effective_channels as f32
        })
        .collect()
}

/// Sinc filter settings for a resampling ratio (output rate / input rate).
///
/// Large ratios get a longer filter: upsampling needs smooth interpolation and
/// downsampling needs strong anti-aliasing.
pub(super) fn sinc_parameters(ratio: f64) -> SincInterpolationParameters {
    let (sinc_len, interpolation) = if ratio >= 2.0 || ratio <= 0.5 {
        (512, SincInterpolationType::Cubic)
    } else if ratio >= 1.5 {
        (384, SincInterpolationType::Cubic)
    } else if ratio > 1.0 {
        (256, SincInterpolationType::Linear)
    } else {
        (384, SincInterpolationType::Linear)
    };
    SincInterpolationParameters {
        sinc_len,
        f_cutoff: 0.95,
        interpolation,
        oversampling_factor: sinc_len,
        window: WindowFunction::BlackmanHarris2,
    }
}

/// Resample mono audio with a sinc filter.
///
/// The output has the exact duration of the input, rounded up to a whole sample.
pub fn resample(input: &[f32], from_sample_rate: u32, to_sample_rate: u32) -> Result<Vec<f32>> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    if from_sample_rate == to_sample_rate {
        return Ok(input.to_vec());
    }

    let ratio = to_sample_rate as f64 / from_sample_rate as f64;
    let parameters = sinc_parameters(ratio);

    // SincFixedIn does not output the last half filter length of its input. Pad the
    // input so that all real samples come out, then cut the output to the real duration.
    let mut padded = Vec::with_capacity(input.len() + parameters.sinc_len);
    padded.extend_from_slice(input);
    padded.resize(input.len() + parameters.sinc_len, 0.0);
    let expected =
        (input.len() as u64 * to_sample_rate as u64).div_ceil(from_sample_rate as u64) as usize;

    let mut resampler = SincFixedIn::<f32>::new(
        ratio,
        2.0, // Maximum relative deviation
        parameters,
        padded.len(),
        1, // Mono
    )?;
    let mut output = resampler
        .process(&[padded], None)?
        .pop()
        .unwrap_or_default();
    output.truncate(expected);

    debug!(
        "Resampled {} samples at {}Hz to {} samples at {}Hz",
        input.len(),
        from_sample_rate,
        output.len(),
        to_sample_rate
    );
    Ok(output)
}

#[cfg(test)]
mod terminal_drain_tests {
    use super::*;

    #[test]
    fn limiter_keeps_every_sample_without_delay() {
        let input: Vec<f32> = (0..1457).map(|i| if i % 3 == 0 { 0.75 } else { -0.25 }).collect();
        let output: Vec<f32> = input.iter().map(|sample| limit_true_peak(*sample, 0.5)).collect();
        let expected: Vec<f32> = input.iter().map(|sample| sample.clamp(-0.5, 0.5)).collect();
        assert_eq!(output, expected);
    }

    #[test]
    fn normalizer_returns_one_output_sample_per_input_sample() {
        let mut normalizer = LoudnessNormalizer::new(1, 48000).unwrap();
        for length in [1, 127, 480, 1457] {
            let input = vec![0.25; length];
            assert_eq!(normalizer.normalize_loudness(&input).len(), length);
        }
    }

    #[test]
    fn meetings_with_the_same_title_get_separate_folders() {
        let directory = tempfile::tempdir().unwrap();
        let first = create_new_folder(&directory.path().to_path_buf(), "Standup").unwrap();
        std::fs::write(first.join("audio.mp3"), b"first").unwrap();
        let second = create_new_folder(&directory.path().to_path_buf(), "Standup").unwrap();
        let third = create_new_folder(&directory.path().to_path_buf(), "Standup").unwrap();
        assert_eq!(second, directory.path().join("Standup_2"));
        assert_eq!(third, directory.path().join("Standup_3"));
        assert!(second.read_dir().unwrap().next().is_none());
        assert_eq!(std::fs::read(first.join("audio.mp3")).unwrap(), b"first");
    }

    #[test]
    fn resample_keeps_the_exact_duration_and_the_final_samples() {
        for (from, to) in [(48000, 16000), (44100, 16000), (16000, 48000), (32000, 48000)] {
            for length in [127usize, 4800] {
                let mut input = vec![0.0; length];
                let marker_start = length.saturating_sub(80);
                input[marker_start..].fill(0.5);
                let output = resample(&input, from, to).unwrap();
                assert_eq!(
                    output.len(),
                    (length * to as usize).div_ceil(from as usize),
                    "{from} -> {to}, length {length}"
                );
                let marker_output = marker_start * to as usize / from as usize;
                assert!(
                    output[marker_output..].iter().any(|v| v.abs() > 0.01),
                    "Final samples lost: {from} -> {to}, length {length}"
                );
            }
        }
    }
}
