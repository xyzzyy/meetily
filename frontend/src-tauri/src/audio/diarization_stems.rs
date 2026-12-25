use std::{
    fs::{self, File},
    io::{BufWriter, ErrorKind, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use log::{info, warn};
use tokio::{sync::mpsc, task::JoinHandle};

use super::ffmpeg::find_ffmpeg_path;

const CAPTURE_SAMPLE_RATE: u32 = 48_000;
const DIARIZATION_SAMPLE_RATE: u32 = 16_000;
const STEMS: [&str; 2] = ["microphone", "system"];
/// Raw stems this old are left over from a crash. No recording or encode still uses them.
const STALE_RAW_STEM_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub struct StemWindow {
    pub microphone: Vec<f32>,
    pub system: Vec<f32>,
}

pub struct DiarizationStemSaver {
    sender: Option<mpsc::UnboundedSender<StemWindow>>,
    task: Option<JoinHandle<Result<()>>>,
    output_dir: PathBuf,
}

impl DiarizationStemSaver {
    pub fn start(meeting_folder: &Path, save_audio: bool) -> Result<Option<Self>> {
        // Speaker labels must not override the user's audio retention choice.
        if !save_audio {
            return Ok(None);
        }
        let output_dir = meeting_folder.join(".diarization");
        fs::create_dir_all(&output_dir)?;
        let [mic_raw, system_raw] = STEMS.map(|stem| raw_path(&output_dir, stem));
        let (sender, mut receiver) = mpsc::unbounded_channel::<StemWindow>();

        let task = tokio::task::spawn_blocking(move || -> Result<()> {
            let mut microphone = BufWriter::new(File::create(&mic_raw)?);
            let mut system = BufWriter::new(File::create(&system_raw)?);
            while let Some(window) = receiver.blocking_recv() {
                write_f32_le(&mut microphone, &window.microphone)?;
                write_f32_le(&mut system, &window.system)?;
            }
            microphone.flush()?;
            system.flush()?;
            Ok(())
        });

        if let Some(recordings) = meeting_folder.parent().map(Path::to_path_buf) {
            tokio::task::spawn_blocking(move || {
                remove_stale_raw_stems(&recordings, STALE_RAW_STEM_AGE)
            });
        }

        Ok(Some(Self {
            sender: Some(sender),
            task: Some(task),
            output_dir,
        }))
    }

    pub fn sender(&self) -> Option<mpsc::UnboundedSender<StemWindow>> {
        self.sender.clone()
    }

    pub async fn finalize(&mut self) -> Result<()> {
        self.sender = None;
        let written = match self.task.take() {
            Some(task) => task
                .await
                .context("Diarization stem writer crashed")
                .and_then(|result| result),
            None => Ok(()),
        };

        // Encoding hours of audio blocks, so keep it off the async runtime.
        let output_dir = self.output_dir.clone();
        tokio::task::spawn_blocking(move || finish_stems(&output_dir, written))
            .await
            .context("Diarization stem encoder crashed")?
    }
}

fn raw_path(output_dir: &Path, stem: &str) -> PathBuf {
    output_dir.join(format!(".{stem}.f32"))
}

fn temporary_path(output_dir: &Path, stem: &str) -> PathBuf {
    output_dir.join(format!(".{stem}.flac.tmp"))
}

/// Encode the raw stems. After a failure nothing can use them, and they take
/// about 1.4 GB per hour of recording, so remove them in every case.
fn finish_stems(output_dir: &Path, written: Result<()>) -> Result<()> {
    let result = written.and_then(|()| encode_stems(output_dir));
    remove_raw_stems(output_dir);
    result
}

fn remove_raw_stems(output_dir: &Path) {
    for stem in STEMS {
        for path in [raw_path(output_dir, stem), temporary_path(output_dir, stem)] {
            match fs::remove_file(&path) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    warn!("Failed to remove diarization stem {}: {}", path.display(), e);
                }
                _ => {}
            }
        }
    }
}

