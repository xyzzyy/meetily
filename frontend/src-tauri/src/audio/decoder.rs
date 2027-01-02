// Audio file decoder for retranscription feature
// Uses FFmpeg for AAC and formats that need its demuxers. Other formats use
// Symphonia directly.

use anyhow::{anyhow, Result};
use log::{debug, error, info, warn};
use rayon::prelude::*;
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
    pub fn to_whisper_format(&self) -> Vec<f32> {
        self.to_whisper_format_with_progress(None)
    }

    pub fn to_whisper_format_with_progress(&self, progress: Option<ProgressCallback>) -> Vec<f32> {
        let mono = if self.channels > 1 {
            audio_to_mono(&self.samples, self.channels)
        } else {
            self.samples.clone()
        };
        finish_whisper_format(mono, self.sample_rate, progress)
    }

    pub fn into_whisper_format(self) -> Vec<f32> {
        self.into_whisper_format_with_progress(None)
    }

    pub fn into_whisper_format_with_progress(self, progress: Option<ProgressCallback>) -> Vec<f32> {
        let mono = if self.channels > 1 {
            audio_to_mono(&self.samples, self.channels)
        } else {
            self.samples
        };
        finish_whisper_format(mono, self.sample_rate, progress)
    }
}

fn finish_whisper_format(
    samples: Vec<f32>,
    sample_rate: u32,
    progress: Option<ProgressCallback>,
) -> Vec<f32> {
    const WHISPER_SAMPLE_RATE: u32 = 16000;
    const LARGE_FILE_THRESHOLD: usize = 14_400_000;
    let mono = normalize_audio_samples(samples);
    if sample_rate == WHISPER_SAMPLE_RATE {
        return mono;
    }

    let mut resampled = if mono.len() > LARGE_FILE_THRESHOLD {
        chunked_resample_with_progress(&mono, sample_rate, WHISPER_SAMPLE_RATE, progress)
    } else {
        resample_audio(&mono, sample_rate, WHISPER_SAMPLE_RATE)
    };
    for sample in &mut resampled {
        *sample = sample.clamp(-1.0, 1.0);
    }
    resampled
}

/// Resample 60-second chunks in parallel and cross-fade 100 ms at each boundary.
fn chunk_range(index: usize, chunk_samples: usize, overlap: usize, len: usize) -> (usize, usize) {
    let start = index * chunk_samples;
    (start, (start + chunk_samples + overlap).min(len))
}

fn chunked_resample_with_progress(
    input: &[f32],
    from_rate: u32,
    to_rate: u32,
    progress: Option<ProgressCallback>,
) -> Vec<f32> {
    // 60 seconds of audio at the source sample rate per chunk
    let chunk_samples = from_rate as usize * 60;
    // 100ms overlap in the input domain to cross-fade between chunks
    let overlap_input = from_rate as usize / 10;
    let ratio = to_rate as f64 / from_rate as f64;
    let overlap_output = (overlap_input as f64 * ratio) as usize;
    let estimated_output = (input.len() as f64 * ratio) as usize + 1024;

    let total_chunks = input.len().div_ceil(chunk_samples);
    let chunks: Vec<_> = (0..total_chunks)
        .into_par_iter()
        .map(|index| {
            let (start, end) = chunk_range(index, chunk_samples, overlap_input, input.len());
            resample(&input[start..end], from_rate, to_rate)
        })
        .collect();

    let mut output = Vec::with_capacity(estimated_output);
    for (index, result) in chunks.into_iter().enumerate() {
        let samples = match result {
            Ok(samples) => samples,
            Err(error) => {
                warn!("Resampling chunk {} failed: {error}. Retrying in one pass.", index + 1);
                return resample_audio(input, from_rate, to_rate);
            }
        };
        let fade_len = overlap_output.min(samples.len()).min(output.len());
        let start = output.len() - fade_len;
        for i in 0..fade_len {
            let t = i as f32 / fade_len as f32;
            output[start + i] = output[start + i] * (1.0 - t) + samples[i] * t;
        }
        output.extend_from_slice(&samples[fade_len..]);
        if let Some(callback) = &progress {
            let percent = (index + 1) as f64 / total_chunks as f64 * 100.0;
            callback(percent as u32, &format!("Resampling audio: {percent:.0}%"));
        }
    }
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

/// Decode speaker sample sources on the recording timeline without a temporary WAV.
pub(crate) fn speaker_samples(path: &Path) -> Result<Vec<f32>> {
    Ok(decode_audio_to_16k_mono(path, None)?.samples)
}

/// Read a piped WAV header up to the audio data and return the channel count.
fn read_wav_channels(input: &mut impl std::io::Read) -> std::io::Result<u16> {
    use std::io::{Error, ErrorKind, Read};
    let invalid = || Error::new(ErrorKind::InvalidData, "invalid WAV header");
    let mut riff = [0u8; 12];
    input.read_exact(&mut riff)?;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
        return Err(invalid());
    }
    let mut channels = 0;
    loop {
        let mut chunk = [0u8; 8];
        input.read_exact(&mut chunk)?;
        if &chunk[..4] == b"data" {
            return if channels > 0 { Ok(channels) } else { Err(invalid()) };
        }
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
        let mut body = Vec::new();
        // Chunks have an even length in the file.
        input.by_ref().take(size + size % 2).read_to_end(&mut body)?;
        if &chunk[..4] == b"fmt " && body.len() >= 4 {
            channels = u16::from_le_bytes([body[2], body[3]]);
        }
    }
}

