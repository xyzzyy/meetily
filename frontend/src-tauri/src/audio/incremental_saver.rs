use super::encode::encode_single_audio_with_options;
use super::recording_state::AudioChunk;
use anyhow::{anyhow, Context, Result};
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::ffmpeg::find_ffmpeg_path;

/// One `file` line for ffmpeg's concat list (escapes single quotes).
fn concat_list_line(path: &std::path::Path) -> String {
    format!("file '{}'\n", path.display().to_string().replace('\'', "'\\''"))
}

async fn run_ffmpeg_concat(
    checkpoints_dir: &std::path::Path,
    files: &[PathBuf],
    output: &std::path::Path,
    faststart: bool,
) -> Result<()> {
    let list_file = checkpoints_dir.join("concat_list.txt");
    let mut list_content = String::new();
    for path in files {
        let abs = path.canonicalize()?;
        list_content.push_str(&concat_list_line(&abs));
    }
    std::fs::write(&list_file, list_content)?;

    let ffmpeg_path = find_ffmpeg_path()
        .ok_or_else(|| anyhow!("FFmpeg not found. Please install FFmpeg to finalize recordings."))?;
    let list_str = list_file.to_str().ok_or_else(|| anyhow!("Invalid concat list path"))?.to_string();
    let output_str = output.to_str().ok_or_else(|| anyhow!("Invalid output path"))?.to_string();

    let mut command = std::process::Command::new(ffmpeg_path);
    command.args(["-f", "concat", "-safe", "0", "-i", &list_str, "-c", "copy"]);
    if faststart {
        command.args(["-movflags", "+faststart"]);
    }
    command.args(["-y", &output_str]);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }

    let ffmpeg_output = tokio::task::spawn_blocking(move || command.output())
        .await
        .context("FFmpeg merge task failed")??;
    if !ffmpeg_output.status.success() {
        let stderr = String::from_utf8_lossy(&ffmpeg_output.stderr);
        error!("FFmpeg merge failed");
        return Err(anyhow!("FFmpeg concat failed: {}", stderr));
    }
    let _ = std::fs::remove_file(&list_file);
    Ok(())
}

pub struct IncrementalAudioSaver {
    checkpoint_buffer: Vec<Vec<f32>>,
    checkpoint_interval_samples: usize,
    samples_since_checkpoint_attempt: usize,
    checkpoint_count: u32,
    checkpoints_dir: PathBuf,
    meeting_folder: PathBuf,
    sample_rate: u32,
}

impl IncrementalAudioSaver {
    pub fn new(meeting_folder: PathBuf, sample_rate: u32) -> Result<Self> {
        let checkpoints_dir = meeting_folder.join(".checkpoints");
        if !checkpoints_dir.exists() {
            return Err(anyhow!("Checkpoints directory does not exist: {}", checkpoints_dir.display()));
        }
        Ok(Self {
            checkpoint_buffer: Vec::new(),
            checkpoint_interval_samples: sample_rate as usize * 30,
            samples_since_checkpoint_attempt: 0,
            checkpoint_count: 0,
            checkpoints_dir,
            meeting_folder,
            sample_rate,
        })
    }

    pub fn add_chunk(&mut self, chunk: AudioChunk) -> Result<()> {
        self.samples_since_checkpoint_attempt += chunk.data.len();
        self.checkpoint_buffer.push(chunk.data);
        if self.samples_since_checkpoint_attempt >= self.checkpoint_interval_samples {
            self.samples_since_checkpoint_attempt = 0;
            self.save_checkpoint()?;
            self.checkpoint_buffer.clear();
        }
        Ok(())
    }

    pub async fn add_chunk_async(&mut self, chunk: AudioChunk) -> Result<()> {
        self.samples_since_checkpoint_attempt += chunk.data.len();
        self.checkpoint_buffer.push(chunk.data);
        if self.samples_since_checkpoint_attempt >= self.checkpoint_interval_samples {
            self.samples_since_checkpoint_attempt = 0;
            self.save_checkpoint_async().await?;
            self.checkpoint_buffer.clear();
        }
        Ok(())
    }

