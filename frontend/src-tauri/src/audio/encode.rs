use anyhow::Context;
use super::ffmpeg::find_ffmpeg_path; // Correct path to encode module
use super::AudioDevice;
use std::io::Write;
use std::sync::Arc;
use std::{
    path::PathBuf,
    process::{Command, Stdio},
};
use log::{debug, error};

pub struct AudioInput {
    pub data: Arc<Vec<f32>>,
    pub sample_rate: u32,
    pub channels: u16,
    pub device: Arc<AudioDevice>,
}

/// Encode mono or multichannel PCM samples as AAC in an MP4 file. Return
/// process and write errors, and wait for the encoder before returning.
pub fn encode_single_audio(
    data: &[u8],
    sample_rate: u32,
    channels: u16,
    output_path: &PathBuf,
) -> anyhow::Result<()> {
    encode_single_audio_with_options(data, sample_rate, channels, output_path, true)
}

/// Encode PCM samples as AAC in an MP4 file with optional `+faststart`.
/// Intermediate checkpoints skip `+faststart` to avoid a second pass over disk.
pub fn encode_single_audio_with_options(
    data: &[u8],
    sample_rate: u32,
    channels: u16,
    output_path: &PathBuf,
    faststart: bool,
) -> anyhow::Result<()> {
    debug!("Starting FFmpeg process for {} bytes of audio data", data.len());

    if data.is_empty() {
        return Err(anyhow::anyhow!("No audio data provided for encoding"));
    }

    let ffmpeg_path = find_ffmpeg_path().ok_or_else(|| {
        anyhow::anyhow!("FFmpeg not found. Please install FFmpeg to save recordings.")
    })?;

    debug!("Using FFmpeg at: {:?}", ffmpeg_path);

    let mut command = Command::new(ffmpeg_path);
    command
        .args([
            // Keep checkpoint logs small; output is drained while audio is written.
            "-loglevel",
            "error",
            "-nostats",
            "-f",
            "f32le",
            "-ar",
            &sample_rate.to_string(),
            "-ac",
            &channels.to_string(),
            "-i",
            "pipe:0",
            "-c:a",
            "aac",
            "-b:a",
            "192k", // Increased from 64k for better audio quality (especially for speech)
            "-profile:a",
            "aac_low", // Use AAC-LC profile for better compatibility
        ]);
    if faststart {
        command.args(["-movflags", "+faststart"]);
    }
    command
        .args([
            "-f",
            "mp4",
            output_path.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Hide console window on Windows to prevent CMD popup during recording
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    debug!("FFmpeg command: {:?}", command);

    run_encoder(command, data)
}

fn run_encoder(mut command: Command, data: &[u8]) -> anyhow::Result<()> {
    let mut ffmpeg = command.spawn().context("Failed to start FFmpeg")?;
    let stdin = ffmpeg.stdin.take();

    // Read both output pipes while the writer sends audio. Close stdin before
    // joining so that the encoder can read EOF and finish. Reap the child even
    // when it closes stdin early after an encoding error.
    let (output, write_result) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            if let Some(mut stdin) = stdin {
                stdin.write_all(data)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "FFmpeg input pipe is missing",
                ))
            }
        });
        let output = ffmpeg.wait_with_output();
        let write_result = writer
            .join()
            .map_err(|_| anyhow::anyhow!("FFmpeg input writer panicked"))?;
        Ok::<_, anyhow::Error>((output.context("Failed to wait for FFmpeg")?, write_result))
    })?;
    let status = output.status;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    debug!("FFmpeg process exited with status: {}", status);
    debug!("FFmpeg stdout: {}", stdout);
    debug!("FFmpeg stderr: {}", stderr);

    if !status.success() {
        error!("FFmpeg process failed with status: {}", status);
        error!("FFmpeg stderr: {}", stderr);
        return Err(anyhow::anyhow!(
            "FFmpeg process failed with status: {}: {}",
            status,
            stderr
        ));
    }

    write_result.context("Failed to send audio to FFmpeg")?;
    Ok(())
}