/// Mix the WAV stream block by block with `audio_to_mono`, so that FFmpeg's
/// own downmix weights never replace the app's channel policy.
fn read_wav_as_mono(mut input: impl std::io::Read) -> std::io::Result<Vec<f32>> {
    let channels = read_wav_channels(&mut input)?;
    let frame = channels as usize * 4;
    let mut buffer = vec![0u8; frame * 4096];
    let mut block = Vec::with_capacity(channels as usize * 4096);
    let mut mono = Vec::new();
    let mut filled = 0;
    loop {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        let whole = filled - filled % frame;
        block.clear();
        block.extend(
            buffer[..whole]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        );
        if channels > 1 {
            mono.extend(audio_to_mono(&block, channels));
        } else {
            mono.extend_from_slice(&block);
        }
        buffer.copy_within(whole..filled, 0);
        filled -= whole;
    }
    if filled != 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(mono)
}

/// Count the frames of the WAV stream without keeping the samples.
fn count_wav_frames(mut input: impl std::io::Read) -> std::io::Result<u64> {
    let frame = read_wav_channels(&mut input)? as u64 * 4;
    let bytes = std::io::copy(&mut input, &mut std::io::sink())?;
    if bytes % frame != 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes / frame)
}

/// Check if a file extension requires ffmpeg pre-conversion
pub(crate) fn needs_ffmpeg_conversion(path: &Path) -> bool {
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

    if let Some(cb) = &progress_callback {
        cb(0, "Decoding audio with FFmpeg...");
    }

    let mono = read_ffmpeg_audio(path, |pipe| read_wav_as_mono(pipe))?;
    if mono.is_empty() {
        return Err(empty_ffmpeg_output());
    }

    let samples = normalize_audio_samples(mono);
    let duration_seconds = samples.len() as f64 / 16000.0;
    if let Some(cb) = &progress_callback {
        cb(100, "FFmpeg decode complete");
    }
    Ok(DecodedAudio { samples, sample_rate: 16000, channels: 1, duration_seconds })
}

/// The length of the decoded audio. Output is counted as it arrives, so memory
/// use does not grow with the length of the file.
pub(crate) fn decoded_duration(path: &Path) -> Result<f64> {
    decoded_duration_with_cancel(path, None)
}