    fn collect_buffered_samples(&self) -> Vec<f32> {
        let total_samples: usize = self.checkpoint_buffer.iter().map(Vec::len).sum();
        let mut audio_data = Vec::with_capacity(total_samples);
        for chunk in &self.checkpoint_buffer {
            audio_data.extend_from_slice(chunk);
        }
        audio_data
    }

    fn encode_checkpoint_blocking(
        checkpoints_dir: &std::path::Path,
        checkpoint_count: u32,
        sample_rate: u32,
        audio_data: &[f32],
    ) -> Result<()> {
        let checkpoint_path = checkpoints_dir.join(format!("audio_chunk_{:03}.mp4", checkpoint_count));
        let temporary_path = tempfile::Builder::new()
            .prefix(".audio_chunk_")
            .suffix(".tmp")
            .tempfile_in(checkpoints_dir)?
            .into_temp_path();
        std::fs::remove_file(&temporary_path)?;
        encode_single_audio_with_options(bytemuck::cast_slice(audio_data), sample_rate, 1, &temporary_path.to_path_buf(), false)?;
        temporary_path
            .persist(&checkpoint_path)
            .with_context(|| format!("Failed to save checkpoint at {}", checkpoint_path.display()))?;
        Ok(())
    }

    fn save_checkpoint(&mut self) -> Result<()> {
        let audio_data = self.collect_buffered_samples();
        if audio_data.is_empty() {
            return Ok(());
        }
        Self::encode_checkpoint_blocking(&self.checkpoints_dir, self.checkpoint_count, self.sample_rate, &audio_data)?;
        self.checkpoint_count += 1;
        Ok(())
    }

    async fn save_checkpoint_async(&mut self) -> Result<()> {
        let audio_data = self.collect_buffered_samples();
        if audio_data.is_empty() {
            return Ok(());
        }
        let checkpoints_dir = self.checkpoints_dir.clone();
        let checkpoint_count = self.checkpoint_count;
        let sample_rate = self.sample_rate;
        tokio::task::spawn_blocking(move || {
            Self::encode_checkpoint_blocking(&checkpoints_dir, checkpoint_count, sample_rate, &audio_data)
        })
        .await
        .context("Checkpoint encoder task failed")??;
        self.checkpoint_count += 1;
        Ok(())
    }

    pub async fn finalize(&mut self) -> Result<PathBuf> {
        if !self.checkpoint_buffer.is_empty() {
            self.save_checkpoint_async().await?;
            self.checkpoint_buffer.clear();
            self.samples_since_checkpoint_attempt = 0;
        }
        if self.checkpoint_count == 0 {
            return Err(anyhow!("No audio checkpoints to merge - recording may have failed"));
        }
        let mut files = Vec::with_capacity(self.checkpoint_count as usize);
        for i in 0..self.checkpoint_count {
            let path = self.checkpoints_dir.join(format!("audio_chunk_{:03}.mp4", i));
            if !path.exists() {
                return Err(anyhow!("Checkpoint file missing: {}", path.display()));
            }
            files.push(path);
        }
        let final_audio_path = self.meeting_folder.join("audio.mp4");
        run_ffmpeg_concat(&self.checkpoints_dir, &files, &final_audio_path, true).await?;
        if !final_audio_path.exists() {
            return Err(anyhow!("Merged audio file was not created: {}", final_audio_path.display()));
        }
        info!("Finalized recording ({} checkpoints)", self.checkpoint_count);
        Ok(final_audio_path)
    }

    pub fn cleanup_checkpoints(&self) {
        if let Err(error) = std::fs::remove_dir_all(&self.checkpoints_dir) {
            warn!("Failed to clean up checkpoints directory: {error}");
        }
    }

