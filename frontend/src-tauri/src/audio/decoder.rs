// Audio file decoder for retranscription feature
// Uses FFmpeg for AAC and formats that need its demuxers. Other formats use
// Symphonia directly.

use anyhow::{anyhow, Result};
use log::{debug, error, info, warn};
use rayon::prelude::*;
use std::borrow::Cow;
use std::path::Path;
use std::process::{Command, Stdio};

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use super::audio_processing::{audio_to_mono, resample, resample_audio};
use super::ffmpeg::find_ffmpeg_path;

/// Use FFmpeg for AAC containers too, preserving packet timing and SBR audio.
const FFMPEG_ONLY_EXTENSIONS: &[&str] = &["mkv", "webm", "wma", "mp4", "m4a", "aac"];

/// Progress callback for long-running operations
/// Returns current progress (0-100) and a message
pub type ProgressCallback = Box<dyn Fn(u32, &str) + Send>;

/// Decoded audio data from a file
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    /// Raw audio samples (interleaved if stereo)
    pub samples: Vec<f32>,
    /// Sample rate of the decoded audio
    pub sample_rate: u32,
    /// Number of channels (1 = mono, 2 = stereo)
    pub channels: u16,
    /// Duration in seconds
    pub duration_seconds: f64,
}

impl DecodedAudio {
    /// Convert decoded audio to Whisper-compatible 16kHz mono f32 format.
    pub fn to_whisper_format(&self) -> Vec<f32> {
        self.to_whisper_format_with_progress(None)
    }

    /// Consume `DecodedAudio` and convert to 16kHz mono f32 without cloning mono buffers.
    pub fn into_whisper_format(self) -> Vec<f32> {
        self.into_whisper_format_with_progress(None)
    }

    pub fn into_whisper_format_with_progress(
        self,
        progress_callback: Option<ProgressCallback>,
    ) -> Vec<f32> {
        let mono_samples = if self.channels > 1 {
            info!(
                "Converting {} channels to mono ({} samples)",
                self.channels,
                self.samples.len()
            );
            audio_to_mono(&self.samples, self.channels)
        } else {
            self.samples
        };
        finish_whisper_format(mono_samples, self.sample_rate, progress_callback)
    }

    /// Convert decoded audio to Whisper format with optional progress callback
    pub fn to_whisper_format_with_progress(&self, progress_callback: Option<ProgressCallback>) -> Vec<f32> {
        let mono_samples = if self.channels > 1 {
            info!(
                "Converting {} channels to mono ({} samples)",
                self.channels,
                self.samples.len()
            );
            audio_to_mono(&self.samples, self.channels)
        } else {
            self.samples.clone()
        };
        finish_whisper_format(mono_samples, self.sample_rate, progress_callback)
    }
}

fn finish_whisper_format(
    mono_samples: Vec<f32>,
    sample_rate: u32,
    progress_callback: Option<ProgressCallback>,
) -> Vec<f32> {
    let mono_samples = normalize_audio_samples(mono_samples);

    const WHISPER_SAMPLE_RATE: u32 = 16000;
    if sample_rate != WHISPER_SAMPLE_RATE {
        const LARGE_FILE_THRESHOLD: usize = 14_400_000;

        let mut resampled = if mono_samples.len() > LARGE_FILE_THRESHOLD {
            info!(
                "Chunked resampling {} samples from {}Hz to {}Hz (large file mode)",
                mono_samples.len(),
                sample_rate,
                WHISPER_SAMPLE_RATE
            );
            chunked_resample_with_progress(&mono_samples, sample_rate, WHISPER_SAMPLE_RATE, progress_callback)
        } else {
            info!(
                "Resampling {} samples from {}Hz to {}Hz",
                mono_samples.len(),
                sample_rate,
                WHISPER_SAMPLE_RATE
            );
            resample_audio(&mono_samples, sample_rate, WHISPER_SAMPLE_RATE)
        };

        for s in &mut resampled {
            *s = s.clamp(-1.0, 1.0);
        }
        resampled
    } else {
        mono_samples
    }
}