/// The length of the decoded audio, stopping early if `cancelled` becomes true.
pub(crate) fn decoded_duration_with_cancel(
    path: &Path,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<f64> {
    if !needs_ffmpeg_conversion(path) {
        let (sample_rate, _, total_frames) =
            stream_symphonia_audio(path, cancelled, |_, _, _| Ok(()))?;
        return Ok(total_frames as f64 / sample_rate as f64);
    }
    let frames = read_ffmpeg_audio_with_cancel(path, cancelled, |pipe| count_wav_frames(pipe))?;
    if frames == 0 {
        return Err(empty_ffmpeg_output());
    }
    Ok(frames as f64 / 16000.0)
}

/// Decode a Symphonia-supported file packet by packet without buffering all
/// samples in memory. Calls `on_samples` with interleaved `f32` samples, the
/// actual decoded sample rate, and the actual channel count.
pub(crate) fn stream_symphonia_audio(
    path: &Path,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
    mut on_samples: impl FnMut(&[f32], u32, u16) -> Result<()>,
) -> Result<(u32, u16, u64)> {
    let file = std::fs::File::open(path)
        .map_err(|e| anyhow!("Failed to open audio file '{}': {}", path.display(), e))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("Failed to probe audio format: {}", e))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("No audio track found in file"))?;
    let track_id = track.id;

    let mut sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| anyhow!("Unknown sample rate"))?;
    let mut channels = track
        .codec_params
        .channels
        .map(|c| c.count() as u16)
        .unwrap_or(1);

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| anyhow!("Failed to create decoder: {}", e))?;

    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut total_frames: u64 = 0;

    loop {
        if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst)) {
            return Err(anyhow!("Trim cancelled. The saved recording was kept."));
        }
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(symphonia::core::errors::Error::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => {
                warn!("Error reading packet: {}", e);
                break;
            }
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                if sample_buf.is_none() {
                    let spec = *decoded.spec();
                    let duration = decoded.capacity() as u64;
                    let actual_channels = spec.channels.count() as u16;
                    if actual_channels != channels {
                        info!(
                            "Channel count corrected: metadata={} actual={} (using actual)",
                            channels, actual_channels
                        );
                        channels = actual_channels;
                    }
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
                if let Some(ref mut buf) = sample_buf {
                    buf.copy_interleaved_ref(decoded);
                    let samples = buf.samples();
                    let frames = (samples.len() / channels as usize) as u64;
                    on_samples(samples, sample_rate, channels)?;
                    total_frames += frames;
                }
            }
            Err(e) => {
                warn!("Error decoding packet: {}", e);
                continue;
            }
        }
    }

    if total_frames == 0 {
        return Err(anyhow!("No audio samples decoded from file"));
    }

    Ok((sample_rate, channels, total_frames))
}

fn empty_ffmpeg_output() -> anyhow::Error {
    anyhow!("FFmpeg produced empty audio output. The input may contain no audio.")
}

/// Wait for `child` to finish, killing it if `cancelled` becomes true or
/// `abort` returns true.
pub(crate) fn wait_cancellable(
    child: &mut std::process::Child,
    cancelled: &std::sync::atomic::AtomicBool,
    mut abort: impl FnMut() -> bool,
) -> Result<std::process::ExitStatus> {
    loop {
        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = child.kill();
            child.wait()?;
            return Err(anyhow!("Trim cancelled. The saved recording was kept."));
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if abort() {
            let _ = child.kill();
            return Ok(child.wait()?);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Run FFmpeg to a 16 kHz float WAV pipe and give the pipe to `read`.
fn read_ffmpeg_audio<T>(
    path: &Path,
    read: impl FnOnce(std::process::ChildStdout) -> std::io::Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    read_ffmpeg_audio_with_cancel(path, None, read)
}

/// Run FFmpeg to a 16 kHz float WAV pipe and give the pipe to `read`, killing
/// the child process if `cancelled` becomes true.
fn read_ffmpeg_audio_with_cancel<T>(
    path: &Path,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
    read: impl FnOnce(std::process::ChildStdout) -> std::io::Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("this format");
    let ffmpeg_path = find_ffmpeg_path()
        .ok_or_else(|| anyhow!("FFmpeg not found. FFmpeg is required to decode .{ext} files."))?;
    if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst)) {
        return Err(anyhow!("Trim cancelled. The saved recording was kept."));
    }

    let mut command = ffmpeg_cmd(&ffmpeg_path);
    command
        .args(["-hide_banner", "-loglevel", "error", "-copyts", "-i"])
        .arg(path)
        .args([
            "-vn", "-af", "aresample=async=1000:first_pts=0", "-ar", "16000",
            "-acodec", "pcm_f32le", "-f", "wav", "pipe:1",
        ])
        .stdout(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| anyhow!("Failed to run ffmpeg decode: {}", e))?;
    let pipe = child.stdout.take().expect("piped FFmpeg output");
    let mut errors = child.stderr.take().expect("piped FFmpeg errors");
    // Drain stderr at the same time, or a full pipe stops FFmpeg.
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = std::io::Read::read_to_end(&mut errors, &mut bytes);
        String::from_utf8_lossy(&bytes).trim().to_string()
    });

    let (output, status) = if let Some(cancelled) = cancelled {
        let read_failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_failed = std::sync::Arc::clone(&read_failed);
        let reader = std::thread::spawn(move || {
            let result = read(pipe);
            if result.is_err() {
                reader_failed.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            result
        });
        let status = match wait_cancellable(&mut child, cancelled, || {
            read_failed.load(std::sync::atomic::Ordering::SeqCst)
        }) {
            Ok(status) => status,
            Err(error) => {
                let _ = reader.join();
                let _ = errors.join();
                return Err(error);
            }
        };
        let output = reader
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("FFmpeg reader panicked")));
        (output, status)
    } else {
        let output = read(pipe);
        if output.is_err() {
            let _ = child.kill();
        }
        (output, child.wait()?)
    };
    let errors = errors.join().unwrap_or_default();
    let failure = match output {
        Ok(output) if status.success() => return Ok(output),
        Ok(_) => String::new(),
        Err(e) => format!(" Could not read the FFmpeg output: {e}."),
    };
    Err(anyhow!(
        "FFmpeg decode failed with {status}.{failure} The input may contain no audio. {errors}"
    ))
}