    pub fn get_meeting_folder(&self) -> &PathBuf { &self.meeting_folder }
    pub fn get_checkpoint_count(&self) -> u32 { self.checkpoint_count }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioRecoveryStatus {
    pub status: String,
    pub chunk_count: u32,
    pub estimated_duration_seconds: f64,
    pub audio_file_path: Option<String>,
    pub message: String,
}

fn audio_checkpoint_files(directory: &PathBuf) -> Result<Vec<PathBuf>> {
    let mut checkpoints = Vec::new();
    for entry in std::fs::read_dir(directory)?.filter_map(|entry| entry.ok()) {
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(index) = name
            .to_str()
            .and_then(|n| n.strip_prefix("audio_chunk_"))
            .and_then(|n| n.strip_suffix(".mp4"))
            .filter(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|i| i.parse::<u32>().ok())
        else {
            continue;
        };
        checkpoints.push((index, entry.path()));
    }
    checkpoints.sort_by_key(|(index, _)| *index);
    Ok(checkpoints.into_iter().map(|(_, path)| path).collect())
}

#[tauri::command]
pub async fn recover_audio_from_checkpoints(
    meeting_folder: String,
    _sample_rate: u32,
) -> Result<AudioRecoveryStatus, String> {
    let folder_path = PathBuf::from(&meeting_folder);
    let checkpoints_dir = folder_path.join(".checkpoints");
    if !checkpoints_dir.exists() {
        return Ok(AudioRecoveryStatus {
            status: "none".into(),
            chunk_count: 0,
            estimated_duration_seconds: 0.0,
            audio_file_path: None,
            message: "No audio checkpoints found".into(),
        });
    }
    let checkpoint_files = audio_checkpoint_files(&checkpoints_dir)
        .map_err(|e| format!("Failed to read checkpoints directory: {}", e))?;
    if checkpoint_files.is_empty() {
        return Ok(AudioRecoveryStatus {
            status: "none".into(),
            chunk_count: 0,
            estimated_duration_seconds: 0.0,
            audio_file_path: None,
            message: "No audio checkpoint files found".into(),
        });
    }
    let chunk_count = checkpoint_files.len() as u32;
    let estimated_duration_seconds = (chunk_count as f64) * 30.0;
    let output_path = folder_path.join("audio.mp4");
    let output_path_str = output_path.to_str().ok_or("Invalid output path")?.to_string();

    match run_ffmpeg_concat(&checkpoints_dir, &checkpoint_files, &output_path, false).await {
        Ok(()) => Ok(AudioRecoveryStatus {
            status: "success".into(),
            chunk_count,
            estimated_duration_seconds,
            audio_file_path: Some(output_path_str),
            message: format!("Successfully recovered {} audio chunks", chunk_count),
        }),
        Err(e) => Ok(AudioRecoveryStatus {
            status: "failed".into(),
            chunk_count,
            estimated_duration_seconds,
            audio_file_path: None,
            message: format!("FFmpeg failed: {}", e),
        }),
    }
}

#[tauri::command]
pub async fn cleanup_checkpoints(meeting_folder: String) -> Result<(), String> {
    let checkpoints_dir = PathBuf::from(&meeting_folder).join(".checkpoints");
    if checkpoints_dir.exists() {
        std::fs::remove_dir_all(&checkpoints_dir)
            .map_err(|e| format!("Failed to remove checkpoints directory: {}", e))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn has_audio_checkpoints(meeting_folder: String) -> Result<bool, String> {
    let checkpoints_dir = PathBuf::from(&meeting_folder).join(".checkpoints");
    if !checkpoints_dir.exists() {
        return Ok(false);
    }
    audio_checkpoint_files(&checkpoints_dir)
        .map(|files| !files.is_empty())
        .map_err(|e| format!("Failed to read checkpoints directory: {}", e))
}