/// Resample large audio files in fixed-size chunks through the sinc resampler.
///
/// Processes `input` in 60-second chunks using the high-quality sinc resampler
/// from [`resample_audio`], concatenating the results. This avoids the memory
/// spike of resampling the entire file at once while preserving anti-aliasing
/// quality that is critical for downstream VAD accuracy.
///
/// Chunked resampling with optional progress callback.
///
/// Resamples `input` in parallel 60-second chunks via [`rayon`], then merges
/// the results sequentially with a 100ms cross-fade to eliminate discontinuities
/// at chunk boundaries. Each chunk's [`resample`] call is independent and
/// CPU-bound, making this ideal for data parallelism.
///
/// Falls back to [`resample_audio`] (single-pass sinc) if any chunk fails.
fn chunked_resample_with_progress(
    input: &[f32],
    from_rate: u32,
    to_rate: u32,
    progress_callback: Option<ProgressCallback>,
) -> Vec<f32> {
    if input.is_empty() || from_rate == to_rate {
        return input.to_vec();
    }

    // 60 seconds of audio at the source sample rate per chunk
    let chunk_samples = from_rate as usize * 60;
    // 100ms overlap in the input domain to cross-fade between chunks
    let overlap_input = from_rate as usize / 10;
    let ratio = to_rate as f64 / from_rate as f64;
    let overlap_output = (overlap_input as f64 * ratio) as usize;
    let estimated_output = (input.len() as f64 * ratio) as usize + 1024;

    // Build overlapping chunk boundaries
    let mut chunk_ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    while start < input.len() {
        let end = (start + chunk_samples + overlap_input).min(input.len());
        chunk_ranges.push((start, end));
        start += chunk_samples;
    }

    let total_chunks = chunk_ranges.len();
    info!(
        "Parallel chunked sinc resampling: {} chunks of ~60s each with 100ms cross-fade ({} total samples)",
        total_chunks,
        input.len()
    );

    // Resample all chunks in parallel — each is independent and CPU-bound
    let resampled_chunks: Vec<Result<Vec<f32>>> = chunk_ranges
        .par_iter()
        .map(|&(chunk_start, chunk_end)| {
            let chunk = &input[chunk_start..chunk_end];
            resample(chunk, from_rate, to_rate)
        })
        .collect();

    // Merge sequentially with cross-fade (order-dependent, must be serial)
    let mut output = Vec::with_capacity(estimated_output);
    for (chunk_idx, result) in resampled_chunks.into_iter().enumerate() {
        match result {
            Ok(resampled) => {
                if chunk_idx == 0 {
                    output.extend_from_slice(&resampled);
                } else {
                    // Cross-fade the overlap region with the tail of the previous output
                    let fade_len = overlap_output.min(resampled.len()).min(output.len());
                    if fade_len > 0 {
                        let out_start = output.len() - fade_len;
                        for i in 0..fade_len {
                            let t = i as f32 / fade_len as f32;
                            output[out_start + i] =
                                output[out_start + i] * (1.0 - t) + resampled[i] * t;
                        }
                        if fade_len < resampled.len() {
                            output.extend_from_slice(&resampled[fade_len..]);
                        }
                    } else {
                        output.extend_from_slice(&resampled);
                    }
                }
            }
            Err(e) => {
                warn!(
                    "Resampling failed on chunk {}/{}: {}, falling back to single-pass sinc resampler",
                    chunk_idx + 1,
                    total_chunks,
                    e
                );
                return resample_audio(input, from_rate, to_rate);
            }
        }

        if let Some(callback) = &progress_callback {
            let progress_pct = ((chunk_idx + 1) as f64 / total_chunks as f64) * 100.0;
            if (chunk_idx + 1) % 10 == 0 || chunk_idx + 1 == total_chunks {
                info!(
                    "Resampling progress: {}/{} chunks ({:.0}%)",
                    chunk_idx + 1,
                    total_chunks,
                    progress_pct
                );
            }
            callback(
                progress_pct as u32,
                &format!("Resampling audio: {:.0}%", progress_pct),
            );
        }
    }

    info!(
        "Parallel chunked sinc resampling complete: {} -> {} samples",
        input.len(),
        output.len()
    );
    output
}