/// What the FFmpeg header says about a file, without a decode.
#[derive(Debug, Default)]
pub(crate) struct MediaHeader {
    duration: Option<f64>,
    start: f64,
    audio_streams: usize,
    other_streams: usize,
    estimated: bool,
}

impl MediaHeader {
    pub(crate) fn has_audio(&self) -> bool {
        self.audio_streams > 0
    }

    /// The header duration, only when it is also the length of the decoded
    /// audio. The header excludes a start delay that the decoder fills with
    /// silence, covers the longest stream (video can outlast audio), and is a
    /// guess when FFmpeg estimates it from the bit rate.
    pub(crate) fn audio_duration(&self) -> Option<f64> {
        (self.audio_streams == 1
            && self.other_streams == 0
            && self.start.abs() <= 0.05
            && !self.estimated)
            .then_some(self.duration)
            .flatten()
    }
}

fn parse_media_header(stderr: &str) -> Option<MediaHeader> {
    let mut header = MediaHeader::default();
    let mut opened = false;
    for line in stderr.lines() {
        let line = line.trim_start();
        if line.starts_with("Input #") {
            opened = true;
        } else if line.contains("Estimating duration from bitrate") {
            header.estimated = true;
        } else if let Some(rest) = line.strip_prefix("Duration: ") {
            let mut fields = rest.split(',').map(str::trim);
            header.duration = fields.next().and_then(|time| {
                let mut parts = time.split(':');
                let total = parts.next()?.parse::<f64>().ok()? * 3600.0
                    + parts.next()?.parse::<f64>().ok()? * 60.0
                    + parts.next()?.parse::<f64>().ok()?;
                (total.is_finite() && total > 0.0).then_some(total)
            });
            header.start = fields
                .find_map(|field| field.strip_prefix("start: "))
                .and_then(|start| start.parse().ok())
                .unwrap_or(0.0);
        } else if line.starts_with("Stream #") && !line.contains("(attached pic)") {
            if line.contains(": Audio: ") {
                header.audio_streams += 1;
            } else {
                header.other_streams += 1;
            }
        }
    }
    opened.then_some(header)
}