/// Remove raw stems that an app crash left in other meeting folders.
fn remove_stale_raw_stems(recordings: &Path, min_age: Duration) {
    let Ok(meetings) = fs::read_dir(recordings) else {
        return;
    };
    for meeting in meetings.flatten() {
        let output_dir = meeting.path().join(".diarization");
        let mut ages = STEMS
            .iter()
            .filter_map(|stem| raw_path(&output_dir, stem).metadata().ok())
            .map(|metadata| metadata.modified().ok().and_then(|time| time.elapsed().ok()))
            .peekable();
        if ages.peek().is_some() && ages.all(|age| age.is_some_and(|age| age >= min_age)) {
            info!("Removing stale diarization stems in {}", output_dir.display());
            remove_raw_stems(&output_dir);
        }
    }
}

fn encode_stems(output_dir: &Path) -> Result<()> {
    let ffmpeg = find_ffmpeg_path().ok_or_else(|| anyhow!("FFmpeg is unavailable"))?;
    for stem in STEMS {
        let raw = raw_path(output_dir, stem);
        let final_path = output_dir.join(format!("{stem}.flac"));
        let temporary = temporary_path(output_dir, stem);
        if !raw.exists() || raw.metadata()?.len() == 0 {
            warn!("Skipping empty diarization stem: {}", raw.display());
            continue;
        }

        let mut command = Command::new(&ffmpeg);
        command
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args([
                "-f",
                "f32le",
                "-ar",
                &CAPTURE_SAMPLE_RATE.to_string(),
                "-ac",
                "1",
            ])
            .arg("-i")
            .arg(&raw)
            .args(["-ar", &DIARIZATION_SAMPLE_RATE.to_string(), "-ac", "1"])
            .args(["-c:a", "flac", "-compression_level", "5"])
            .args(["-f", "flac"])
            .arg(&temporary);
        // Hide the console window on Windows.
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = command.output()?;
        if !output.status.success() {
            return Err(anyhow!(
                "Failed to finalize {stem} stem: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        if !temporary.exists() || temporary.metadata()?.len() == 0 {
            return Err(anyhow!("FFmpeg produced an empty {stem} stem"));
        }
        fs::rename(&temporary, &final_path)?;
        // Free the space before the next stem needs some.
        fs::remove_file(&raw)?;
        info!("Finalized diarization stem: {}", final_path.display());
    }
    Ok(())
}

fn write_f32_le(writer: &mut impl Write, samples: &[f32]) -> Result<()> {
    for sample in samples {
        writer.write_all(&sample.to_le_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabling_audio_saving_creates_no_stem_files() {
        let directory = tempfile::tempdir().unwrap();
        let meeting = directory.path().join("meeting");
        assert!(DiarizationStemSaver::start(&meeting, false).unwrap().is_none());
        assert!(!meeting.exists());
    }

    fn write_raw_stems(output_dir: &Path) {
        fs::create_dir_all(output_dir).unwrap();
        for stem in STEMS {
            fs::write(raw_path(output_dir, stem), [0u8; 16]).unwrap();
        }
    }

    fn file_names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn failed_finalization_removes_the_raw_stems() {
        let directory = tempfile::tempdir().unwrap();
        write_raw_stems(directory.path());
        fs::write(temporary_path(directory.path(), "system"), b"partial").unwrap();
        fs::write(directory.path().join("microphone.flac"), b"finished").unwrap();

        let error = finish_stems(directory.path(), Err(anyhow!("disk full"))).unwrap_err();

        assert_eq!(error.to_string(), "disk full");
        assert_eq!(file_names(directory.path()), ["microphone.flac"]);
    }

    #[test]
    fn only_old_raw_stems_are_removed_from_other_meetings() {
        let recordings = tempfile::tempdir().unwrap();
        let stems = recordings.path().join("Crashed meeting").join(".diarization");
        write_raw_stems(&stems);
        fs::write(stems.join("system.flac"), b"finished").unwrap();

        remove_stale_raw_stems(recordings.path(), STALE_RAW_STEM_AGE);
        assert_eq!(file_names(&stems), [".microphone.f32", ".system.f32", "system.flac"]);

        remove_stale_raw_stems(recordings.path(), Duration::ZERO);
        assert_eq!(file_names(&stems), ["system.flac"]);
    }
}