/// Normalize audio samples to the valid range (-1.0 to 1.0)
/// This handles audio files that may have samples slightly outside the expected range
fn normalize_audio_samples(mut samples: Vec<f32>) -> Vec<f32> {
    // First, find the maximum absolute value
    let max_abs = samples
        .iter()
        .filter(|s| s.is_finite())
        .map(|s| s.abs())
        .fold(0.0f32, |a, b| a.max(b));

    if max_abs > 1.0 {
        // Audio exceeds valid range - normalize by scaling
        info!(
            "Audio samples exceed valid range (max: {:.3}), normalizing...",
            max_abs
        );
        let scale = 1.0 / max_abs;
        for sample in &mut samples {
            *sample *= scale;
        }
    }

    // Also clamp any remaining edge cases (NaN, infinity, etc.)
    for sample in &mut samples {
        if !sample.is_finite() {
            *sample = 0.0;
        } else {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }

    samples
}

/// Check if a file extension requires ffmpeg pre-conversion
fn needs_ffmpeg_conversion(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| FFMPEG_ONLY_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
        .unwrap_or(false)
}

fn ffmpeg_cmd(ffmpeg_path: &Path) -> Command {
    let mut command = Command::new(ffmpeg_path);
    command.stdin(Stdio::null()).stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

fn convert_to_wav_with_ffmpeg(
    input_path: &Path,
    progress_callback: Option<&ProgressCallback>,
) -> Result<tempfile::TempPath> {
    let ext = input_path.extension().and_then(|e| e.to_str()).unwrap_or("this format");
    let ffmpeg_path = find_ffmpeg_path().ok_or_else(|| {
        anyhow!("FFmpeg not found. FFmpeg is required to decode .{ext} files. It will be downloaded automatically on next launch, or install it manually.")
    })?;

    let temp_path = tempfile::Builder::new()
        .prefix(".meetily_decode_")
        .suffix(".wav")
        .tempfile()
        .map_err(|e| anyhow!("Failed to create temporary WAV file: {}", e))?
        .into_temp_path();

    if let Some(cb) = progress_callback {
        cb(0, "Converting audio format with FFmpeg...");
    }

    let input_str = input_path.to_str().ok_or_else(|| anyhow!("Invalid input path (non-UTF8)"))?;
    let output_str = temp_path.to_str().ok_or_else(|| anyhow!("Invalid temp path (non-UTF8)"))?;

    let mut command = ffmpeg_cmd(&ffmpeg_path);
    command
        .args(["-copyts", "-i", input_str, "-vn", "-af", "aresample=async=1000:first_pts=0", "-acodec", "pcm_f32le", "-y", output_str])
        .stdout(Stdio::piped());

    let output = command.output().map_err(|e| anyhow!("Failed to run ffmpeg process: {}", e))?;
    if !output.status.success() {
        let stderr_text = String::from_utf8_lossy(&output.stderr);
        error!("FFmpeg conversion failed (exit code: {}): {}", output.status, stderr_text);
        return Err(anyhow!("FFmpeg conversion failed with exit code: {}. The file may be corrupted or in an unsupported format.", output.status));
    }

    let output_meta = std::fs::metadata(&temp_path).map_err(|e| anyhow!("FFmpeg output file not found: {}", e))?;
    if output_meta.len() == 0 {
        return Err(anyhow!("FFmpeg produced an empty output file. The input may contain no audio."));
    }
    if let Some(cb) = progress_callback {
        cb(100, "FFmpeg conversion complete");
    }
    Ok(temp_path)
}

/// Decode an audio file directly to 16 kHz mono f32 when FFmpeg is needed,
/// avoiding the temporary gigabyte WAV disk round-trip, Symphonia re-decode,
/// and Rust resampling.
pub fn decode_audio_to_16k_mono(
    path: &Path,
    progress_callback: Option<ProgressCallback>,
) -> Result<DecodedAudio> {
    if !needs_ffmpeg_conversion(path) {
        let decoded = decode_audio_file_with_progress(path, progress_callback)?;
        let duration_seconds = decoded.duration_seconds;
        let samples = decoded.into_whisper_format();
        return Ok(DecodedAudio { samples, sample_rate: 16000, channels: 1, duration_seconds });
    }

    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("this format");
    let ffmpeg_path = find_ffmpeg_path()
        .ok_or_else(|| anyhow!("FFmpeg not found. FFmpeg is required to decode .{ext} files."))?;

    if let Some(cb) = &progress_callback {
        cb(0, "Decoding audio with FFmpeg...");
    }

    let input_str = path.to_str().ok_or_else(|| anyhow!("Invalid input path (non-UTF8)"))?;
    let mut command = ffmpeg_cmd(&ffmpeg_path);
    command
        .args([
            "-hide_banner", "-loglevel", "error", "-copyts", "-i", input_str, "-vn",
            "-af", "aresample=async=1000:first_pts=0", "-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1",
        ])
        .stdout(Stdio::piped());

    let output = command.output().map_err(|e| anyhow!("Failed to run ffmpeg decode: {}", e))?;
    if !output.status.success() {
        return Err(anyhow!(
            "FFmpeg decode failed with exit code {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let raw = output.stdout;
    if raw.len() < 4 {
        return Err(anyhow!("FFmpeg produced empty audio output. The input may contain no audio."));
    }

    let samples = normalize_audio_samples(
        raw.chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
    );
    let duration_seconds = samples.len() as f64 / 16000.0;
    if let Some(cb) = &progress_callback {
        cb(100, "FFmpeg decode complete");
    }
    Ok(DecodedAudio { samples, sample_rate: 16000, channels: 1, duration_seconds })
}

pub fn probe_duration_with_ffmpeg(path: &Path) -> Option<f64> {
    let ffmpeg_path = find_ffmpeg_path()?;
    let mut command = ffmpeg_cmd(&ffmpeg_path);
    command.args(["-hide_banner", "-i"]).arg(path).stdout(Stdio::null());
    let output = command.output().ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let rest = &stderr[stderr.find("Duration: ")? + 10..];
    let mut parts = rest.split(',').next()?.trim().split(':');
    let total = parts.next()?.parse::<f64>().ok()? * 3600.0
        + parts.next()?.parse::<f64>().ok()? * 60.0
        + parts.next()?.parse::<f64>().ok()?;
    (total.is_finite() && total > 0.0).then_some(total)
}

/// Decode an audio file (MP4, M4A, WAV, etc.) to raw samples
pub fn decode_audio_file(path: &Path) -> Result<DecodedAudio> {
    decode_audio_file_with_progress(path, None)
}

/// Decode an audio file with optional progress callback
pub fn decode_audio_file_with_progress(
    path: &Path,
    progress_callback: Option<ProgressCallback>,
) -> Result<DecodedAudio> {
    info!("Decoding audio file: {}", path.display());

    // FFmpeg preserves AAC features and packet timing that the native path
    // cannot reproduce. Decode its temporary float WAV with Symphonia.
    // The _temp_wav_guard keeps the temp file alive until decoding completes,
    // then auto-deletes it when dropped (even on error/panic).
    let (_temp_wav_guard, decode_path): (Option<tempfile::TempPath>, Cow<'_, Path>) =
        if needs_ffmpeg_conversion(path) {
            info!(
                "Format requires ffmpeg pre-conversion: .{}",
                path.extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("unknown")
            );
            let temp_path = convert_to_wav_with_ffmpeg(path, progress_callback.as_ref())?;
            let wav_path = temp_path.to_path_buf();
            (Some(temp_path), Cow::Owned(wav_path))
        } else {
            (None, Cow::Borrowed(path))
        };

    // Open the file (use decode_path which may be the temp WAV)
    let file = std::fs::File::open(decode_path.as_ref())
        .map_err(|e| anyhow!("Failed to open audio file '{}': {}", decode_path.display(), e))?;

    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    // Set up format hint based on file extension
    let mut hint = Hint::new();
    if let Some(ext) = decode_path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    // Probe the file format
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("Failed to probe audio format: {}", e))?;

    let mut format = probed.format;

    // Find the first audio track
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("No audio track found in file"))?;

    let track_id = track.id;

    // Get audio parameters
    let mut sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| anyhow!("Unknown sample rate"))?;

    let mut channels = track
        .codec_params
        .channels
        .map(|c| c.count() as u16)
        .unwrap_or(1);

    debug!(
        "Audio track: {}Hz, {} channels (from metadata)",
        sample_rate, channels
    );

    // Create the decoder
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| anyhow!("Failed to create decoder: {}", e))?;

    // Calculate expected samples for pre-allocation and progress tracking
    let expected_duration = track.codec_params.n_frames
        .map(|frames| frames as f64 / sample_rate as f64);
    let expected_samples = expected_duration
        .map(|dur| (dur * sample_rate as f64 * channels as f64) as usize);

    // Pre-allocate to avoid repeated multi-hundred-MB reallocations on long recordings
    let mut all_samples: Vec<f32> = Vec::with_capacity(expected_samples.unwrap_or(0).min(128_000_000));
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    let mut last_progress = 0u32;

    loop {
        // Get the next packet
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(symphonia::core::errors::Error::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                // End of file
                break;
            }
            Err(e) => {
                warn!("Error reading packet: {}", e);
                break;
            }
        };

        // Skip packets from other tracks
        if packet.track_id() != track_id {
            continue;
        }

        // Decode the packet
        match decoder.decode(&packet) {
            Ok(decoded) => {
                // Initialize sample buffer if needed
                if sample_buf.is_none() {
                    let spec = *decoded.spec();
                    let duration = decoded.capacity() as u64;
                    // Detect actual channel count from decoded audio (metadata may be wrong/missing)
                    let actual_channels = spec.channels.count() as u16;
                    if actual_channels != channels {
                        info!(
                            "Channel count corrected: metadata={} actual={} (using actual)",
                            channels, actual_channels
                        );
                        channels = actual_channels;
                    }
                    // Detect actual sample rate from decoded audio. The container can
                    // declare a different rate than the decoder produces: HE-AAC (SBR)
                    // files declare e.g. 48000 Hz, but Symphonia has no SBR support and
                    // decodes the AAC-LC core at half that rate. Trusting the container
                    // rate makes the audio play at 2x speed and halves the duration.
                    let actual_rate = spec.rate;
                    if actual_rate != sample_rate {
                        info!(
                            "Sample rate corrected: metadata={} actual={} (using actual)",
                            sample_rate, actual_rate
                        );
                        sample_rate = actual_rate;
                    }
                    sample_buf = Some(SampleBuffer::<f32>::new(duration, spec));
                }

                // Copy samples to buffer
                if let Some(ref mut buf) = sample_buf {
                    buf.copy_interleaved_ref(decoded);
                    all_samples.extend_from_slice(buf.samples());
                }

                // Emit progress updates (every 10%)
                if let (Some(callback), Some(expected)) = (&progress_callback, expected_samples) {
                    let current_progress = ((all_samples.len() as f64 / expected as f64) * 100.0) as u32;
                    if current_progress >= last_progress + 10 && current_progress <= 100 {
                        last_progress = current_progress;
                        callback(current_progress, &format!("Decoding audio: {}%", current_progress));
                    }
                }
            }
            Err(e) => {
                warn!("Error decoding packet: {}", e);
                continue;
            }
        }
    }

    // Ensure we report 100% completion
    if let Some(callback) = &progress_callback {
        callback(100, "Decoding complete");
    }

    if all_samples.is_empty() {
        return Err(anyhow!("No audio samples decoded from file"));
    }

    let total_frames = all_samples.len() / channels as usize;
    let duration_seconds = total_frames as f64 / sample_rate as f64;

    info!(
        "Decoded {} samples ({:.2}s) at {}Hz, {} channels",
        all_samples.len(),
        duration_seconds,
        sample_rate,
        channels
    );

    Ok(DecodedAudio {
        samples: all_samples,
        sample_rate,
        channels,
        duration_seconds,
    })
}