/// `None` when Symphonia decodes the format, or when FFmpeg is missing or cannot
/// open the file. The FFmpeg lookup can start a download, so only the formats
/// that FFmpeg decodes get that far.
pub(crate) fn probe_media_header(path: &Path) -> Option<MediaHeader> {
    if !needs_ffmpeg_conversion(path) {
        return None;
    }
    let ffmpeg_path = find_ffmpeg_path()?;
    let mut command = ffmpeg_cmd(&ffmpeg_path);
    command.args(["-hide_banner", "-i"]).arg(path).stdout(Stdio::null());
    let output = command.output().ok()?;
    parse_media_header(&String::from_utf8_lossy(&output.stderr))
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
    let temp_wav = needs_ffmpeg_conversion(path)
        .then(|| convert_to_wav_with_ffmpeg(path, progress_callback.as_ref()))
        .transpose()?;
    let decode_path = temp_wav.as_deref().unwrap_or(path);
    let file = std::fs::File::open(decode_path)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn run_ffmpeg(args: &[&str], output: &Path) {
        let status = Command::new(find_ffmpeg_path().expect("these tests need FFmpeg"))
            .args(["-v", "error"])
            .args(args)
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn level(samples: &[f32]) -> f32 {
        let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
        middle.iter().map(|s| s.abs()).sum::<f32>() / middle.len() as f32
    }

    /// The FFmpeg paths must mix like `audio_to_mono`: the mean of the first
    /// two channels, and mono unchanged.
    #[test]
    fn ffmpeg_decode_keeps_the_channel_mixing_policy() {
        let directory = tempfile::tempdir().unwrap();
        for (name, channels, expected) in [
            ("mono", "0.4", 0.4),
            ("stereo", "0.4|0.4", 0.4),
            ("one-side", "0.4|0", 0.2),
            ("surround-center-only", "0|0|0.4|0|0|0", 0.0),
            ("surround-opposing-center", "0.4|0.4|-0.4|0|0|0", 0.4),
        ] {
            let path = directory.path().join(format!("{name}.mkv"));
            let source = format!("aevalsrc={channels}:s=48000:d=1");
            run_ffmpeg(&["-f", "lavfi", "-i", &source, "-c:a", "pcm_f32le"], &path);
            let direct = decode_audio_to_16k_mono(&path, None).unwrap();
            assert_eq!(direct.samples.len(), 16000, "{name}");
            for samples in [
                direct.samples,
                speaker_samples(&path).unwrap(),
                decode_audio_file(&path).unwrap().to_whisper_format(),
            ] {
                assert!((level(&samples) - expected).abs() < 0.005, "{name}: {}", level(&samples));
            }
        }
    }

    /// A delayed audio stream: the header excludes the delay that both decoders
    /// fill with silence, and a video stream can outlast the audio.
    #[test]
    fn header_duration_is_used_only_when_it_matches_the_audio() {
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        let plain = path("plain.m4a");
        run_ffmpeg(&["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "aac"], &plain);
        let header = probe_media_header(&plain).unwrap();
        assert!((header.audio_duration().unwrap() - 1.0).abs() < 0.15);

        let delayed = path("delayed.m4a");
        let input = plain.to_str().unwrap();
        run_ffmpeg(&["-itsoffset", "0.5", "-i", input, "-c", "copy", "-copyts"], &delayed);
        let header = probe_media_header(&delayed).unwrap();
        assert!(header.has_audio());
        assert_eq!(header.audio_duration(), None);
        let decoded = decode_audio_to_16k_mono(&delayed, None).unwrap();
        assert!(decoded.duration_seconds > 1.4, "{}", decoded.duration_seconds);

        let adts = path("plain.aac");
        run_ffmpeg(&["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "aac"], &adts);
        assert_eq!(probe_media_header(&adts).unwrap().audio_duration(), None);

        let video = "color=size=32x32:duration=3:rate=5";
        let silent = path("silent.mp4");
        run_ffmpeg(&["-f", "lavfi", "-i", video], &silent);
        assert!(!probe_media_header(&silent).unwrap().has_audio());

        let long_video = path("long-video.mp4");
        run_ffmpeg(&["-f", "lavfi", "-i", video, "-i", input], &long_video);
        let header = probe_media_header(&long_video).unwrap();
        assert!(header.has_audio());
        assert_eq!(header.audio_duration(), None);
    }

    #[test]
    fn streamed_duration_equals_the_full_decode_and_keeps_decode_errors() {
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        let stereo = path("stereo.m4a");
        let source = "sine=duration=2:sample_rate=48000";
        run_ffmpeg(&["-f", "lavfi", "-i", source, "-ac", "2", "-c:a", "aac"], &stereo);
        let delayed = path("delayed.m4a");
        let input = stereo.to_str().unwrap();
        run_ffmpeg(&["-itsoffset", "0.5", "-i", input, "-c", "copy", "-copyts"], &delayed);
        let decoded = decode_audio_to_16k_mono(&delayed, None).unwrap();
        assert_eq!(decoded_duration(&delayed).unwrap(), decoded.duration_seconds);

        let corrupt = path("corrupt.mp4");
        std::fs::write(&corrupt, b"not a media file").unwrap();
        let error = decoded_duration(&corrupt).unwrap_err().to_string();
        assert!(error.contains("FFmpeg decode failed"), "{error}");
    }

    #[test]
    fn decoded_duration_cancels_for_ffmpeg_formats() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("tone.mkv");
        run_ffmpeg(&["-f", "lavfi", "-i", "sine=duration=10:sample_rate=16000"], &path);
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        let error = decoded_duration_with_cancel(&path, Some(&cancelled))
            .unwrap_err()
            .to_string();
        assert!(error.contains("Trim cancelled"), "{error}");
    }

    #[test]
    fn ffmpeg_decode_reports_the_output_read_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("tone.mkv");
        run_ffmpeg(&["-f", "lavfi", "-i", "sine=duration=1"], &path);
        let error = read_ffmpeg_audio(&path, |_| {
            Err::<(), _>(std::io::Error::other("synthetic partial frame"))
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("synthetic partial frame"), "{error}");
        assert!(error.contains("FFmpeg decode failed"), "{error}");
    }

    /// FFmpeg can open this WAV, so a header here would show that the probe ran.
    #[test]
    fn header_probe_skips_formats_that_symphonia_decodes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("tone.wav");
        run_ffmpeg(&["-f", "lavfi", "-i", "sine=duration=1"], &path);
        assert!(probe_media_header(&path).is_none());
    }

    /// Imported files can sit on read-only media, so conversion must not write
    /// anything next to the source. Checked directly by watching the source
    /// folder while the converted file exists, rather than by simulating
    /// read-only media with permissions, which privileged processes bypass.
    #[test]
    fn ffmpeg_conversion_writes_nothing_next_to_the_source() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("recording.mkv");
        let output = Command::new(find_ffmpeg_path().expect("ffmpeg is required for this test"))
            .args(["-loglevel", "error", "-f", "lavfi", "-i", "sine=duration=0.2", "-c:a", "pcm_s16le"])
            .arg(&source)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let original = std::fs::read(&source).unwrap();
        let listing = || {
            let mut names: Vec<_> = std::fs::read_dir(directory.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let before = listing();

        let converted = convert_to_wav_with_ffmpeg(&source, None).unwrap();
        let converted_path = converted.to_path_buf();
        assert_eq!(listing(), before, "nothing is written next to the source");
        let decoded = decode_audio_file(&converted_path).unwrap();
        assert!((decoded.duration_seconds - 0.2).abs() < 0.01);
        assert!(!decoded.samples.is_empty());
        assert_eq!(std::fs::read(&source).unwrap(), original);

        drop(converted);
        assert!(!converted_path.exists(), "temporary WAV must be removed after use");
        assert_eq!(listing(), before);
    }

    #[test]
    fn aac_decode_keeps_the_container_timeline() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("delayed.m4a");
        let output = Command::new(find_ffmpeg_path().expect("ffmpeg is required for this test"))
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
                "-af", "asetpts=PTS+0.5/TB", "-c:a", "aac"])
            .arg(&source).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let samples = speaker_samples(&source).unwrap();
        assert!(samples.len().abs_diff(24_000) < 960);
        assert!(samples[..6400].iter().all(|v| v.abs() < 0.001));
        assert!(samples[9600..14400].iter().any(|v| v.abs() > 0.01));
        let decoded = decode_audio_file(&source).unwrap();
        let rate = decoded.sample_rate as usize;
        assert!((decoded.duration_seconds - 1.5).abs() < 0.06,
            "the half-second lead must remain on the recording timeline: {}", decoded.duration_seconds);
        let rms = |samples: &[f32]| (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        assert!(rms(&decoded.samples[..rate * 4 / 10]) < 0.001, "the lead must be silent");
        assert!(rms(&decoded.samples[rate * 6 / 10..rate * 9 / 10]) > 0.01, "speech time must retain the signal");
    }

    #[test]
    fn test_decode_he_aac_preserves_full_bandwidth_and_duration() {
        // The native AAC decoder omits SBR and produces only the 24 kHz
        // core. Enhance must keep the full 48 kHz signal and its duration.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/he_aac_48k_5s.m4a");
        let decoded = decode_audio_file(&path).expect("failed to decode HE-AAC fixture");

        assert_eq!(
            decoded.sample_rate, 48000,
            "HE-AAC must retain its SBR bandwidth"
        );
        assert!(
            (decoded.duration_seconds - 5.16).abs() < 0.5,
            "duration must be ~5s (was reported as ~2.6s before the fix), got {:.2}s",
            decoded.duration_seconds
        );

        // The 16 kHz conversion must preserve the real duration as well.
        let whisper_samples = decoded.to_whisper_format();
        let duration_16k = whisper_samples.len() as f64 / 16000.0;
        assert!(
            (duration_16k - 5.16).abs() < 0.5,
            "whisper-format duration must be ~5s, got {:.2}s",
            duration_16k
        );
    }

    #[test]
    fn test_to_whisper_format_mono_16k() {
        // Already in correct format
        let audio = DecodedAudio {
            samples: vec![0.1, 0.2, 0.3],
            sample_rate: 16000,
            channels: 1,
            duration_seconds: 0.0001875,
        };

        let result = audio.to_whisper_format();
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn test_to_whisper_format_stereo_to_mono() {
        // Stereo input
        let audio = DecodedAudio {
            samples: vec![0.2, 0.4, 0.6, 0.8], // 2 stereo frames
            sample_rate: 16000,
            channels: 2,
            duration_seconds: 0.000125,
        };

        let result = audio.to_whisper_format();
        assert_eq!(result.len(), 2); // Should be mono now
        // Average of (0.2, 0.4) = 0.3 and (0.6, 0.8) = 0.7
        assert!((result[0] - 0.3).abs() < 0.001);
        assert!((result[1] - 0.7).abs() < 0.001);
    }

    #[test]
    fn test_to_whisper_format_resamples_48k_to_16k() {
        // 48kHz mono input - should be downsampled to 16kHz
        // Use a larger sample to ensure resampler works correctly
        // 48000 samples at 48kHz = 1 second → 16000 samples at 16kHz
        let audio = DecodedAudio {
            samples: vec![0.5; 4800], // 0.1 seconds at 48kHz
            sample_rate: 48000,
            channels: 1,
            duration_seconds: 4800.0 / 48000.0,
        };

        let result = audio.to_whisper_format();
        // Output length should be approximately input_len / 3 (16000/48000 ratio)
        // 4800 / 3 = 1600
        assert!(!result.is_empty(), "Result should not be empty");
        assert!(result.len() > 1000 && result.len() < 2000,
            "Expected ~1600 samples, got {}", result.len());
    }

    #[test]
    fn test_chunked_resample_same_rate() {
        let input = vec![0.1, 0.2, 0.3, 0.4, 0.5];
        let result = chunked_resample_with_progress(&input, 16000, 16000, None);
        assert_eq!(result.len(), input.len());
        for (i, &sample) in result.iter().enumerate() {
            assert!((sample - input[i]).abs() < 0.001);
        }
    }

    #[test]
    fn test_chunked_resample_empty_input() {
        let input: Vec<f32> = vec![];
        let result = chunked_resample_with_progress(&input, 48000, 16000, None);
        assert!(result.is_empty());
    }

    #[test]
    fn test_chunked_resample_downsamples_correctly() {
        // 48kHz to 16kHz = 3x downsampling with a 2-second signal
        let input: Vec<f32> = (0..96000).map(|i| i as f32 / 96000.0).collect();
        let result = chunked_resample_with_progress(&input, 48000, 16000, None);

        // Output should be approximately 1/3 the length
        let expected_len = 96000.0 * (16000.0 / 48000.0);
        assert!(
            (result.len() as f64 - expected_len).abs() < 200.0,
            "Expected ~{} samples, got {}",
            expected_len,
            result.len()
        );
    }

    #[test]
    fn test_chunked_resample_preserves_signal_range() {
        // 1 second of sine wave at 44100Hz
        let input: Vec<f32> = (0..44100)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 44100.0).sin())
            .collect();
        let result = chunked_resample_with_progress(&input, 44100, 16000, None);

        for sample in &result {
            assert!(
                *sample >= -1.1 && *sample <= 1.1,
                "Sample {} out of expected range",
                sample
            );
        }
    }

    #[test]
    fn chunk_ranges_match_the_previous_loop_at_chunk_boundaries() {
        let (chunk, overlap) = (60 * 48_000usize, 4_800usize);
        for len in [chunk - 1, chunk, chunk + 1, 2 * chunk - 1, 2 * chunk, 2 * chunk + 1, 1] {
            let mut old = Vec::new();
            let mut start = 0usize;
            while start < len {
                old.push((start, (start + chunk + overlap).min(len)));
                start += chunk;
            }
            let new: Vec<_> = (0..len.div_ceil(chunk))
                .map(|i| chunk_range(i, chunk, overlap, len))
                .collect();
            assert_eq!(old, new, "len={len}");
        }
    }

    #[test]
    fn test_chunked_resample_matches_single_pass() {
        // Verify chunked output is close to single-pass for small files
        let input: Vec<f32> = (0..48000)
            .map(|i| (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 48000.0).sin() * 0.5)
            .collect();

        let single_pass = resample_audio(&input, 48000, 16000);
        let chunked = chunked_resample_with_progress(&input, 48000, 16000, None);

        // Lengths should be very close
        let len_diff = (single_pass.len() as i64 - chunked.len() as i64).unsigned_abs();
        assert!(
            len_diff < 50,
            "Length mismatch: single_pass={}, chunked={}",
            single_pass.len(),
            chunked.len()
        );

        // Compare overlapping samples (allow some tolerance at chunk boundaries)
        let compare_len = single_pass.len().min(chunked.len());
        let mut max_diff = 0.0f32;
        for i in 0..compare_len {
            let diff = (single_pass[i] - chunked[i]).abs();
            max_diff = max_diff.max(diff);
        }
        // Chunk boundaries may introduce small discontinuities
        assert!(
            max_diff < 0.15,
            "Max sample difference too large: {}",
            max_diff
        );
    }

    #[test]
    fn test_decoded_audio_duration_calculation() {
        let audio = DecodedAudio {
            samples: vec![0.0; 48000], // 1 second at 48kHz mono
            sample_rate: 48000,
            channels: 1,
            duration_seconds: 1.0,
        };

        // Duration should be samples / sample_rate for mono
        let calculated_duration = audio.samples.len() as f64 / audio.sample_rate as f64;
        assert!((calculated_duration - audio.duration_seconds).abs() < 0.001);
    }

    #[test]
    fn test_decoded_audio_stereo_duration() {
        let audio = DecodedAudio {
            samples: vec![0.0; 96000], // 1 second at 48kHz stereo (2 channels)
            sample_rate: 48000,
            channels: 2,
            duration_seconds: 1.0,
        };

        // Duration should be samples / (sample_rate * channels) for stereo
        let frames = audio.samples.len() / audio.channels as usize;
        let calculated_duration = frames as f64 / audio.sample_rate as f64;
        assert!((calculated_duration - audio.duration_seconds).abs() < 0.001);
    }

    #[test]
    fn test_to_whisper_format_handles_large_file_threshold() {
        // Test that large files use chunked sinc resampling path
        // LARGE_FILE_THRESHOLD is 14_400_000 samples
        // We'll test with a smaller sample to verify the path selection logic works
        let audio = DecodedAudio {
            samples: vec![0.5; 1000], // Small file
            sample_rate: 48000,
            channels: 1,
            duration_seconds: 1000.0 / 48000.0,
        };

        let result = audio.to_whisper_format();
        // Should complete without error and produce valid output
        assert!(!result.is_empty());
        assert!(result.len() < 1000); // Downsampled
    }

    #[test]
    fn test_normalize_audio_samples_already_normalized() {
        let samples = vec![0.5, -0.5, 0.0, 0.9, -0.9];
        let result = normalize_audio_samples(samples.clone());
        // Should be unchanged (already in range)
        for (i, &s) in result.iter().enumerate() {
            assert!((s - samples[i]).abs() < 0.001);
        }
    }

    #[test]
    fn test_normalize_audio_samples_exceeds_range() {
        let samples = vec![0.5, -0.5, 2.0, -1.5]; // max_abs = 2.0
        let result = normalize_audio_samples(samples);
        // All samples should be scaled by 0.5 (1.0 / 2.0)
        assert!((result[0] - 0.25).abs() < 0.001);
        assert!((result[1] - -0.25).abs() < 0.001);
        assert!((result[2] - 1.0).abs() < 0.001);
        assert!((result[3] - -0.75).abs() < 0.001);
    }

    #[test]
    fn test_normalize_audio_samples_handles_nan() {
        let samples = vec![0.5, f32::NAN, 0.3];
        let result = normalize_audio_samples(samples);
        assert!((result[0] - 0.5).abs() < 0.001);
        assert_eq!(result[1], 0.0); // NaN replaced with 0
        assert!((result[2] - 0.3).abs() < 0.001);
    }

    #[test]
    fn test_normalize_audio_samples_handles_infinity() {
        let samples = vec![0.5, f32::INFINITY, -0.3];
        let result = normalize_audio_samples(samples);
        assert!((result[0] - 0.5).abs() < 0.001); // preserved
        assert_eq!(result[1], 0.0); // infinity → 0
        assert!((result[2] - (-0.3)).abs() < 0.001); // preserved
    }

    #[test]
    fn test_needs_ffmpeg_conversion() {
        assert!(needs_ffmpeg_conversion(Path::new("video.mkv")));
        assert!(needs_ffmpeg_conversion(Path::new("audio.webm")));
        assert!(needs_ffmpeg_conversion(Path::new("audio.wma")));
        // Case insensitive
        assert!(needs_ffmpeg_conversion(Path::new("meeting.MKV")));
        assert!(needs_ffmpeg_conversion(Path::new("audio.WMA")));
        assert!(needs_ffmpeg_conversion(Path::new("audio.WebM")));
        // Symphonia-native formats should NOT need ffmpeg
        assert!(needs_ffmpeg_conversion(Path::new("audio.mp4")));
        assert!(!needs_ffmpeg_conversion(Path::new("audio.wav")));
        assert!(!needs_ffmpeg_conversion(Path::new("audio.mp3")));
        assert!(!needs_ffmpeg_conversion(Path::new("audio.flac")));
        assert!(!needs_ffmpeg_conversion(Path::new("audio.ogg")));
        assert!(needs_ffmpeg_conversion(Path::new("audio.aac")));
        assert!(needs_ffmpeg_conversion(Path::new("audio.m4a")));
        // No extension
        assert!(!needs_ffmpeg_conversion(Path::new("noext")));
    }
}
