use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Connection;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, process::Command};
use uuid::Uuid;

use crate::{audio::ffmpeg::find_ffmpeg_path, database::models::Transcript, state::AppState};

static CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartFinalDiarizationRequest {
    pub meeting_id: String,
    #[serde(default)]
    pub overwrite_manual_edits: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalDiarizationResult {
    pub run_id: String,
    pub status: String,
    pub assigned_coverage: f64,
    pub transcription_success_rate: f64,
    pub transcript_count: usize,
    pub quality_flags: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SidecarRequest {
    action: String,
    meeting_id: String,
    model_cache_path: String,
    output_path: String,
    sources: Vec<SidecarSource>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SidecarSource {
    kind: String,
    path: String,
    forced_speaker_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarInterval {
    speaker_id: String,
    source: String,
    start: f64,
    end: f64,
    confidence: f64,
    #[allow(dead_code)]
    #[serde(default)]
    is_overlap: bool,
    #[allow(dead_code)]
    #[serde(default)]
    candidate_speaker_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarResponse {
    ok: bool,
    intervals: Vec<SidecarInterval>,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FinalWindow {
    source: String,
    start: f64,
    end: f64,
    speaker_id: Option<String>,
    speaker_profile_id: Option<String>,
    candidate_speaker_ids: Vec<String>,
    confidence: f64,
    is_overlap: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FinalTranscript {
    id: String,
    text: String,
    start: f64,
    end: f64,
    speaker_id: Option<String>,
    speaker_profile_id: Option<String>,
    speaker_label: String,
    source: String,
    is_overlap: bool,
    candidates: Vec<String>,
    confidence: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub(crate) struct CoreTranscriptBackup {
    id: String,
    meeting_id: String,
    transcript: String,
    timestamp: String,
    summary: Option<String>,
    action_items: Option<String>,
    key_points: Option<String>,
    audio_start_time: Option<f64>,
    audio_end_time: Option<f64>,
    duration: Option<f64>,
    speaker: Option<String>,
}

pub fn cancel() {
    CANCEL_REQUESTED.store(true, Ordering::SeqCst);
}

pub fn fluid_model_cache<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf> {
    // The validated branch directory, so preparing or deleting these models
    // can never touch official Meetily storage.
    Ok(crate::storage_safety::branch_app_data_dir(app)
        .map_err(|error| anyhow!(error))?
        .join("diarization/fluid-audio-0.12.4"))
}

/// Whether post-call refinement can run here. It uses a bundled Swift helper
/// that needs an Apple Silicon Mac running macOS 14.4 or later; elsewhere the
/// live labels are kept.
pub fn refinement_supported() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        macos_version_at_least(14, 4) && resolve_sidecar_binary().is_ok()
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        false
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn macos_version_at_least(major: u32, minor: u32) -> bool {
    static VERSION: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    let version = VERSION.get_or_init(|| {
        let output = std::process::Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .ok()?;
        parse_macos_version(&String::from_utf8_lossy(&output.stdout))
    });
    version.is_some_and(|version| version >= (major, minor))
}

/// Parse `sw_vers -productVersion` output such as `14.4.1` or `15`.
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code)
)]
fn parse_macos_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map(str::parse).transpose().ok()?.unwrap_or(0);
    Some((major, minor))
}

pub fn offline_models_present<R: Runtime>(app: &AppHandle<R>) -> bool {
    fn contains_nonempty_model(path: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(path) else {
            return false;
        };
        entries.filter_map(Result::ok).any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                contains_nonempty_model(&path)
            } else {
                path.metadata()
                    .map(|metadata| metadata.len() > 0)
                    .unwrap_or(false)
                    && path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| {
                            matches!(extension, "mlmodelc" | "mlmodel" | "bin" | "npy")
                        })
            }
        })
    }
    fluid_model_cache(app)
        .map(|path| contains_nonempty_model(&path))
        .unwrap_or(false)
}

pub async fn prepare_offline_models<R: Runtime>(app: &AppHandle<R>) -> Result<()> {
    let cache = fluid_model_cache(app)?;
    let request = SidecarRequest {
        action: "prepare".to_string(),
        meeting_id: "model-preparation".to_string(),
        model_cache_path: cache.to_string_lossy().into_owned(),
        output_path: cache
            .join("prepare-result.json")
            .to_string_lossy()
            .into_owned(),
        sources: Vec::new(),
    };
    let response = invoke_sidecar(&request).await?;
    if response.ok {
        Ok(())
    } else {
        Err(anyhow!(
            "Offline model preparation failed: {}",
            response
                .error
                .unwrap_or_else(|| "unknown error".to_string())
        ))
    }
}

pub fn delete_offline_models<R: Runtime>(app: &AppHandle<R>) -> Result<()> {
    let cache = fluid_model_cache(app)?;
    if cache.exists() {
        std::fs::remove_dir_all(cache)?;
    }
    Ok(())
}

pub async fn run<R: Runtime>(
    app: AppHandle<R>,
    request: StartFinalDiarizationRequest,
) -> Result<FinalDiarizationResult> {
    let _processing = super::operations::try_processing_slot().map_err(|error| anyhow!(error))?;
    let _meeting =
        super::operations::try_meeting_edit(&request.meeting_id).map_err(|error| anyhow!(error))?;
    CANCEL_REQUESTED.store(false, Ordering::SeqCst);
    let state = app.state::<AppState>();
    let core_pool = state.db_manager.pool();
    let feature_pool = state.speaker_store.pool();
    let settings = crate::database::repositories::diarization::DiarizationRepository::get_settings(
        feature_pool,
    )
    .await?;
    if settings.enabled == 0 || settings.mode == "off" {
        return Err(anyhow!("Final speaker refinement is disabled"));
    }

    let manual_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM transcript_speakers WHERE meeting_id = ? AND diarization_method = 'manual'",
    )
    .bind(&request.meeting_id)
    .fetch_one(feature_pool)
    .await?;
    if manual_count > 0 && !request.overwrite_manual_edits {
        return Err(anyhow!(
            "This meeting has manual speaker edits. Confirm before replacing them."
        ));
    }

    let folder_path: Option<String> =
        sqlx::query_scalar("SELECT folder_path FROM meetings WHERE id = ?")
            .bind(&request.meeting_id)
            .fetch_optional(core_pool)
            .await?
            .flatten();
    let folder =
        PathBuf::from(folder_path.ok_or_else(|| anyhow!("This meeting has no retained audio"))?);
    let (sources, quality_flags) = discover_sources(&folder)?;
    let live_transcripts = load_transcripts(core_pool, &request.meeting_id).await?;
    let live_ids = live_transcripts
        .iter()
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    let live_speakers =
        crate::database::repositories::diarization::DiarizationRepository::get_transcript_metadata(
            feature_pool,
            &live_ids,
        )
        .await?;
    let live_backup = load_core_backup(core_pool, &request.meeting_id).await?;
    let backup = serde_json::to_string(&live_backup)?;
    let run_id = format!("diarization-run-{}", Uuid::new_v4());

    sqlx::query(
        "INSERT INTO diarization_runs (
            id, meeting_id, status, method, progress, quality_flags, transcript_backup,
            live_rows_hash
         ) VALUES (?, ?, 'prepared', 'fluid_audio_offline_0.12.4', 1, ?, ?, ?)",
    )
    .bind(&run_id)
    .bind(&request.meeting_id)
    .bind(serde_json::to_string(&quality_flags)?)
    .bind(&backup)
    .bind(hash_json(&backup))
    .execute(feature_pool)
    .await?;
    set_status(
        feature_pool,
        &request.meeting_id,
        &run_id,
        "processing",
        1,
        None,
        &quality_flags,
        None,
        None,
    )
    .await?;
    emit_progress(&app, &request.meeting_id, "preparing_models", 5, None);

    let run_result = run_inner(
        &app,
        &request.meeting_id,
        &run_id,
        &folder,
        sources,
        &live_transcripts,
        &live_speakers,
        quality_flags.clone(),
    )
    .await;

    match run_result {
        Ok(result) => Ok(result),
        Err(error) => {
            let cancelled = CANCEL_REQUESTED.load(Ordering::SeqCst);
            let status = if cancelled {
                "failed"
            } else {
                "fallback_to_live"
            };
            let display_status = if cancelled { "cancelled" } else { status };
            sqlx::query(
                "UPDATE diarization_runs SET status = ?, error = ?, completed_at = CURRENT_TIMESTAMP
                 WHERE id = ?",
            )
            .bind(status)
            .bind(error.to_string())
            .bind(&run_id)
            .execute(feature_pool)
            .await?;
            set_status(
                feature_pool,
                &request.meeting_id,
                &run_id,
                display_status,
                100,
                Some(&error.to_string()),
                &quality_flags,
                None,
                None,
            )
            .await?;
            emit_progress(
                &app,
                &request.meeting_id,
                display_status,
                100,
                Some(error.to_string()),
            );
            Err(error)
        }
    }
}

async fn run_inner<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    run_id: &str,
    folder: &Path,
    sources: Vec<SidecarSource>,
    live_transcripts: &[Transcript],
    live_speakers: &[crate::database::repositories::diarization::TranscriptSpeakerMetadata],
    mut quality_flags: Vec<String>,
) -> Result<FinalDiarizationResult> {
    check_cancelled()?;
    let cache = fluid_model_cache(app)?;
    let diarization_dir = folder.join(".diarization");
    std::fs::create_dir_all(&diarization_dir)?;
    let output_path = diarization_dir.join("final-intervals.json");
    let sidecar_request = SidecarRequest {
        action: "process".to_string(),
        meeting_id: meeting_id.to_string(),
        model_cache_path: cache.to_string_lossy().into_owned(),
        output_path: output_path.to_string_lossy().into_owned(),
        sources,
    };
    let response = invoke_sidecar(&sidecar_request).await?;
    if !response.ok {
        return Err(anyhow!(
            "Offline diarization failed: {}",
            response
                .error
                .unwrap_or_else(|| "unknown sidecar error".to_string())
        ));
    }
    if response.intervals.is_empty() {
        return Err(anyhow!("Offline diarization found no speech"));
    }

    emit_progress(app, meeting_id, "rebuilding_windows", 45, None);
    let mut windows = rebuild_windows(&drop_microphone_echo(&response.intervals));
    stabilize_speaker_ids(&mut windows, live_speakers);
    let assigned_coverage = assignment_coverage(&windows, live_transcripts);
    if windows.iter().any(|window| window.is_overlap) {
        quality_flags.push("overlap_detected".to_string());
    }

    check_cancelled()?;
    let profile_labels = recognize_final_profiles(
        app, &mut windows, &sidecar_request.sources, &CANCEL_REQUESTED,
    ).await?;
    let labels = speaker_labels(&windows, live_speakers, &profile_labels);
    // Speaker identification must not rewrite, remove, or renumber transcript text.
    let transcripts = label_existing_transcripts(live_transcripts, &windows, &labels);
    let transcription_success_rate = 1.0; // All existing transcript rows are retained.
    if !passes_quality_gates(assigned_coverage, transcription_success_rate) {
        return Err(anyhow!(
            "Speaker analysis did not cover enough of the existing transcript"
        ));
    }
    check_cancelled()?;

    emit_progress(app, meeting_id, "saving", 95, None);
    publish_labels_atomically(
        app.state::<AppState>().db_manager.pool(),
        app.state::<AppState>().speaker_store.pool(),
        meeting_id,
        run_id,
        &windows,
        &transcripts,
        live_transcripts,
        &quality_flags,
        assigned_coverage,
        transcription_success_rate,
    )
    .await?;
    // Keep source stems for Enhance and for recovery when mixed audio is missing.
    emit_progress(app, meeting_id, "completed", 100, None);

    Ok(FinalDiarizationResult {
        run_id: run_id.to_string(),
        status: "completed".to_string(),
        assigned_coverage,
        transcription_success_rate,
        transcript_count: transcripts.len(),
        quality_flags,
    })
}

/// Speaker output staged before Enhance changes any saved transcript rows.
pub(crate) struct EnhancementSpeakerAnalysis {
    windows: Vec<FinalWindow>,
    labels: HashMap<String, String>,
    quality_flags: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct EnhancementSpeakerLabels {
    windows: Vec<FinalWindow>,
    transcripts: Vec<FinalTranscript>,
    quality_flags: Vec<String>,
    coverage: f64,
}

pub(crate) async fn prepare_enhancement<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    folder: &Path,
    mixed_capture: bool,
    cancelled: &AtomicBool,
) -> Result<EnhancementSpeakerAnalysis> {
    check_cancelled_flag(cancelled)?;
    let state = app.state::<AppState>();
    let old_rows = load_transcripts(state.db_manager.pool(), meeting_id).await?;
    let ids = old_rows
        .iter()
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    let old_speakers =
        crate::database::repositories::diarization::DiarizationRepository::get_transcript_metadata(
            state.speaker_store.pool(),
            &ids,
        )
        .await?;
    let (sources, quality_flags) = discover_sources(folder)?;
    let directory = folder.join(".diarization");
    std::fs::create_dir_all(&directory)?;
    let request = SidecarRequest {
        action: "process".into(),
        meeting_id: meeting_id.into(),
        model_cache_path: fluid_model_cache(app)?.to_string_lossy().into_owned(),
        output_path: directory
            .join("final-intervals.json")
            .to_string_lossy()
            .into_owned(),
        sources,
    };
    check_cancelled_flag(cancelled)?;
    let response = invoke_sidecar_with_cancellation(&request, cancelled).await?;
    if !response.ok || response.intervals.is_empty() {
        return Err(anyhow!(
            "Speaker analysis failed: {}",
            response.error.unwrap_or_else(|| "no speech found".into())
        ));
    }
    let intervals = response.intervals;
    analysis_from_intervals(
        app,
        &old_speakers,
        &request.sources,
        &intervals,
        mixed_capture,
        quality_flags,
        cancelled,
    )
    .await
}

/// Speaker analysis from turns the transcription model found in the mixed
/// recording (speaker key, start and end in seconds). Remembered voices are
/// still matched against those turns.
pub(crate) async fn prepare_enhancement_from_turns<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    folder: &Path,
    turns: &[(String, f64, f64)],
    cancelled: &AtomicBool,
) -> Result<EnhancementSpeakerAnalysis> {
    check_cancelled_flag(cancelled)?;
    if turns.is_empty() {
        return Err(anyhow!("Speaker analysis failed: no speech found"));
    }
    let state = app.state::<AppState>();
    let old_rows = load_transcripts(state.db_manager.pool(), meeting_id).await?;
    let ids = old_rows
        .iter()
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    let old_speakers =
        crate::database::repositories::diarization::DiarizationRepository::get_transcript_metadata(
            state.speaker_store.pool(),
            &ids,
        )
        .await?;
    let sources = vec![SidecarSource {
        kind: "mixed".to_string(),
        path: find_meeting_audio(folder)?.to_string_lossy().into_owned(),
        forced_speaker_id: None,
    }];
    let intervals = turns
        .iter()
        .map(|(speaker, start, end)| SidecarInterval {
            speaker_id: speaker.clone(),
            source: "mixed".to_string(),
            start: *start,
            end: *end,
            confidence: 1.0,
            is_overlap: false,
            candidate_speaker_ids: Vec::new(),
        })
        .collect::<Vec<_>>();
    analysis_from_intervals(
        app,
        &old_speakers,
        &sources,
        &intervals,
        false,
        vec!["mixed_audio".to_string(), "model_speakers".to_string()],
        cancelled,
    )
    .await
}

// The mixed recognition path has no capture-source tags to disambiguate echo.
// Use the same echo rule as final speaker refinement before building overlaps.
fn enhancement_windows(intervals: &[SidecarInterval], mixed_capture: bool) -> Vec<FinalWindow> {
    if mixed_capture {
        rebuild_windows(&drop_microphone_echo(intervals))
    } else {
        rebuild_windows(intervals)
    }
}

async fn analysis_from_intervals<R: Runtime>(
    app: &AppHandle<R>,
    old_speakers: &[crate::database::repositories::diarization::TranscriptSpeakerMetadata],
    sources: &[SidecarSource],
    intervals: &[SidecarInterval],
    mixed_capture: bool,
    mut quality_flags: Vec<String>,
    cancelled: &AtomicBool,
) -> Result<EnhancementSpeakerAnalysis> {
    let mut windows = enhancement_windows(intervals, mixed_capture);
    stabilize_speaker_ids(&mut windows, old_speakers);
    if windows.iter().any(|window| window.is_overlap) {
        quality_flags.push("overlap_detected".into());
    }
    check_cancelled_flag(cancelled)?;
    let names = recognize_final_profiles(app, &mut windows, sources, cancelled).await?;
    check_cancelled_flag(cancelled)?;
    let labels = speaker_labels(&windows, old_speakers, &names);
    Ok(EnhancementSpeakerAnalysis {
        windows,
        labels,
        quality_flags,
    })
}

impl EnhancementSpeakerAnalysis {
    pub(crate) fn speaker_key(&self, start: f64, end: f64, source: Option<&str>) -> Option<String> {
        self.windows
            .iter()
            .filter(|window| source.map_or(true, |source| window.source == source))
            .filter_map(|window| {
                let overlap = (end.min(window.end) - start.max(window.start)).max(0.0);
                (overlap > 0.0).then(|| {
                    (
                        overlap,
                        if window.is_overlap && (source.is_none() || window.speaker_id.is_none()) {
                            format!("overlap:{}", window.candidate_speaker_ids.join(","))
                        } else {
                            window.speaker_id.clone().unwrap_or_default()
                        },
                    )
                })
            })
            .max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(_, key)| key)
    }

    /// The recognizer knows which capture track supplied each row. Do not
    /// assign a system row to a microphone speaker at an overlapping time.
    pub(crate) fn label_with_sources(
        self,
        rows: &[Transcript],
        sources: &[Option<String>],
    ) -> Result<EnhancementSpeakerLabels> {
        if rows.len() != sources.len() {
            return Err(anyhow!("Transcript source metadata is incomplete"));
        }
        if sources.iter().all(Option::is_none) {
            return self.label(rows);
        }
        // Pre-partition windows by source once (O(W)) instead of cloning all windows per row (O(R * W)).
        let mut raw_by_source: HashMap<&str, Vec<&FinalWindow>> = HashMap::new();
        let mut isolated_by_source: HashMap<&str, Vec<FinalWindow>> = HashMap::new();
        for w in &self.windows {
            raw_by_source.entry(w.source.as_str()).or_default().push(w);
            let mut isolated = w.clone();
            if isolated.speaker_id.is_some() {
                isolated.is_overlap = false;
                isolated.candidate_speaker_ids = isolated.speaker_id.iter().cloned().collect();
            }
            isolated_by_source
                .entry(w.source.as_str())
                .or_default()
                .push(isolated);
        }

        let mut transcripts = Vec::with_capacity(rows.len());
        let mut covered = 0.0;
        let mut duration = 0.0;
        for (row, source) in rows.iter().zip(sources) {
            let row_start = row.audio_start_time.unwrap_or(0.0);
            let row_end = row.audio_end_time.unwrap_or(0.0);
            let (windows_slice, source_overlap): (&[FinalWindow], bool) = match source.as_deref() {
                Some(src) => {
                    let overlap = raw_by_source.get(src).is_some_and(|list| {
                        list.iter()
                            .any(|w| w.is_overlap && w.end > row_start && w.start < row_end)
                    });
                    let slice = isolated_by_source
                        .get(src)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    (slice, overlap)
                }
                None => (self.windows.as_slice(), false),
            };
            let seconds = (row_end - row_start).max(0.0);
            covered += enhancement_coverage(windows_slice, std::slice::from_ref(row)) * seconds;
            duration += seconds;
            let mut labeled =
                label_existing_transcripts(std::slice::from_ref(row), windows_slice, &self.labels);
            if source_overlap {
                // Keep the existing restriction on automatic voice enrollment.
                for label in &mut labeled {
                    label.confidence = 0.0;
                }
            }
            transcripts.extend(labeled);
        }
        let coverage = if duration > 0.0 {
            covered / duration
        } else {
            0.0
        };
        if !passes_quality_gates(coverage, 1.0) {
            return Err(anyhow!("Speaker analysis covered {:.1}% of the new transcript; at least 75% is required. The saved transcript was kept.",coverage*100.0));
        }
        Ok(EnhancementSpeakerLabels {
            windows: self.windows,
            transcripts,
            quality_flags: self.quality_flags,
            coverage,
        })
    }

    pub(crate) fn label(self, rows: &[Transcript]) -> Result<EnhancementSpeakerLabels> {
        let coverage = enhancement_coverage(&self.windows, rows);
        if !passes_quality_gates(coverage, 1.0) {
            return Err(anyhow!("Speaker analysis covered {:.1}% of the new transcript; at least 75% is required. The saved transcript was kept.", coverage * 100.0));
        }
        let transcripts = label_existing_transcripts(rows, &self.windows, &self.labels);
        Ok(EnhancementSpeakerLabels {
            windows: self.windows,
            transcripts,
            quality_flags: self.quality_flags,
            coverage,
        })
    }
}

impl EnhancementSpeakerLabels {
    pub(crate) async fn write(
        &self,
        connection: &mut sqlx::SqliteConnection,
        meeting_id: &str,
    ) -> Result<()> {
        let run_id = format!("diarization-run-{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO main.diarization_runs (id, meeting_id, status, method, progress)
            VALUES (?, ?, 'prepared', 'fluid_audio_offline_0.12.4', 95)",
        )
        .bind(&run_id)
        .bind(meeting_id)
        .execute(&mut *connection)
        .await?;
        write_speaker_rows(
            connection,
            "main",
            meeting_id,
            &run_id,
            &self.windows,
            &self.transcripts,
        )
        .await?;
        finish_speaker_run(
            connection,
            "main",
            meeting_id,
            &run_id,
            &self.quality_flags,
            self.coverage,
            1.0,
        )
        .await
    }
}

fn label_existing_transcripts(
    live: &[Transcript],
    windows: &[FinalWindow],
    labels: &HashMap<String, String>,
) -> Vec<FinalTranscript> {
    live.iter()
        .map(|row| {
            let start = row.audio_start_time.unwrap_or(0.0);
            let end = row.audio_end_time.unwrap_or(start);
            let duration = (end - start).max(0.0);
            let matching = windows
                .iter()
                .filter(|window| window.end > start && window.start < end)
                .collect::<Vec<_>>();
            let mut speakers: HashMap<&str, (f64, &FinalWindow)> = HashMap::new();
            let mut overlap_ranges = Vec::new();
            let mut candidates = BTreeSet::new();
            for window in &matching {
                let overlap = (end.min(window.end) - start.max(window.start)).max(0.0);
                if window.is_overlap {
                    overlap_ranges.push((start.max(window.start), end.min(window.end)));
                    candidates.extend(window.candidate_speaker_ids.iter().cloned());
                }
                if let Some(id) = window.speaker_id.as_deref() {
                    speakers.entry(id).or_insert((0.0, window)).0 += overlap;
                }
            }
            let overlap_seconds = covered_seconds(start, overlap_ranges);
            let is_overlap = duration > 0.0 && overlap_seconds / duration >= 0.5;
            let best = speakers
                .into_iter()
                .max_by(|a, b| a.1 .0.total_cmp(&b.1 .0).then_with(|| b.0.cmp(a.0)))
                .filter(|(_, (seconds, _))| duration > 0.0 && seconds / duration >= 0.5);
            let nearby = if is_overlap || best.is_some() {
                None
            } else if row.audio_start_time.is_some() && row.audio_end_time.is_some() {
                nearby_speaker(start, end, windows)
            } else {
                None
            };
            let window = best.as_ref().map(|(_, (_, window))| *window).or(nearby);
            let speaker_id = if is_overlap {
                None
            } else {
                window.and_then(|window| window.speaker_id.clone())
            };
            let speaker_label = if is_overlap {
                "Multiple speakers".to_string()
            } else {
                speaker_id
                    .as_ref()
                    .and_then(|id| labels.get(id))
                    .cloned()
                    .unwrap_or_else(|| "Unknown speaker".to_string())
            };
            let clean_for_enrollment = duration > 0.0
                && !matching.is_empty()
                && matching.iter().all(|window| {
                    !window.is_overlap && window.speaker_id.as_ref() == speaker_id.as_ref()
                })
                && best
                    .as_ref()
                    .map(|(_, (seconds, _))| seconds / duration >= 0.95)
                    .unwrap_or(false);
            let confidence = if clean_for_enrollment {
                matching
                    .iter()
                    .map(|window| window.confidence)
                    .fold(1.0, f64::min)
            } else {
                0.0
            };
            FinalTranscript {
                id: row.id.clone(),
                text: row.transcript.clone(),
                start,
                end,
                speaker_id,
                speaker_profile_id: if is_overlap {
                    None
                } else {
                    window.and_then(|w| w.speaker_profile_id.clone())
                },
                speaker_label,
                source: window
                    .map(|w| w.source.clone())
                    .unwrap_or_else(|| "mixed".to_string()),
                is_overlap,
                candidates: if is_overlap {
                    candidates.into_iter().collect()
                } else {
                    Vec::new()
                },
                confidence,
            }
        })
        .collect()
}

/// Recognizer word times can run past the voice that speaker analysis found,
/// so a short row such as a sentence's last word can fall just outside its
/// speaker's window. Such a row takes the speaker when every window within
/// this distance belongs to that one speaker and does not overlap another.
const NEARBY_SPEAKER_SECONDS: f64 = 0.5;

fn nearby_speaker(start: f64, end: f64, windows: &[FinalWindow]) -> Option<&FinalWindow> {
    let pad = NEARBY_SPEAKER_SECONDS;
    let distance = |window: &FinalWindow| (window.start - end).max(start - window.end).max(0.0);
    let near = windows
        .iter()
        .filter(|window| distance(window) <= pad)
        .collect::<Vec<_>>();
    let nearest = near
        .iter()
        .copied()
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
    nearest.speaker_id.as_ref()?;
    if near
        .iter()
        .any(|window| window.is_overlap || window.speaker_id != nearest.speaker_id)
    {
        return None;
    }
    // The padded windows must still cover half the row, so a long row with
    // little voice near its edge stays unknown.
    let duration = end - start;
    let ranges = near
        .iter()
        .map(|window| (start.max(window.start - pad), end.min(window.end + pad)))
        .collect();
    (duration <= 0.0 || covered_seconds(start, ranges) / duration >= 0.5).then_some(nearest)
}

/// Total length of `ranges`, counting shared time once.
fn covered_seconds(start: f64, mut ranges: Vec<(f64, f64)>) -> f64 {
    ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut covered = 0.0;
    let mut cursor = start;
    for (a, b) in ranges {
        covered += (b - cursor.max(a)).max(0.0);
        cursor = cursor.max(b);
    }
    covered
}

fn passes_quality_gates(assigned_coverage: f64, transcription_success_rate: f64) -> bool {
    assigned_coverage >= 0.75 && transcription_success_rate >= 0.95
}

fn discover_sources(folder: &Path) -> Result<(Vec<SidecarSource>, Vec<String>)> {
    let mic = folder.join(".diarization/microphone.flac");
    let system = folder.join(".diarization/system.flac");
    if mic.exists() && system.exists() {
        return Ok((
            vec![
                SidecarSource {
                    kind: "microphone".to_string(),
                    path: mic.to_string_lossy().into_owned(),
                    // A microphone can capture a room. The presence of a
                    // system stem (which can contain only silence) does not
                    // establish that exactly one person used the microphone.
                    forced_speaker_id: None,
                },
                SidecarSource {
                    kind: "system".to_string(),
                    path: system.to_string_lossy().into_owned(),
                    forced_speaker_id: None,
                },
            ],
            Vec::new(),
        ));
    }
    if mic.exists() {
        return Ok((
            vec![SidecarSource {
                kind: "microphone".to_string(),
                path: mic.to_string_lossy().into_owned(),
                forced_speaker_id: None,
            }],
            vec!["single_source".to_string()],
        ));
    }
    let mixed = find_meeting_audio(folder)?;
    Ok((
        vec![SidecarSource {
            kind: "mixed".to_string(),
            path: mixed.to_string_lossy().into_owned(),
            forced_speaker_id: None,
        }],
        vec!["mixed_audio".to_string()],
    ))
}

pub(super) fn find_meeting_audio(folder: &Path) -> Result<PathBuf> {
    let preferred = folder.join("audio.mp4");
    if preferred.exists() {
        return Ok(preferred);
    }
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        let supported = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| {
                crate::audio::constants::AUDIO_EXTENSIONS
                    .contains(&extension.to_ascii_lowercase().as_str())
            })
            .unwrap_or(false);
        if path.is_file() && supported {
            return Ok(path);
        }
    }
    Err(anyhow!("This meeting has no retained audio"))
}

async fn invoke_sidecar(request: &SidecarRequest) -> Result<SidecarResponse> {
    invoke_sidecar_with_cancellation(request, &CANCEL_REQUESTED).await
}

async fn invoke_sidecar_with_cancellation(
    request: &SidecarRequest,
    cancelled: &AtomicBool,
) -> Result<SidecarResponse> {
    if request.action == "process" {
        check_cancelled_flag(cancelled)?;
    }
    let binary = resolve_sidecar_binary()?;
    invoke_sidecar_process(&binary, request, cancelled).await
}

async fn invoke_sidecar_process(
    binary: &Path,
    request: &SidecarRequest,
    cancelled: &AtomicBool,
) -> Result<SidecarResponse> {
    if request.action == "process" {
        check_cancelled_flag(cancelled)?;
    }
    let mut child = Command::new(binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Unable to launch {}", binary.display()))?;
    let payload = serde_json::to_vec(request)?;
    child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("Sidecar stdin unavailable"))?
        .write_all(&payload)
        .await?;
    let output = if request.action == "process" {
        tokio::select! {
            output = child.wait_with_output() => output?,
            _ = async {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    if cancelled.load(Ordering::SeqCst) { break; }
                }
            } => return Err(anyhow!("Final speaker refinement was cancelled")),
        }
    } else {
        child.wait_with_output().await?
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| {
            anyhow!(
                "Sidecar returned no JSON: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
    let response: SidecarResponse = serde_json::from_str(json)?;
    if !output.status.success() && response.ok {
        return Err(anyhow!("Sidecar exited unexpectedly"));
    }
    Ok(response)
}

fn resolve_sidecar_binary() -> Result<PathBuf> {
    if let Ok(path) = std::env::var("MEETILY_DIARIZATION_SIDECAR") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            candidates.push(directory.join("meetily-diarization"));
            candidates.push(directory.join("meetily-diarization-aarch64-apple-darwin"));
        }
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("binaries/meetily-diarization-aarch64-apple-darwin"),
    );
    candidates
        .into_iter()
        .find(|path| path.exists())
        .ok_or_else(|| anyhow!("Bundled diarization sidecar is missing"))
}

/// Laptop speakers play the other side of a call into the microphone. The
/// microphone track then has a voice that talks almost only while the system
/// track talks, and every remote turn looks like two people speaking. For such
/// a voice, drop its microphone speech while the system track has speech; the
/// system track already holds that speech. Its remaining speech is kept.
fn drop_microphone_echo(intervals: &[SidecarInterval]) -> Vec<SidecarInterval> {
    const ECHO_SHARE: f64 = 0.8;
    let valid = |interval: &&SidecarInterval| {
        interval.start.is_finite() && interval.end.is_finite() && interval.end > interval.start
    };
    let mut system = intervals
        .iter()
        .filter(valid)
        .filter(|interval| interval.source == "system")
        .map(|interval| (interval.start, interval.end))
        .collect::<Vec<_>>();
    system.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut system_speech: Vec<(f64, f64)> = Vec::new();
    for (start, end) in system {
        match system_speech.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => system_speech.push((start, end)),
        }
    }
    let outside_system = |start: f64, end: f64| {
        let mut pieces = Vec::new();
        let mut cursor = start;
        for &(speech_start, speech_end) in &system_speech {
            if speech_end <= cursor || speech_start >= end {
                continue;
            }
            if speech_start > cursor {
                pieces.push((cursor, speech_start));
            }
            cursor = cursor.max(speech_end);
        }
        if cursor < end {
            pieces.push((cursor, end));
        }
        pieces
    };
    let mut speech: HashMap<&str, (f64, f64)> = HashMap::new();
    for interval in intervals
        .iter()
        .filter(valid)
        .filter(|interval| interval.source == "microphone")
    {
        let solo = outside_system(interval.start, interval.end)
            .iter()
            .map(|(start, end)| end - start)
            .sum::<f64>();
        let entry = speech.entry(&interval.speaker_id).or_default();
        entry.0 += interval.end - interval.start;
        entry.1 += solo;
    }
    let echo = speech
        .into_iter()
        .filter(|(_, (total, solo))| (total - solo) / total >= ECHO_SHARE)
        .map(|(speaker, _)| speaker)
        .collect::<BTreeSet<_>>();
    intervals
        .iter()
        .flat_map(|interval| {
            if interval.source != "microphone" || !echo.contains(interval.speaker_id.as_str()) {
                return vec![interval.clone()];
            }
            outside_system(interval.start, interval.end)
                .into_iter()
                .map(|(start, end)| SidecarInterval {
                    start,
                    end,
                    ..interval.clone()
                })
                .collect()
        })
        .collect()
}

fn rebuild_windows(intervals: &[SidecarInterval]) -> Vec<FinalWindow> {
    let valid = intervals
        .iter()
        .filter(|interval| {
            interval.start.is_finite() && interval.end.is_finite() && interval.end > interval.start
        })
        .collect::<Vec<_>>();
    let mut boundaries = valid
        .iter()
        .flat_map(|interval| [interval.start, interval.end])
        .collect::<Vec<_>>();
    boundaries.sort_by(f64::total_cmp);
    boundaries.dedup_by(|a, b| (*a - *b).abs() < 0.000001);
    let mut windows = Vec::new();
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let midpoint = (start + end) / 2.0;
        let active = valid
            .iter()
            .copied()
            .filter(|interval| interval.start <= midpoint && interval.end > midpoint)
            .collect::<Vec<_>>();
        let all_speakers = active
            .iter()
            .map(|interval| interval.speaker_id.clone())
            .collect::<BTreeSet<_>>();
        let mut by_source: BTreeMap<&str, Vec<&SidecarInterval>> = BTreeMap::new();
        for interval in &active {
            by_source
                .entry(interval.source.as_str())
                .or_default()
                .push(*interval);
        }
        for (source, source_intervals) in by_source {
            let candidates = source_intervals
                .iter()
                .map(|interval| interval.speaker_id.clone())
                .collect::<BTreeSet<_>>();
            windows.push(FinalWindow {
                source: source.to_string(),
                start,
                end,
                speaker_id: if candidates.len() == 1 {
                    candidates.first().cloned()
                } else {
                    None
                },
                speaker_profile_id: None,
                candidate_speaker_ids: all_speakers.iter().cloned().collect(),
                confidence: source_intervals
                    .iter()
                    .map(|interval| interval.confidence)
                    .sum::<f64>()
                    / source_intervals.len() as f64,
                is_overlap: all_speakers.len() > 1,
            });
        }
    }
    windows.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.source.cmp(&b.source)));
    merge_adjacent_windows(windows)
}

fn merge_adjacent_windows(windows: Vec<FinalWindow>) -> Vec<FinalWindow> {
    let mut output: Vec<FinalWindow> = Vec::new();
    for window in windows {
        if let Some(last) = output.last_mut() {
            if last.source == window.source
                && last.speaker_id == window.speaker_id
                && last.speaker_profile_id == window.speaker_profile_id
                && last.candidate_speaker_ids == window.candidate_speaker_ids
                && last.is_overlap == window.is_overlap
                && window.start - last.end <= 0.3
            {
                last.end = last.end.max(window.end);
                last.confidence = last.confidence.max(window.confidence);
                continue;
            }
        }
        output.push(window);
    }
    output
}

fn stabilize_speaker_ids(
    windows: &mut [FinalWindow],
    live: &[crate::database::repositories::diarization::TranscriptSpeakerMetadata],
) {
    // Reuse each old ID at most once. A previous run can have merged several
    // voices; mapping every new voice to its best old row repeats that merge.
    let mut weights: HashMap<(String, String), f64> = HashMap::new();
    let final_ids: BTreeSet<String> = windows
        .iter()
        .flat_map(|window| {
            window
                .speaker_id
                .iter()
                .chain(&window.candidate_speaker_ids)
        })
        .cloned()
        .collect();
    let mut reserved = final_ids.clone();
    reserved.extend(live.iter().filter_map(|row| row.speaker_id.clone()));
    for window in windows.iter().filter(|window| !window.is_overlap) {
        let Some(final_id) = &window.speaker_id else {
            continue;
        };
        if final_id == "local-you" {
            continue;
        }
        for transcript in live.iter().filter(|row| row.is_overlap == 0) {
            let Some(provisional_id) = transcript.speaker_id.as_ref() else {
                continue;
            };
            if matches!(
                provisional_id.as_str(),
                "local-you" | "multiple-speakers" | "unknown-speaker"
            ) {
                continue;
            }
            let start = transcript.audio_start_time.unwrap_or(0.0).max(window.start);
            let end = transcript.audio_end_time.unwrap_or(start).min(window.end);
            let overlap = (end - start).max(0.0);
            if overlap > 0.0 {
                *weights
                    .entry((final_id.clone(), provisional_id.clone()))
                    .or_default() += overlap;
            }
        }
    }
    // Use the strongest total time match first, with a stable tie break.
    let mut ranked = weights.into_iter().collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut mapping = HashMap::new();
    let mut used = BTreeSet::from(["local-you".to_string()]);
    for ((final_id, old_id), _) in ranked {
        if !mapping.contains_key(&final_id) && used.insert(old_id.clone()) {
            mapping.insert(final_id, old_id);
        }
    }
    // Unmatched voices need distinct IDs too: their raw ID can already be the
    // target of another match or belong to an old, incorrectly merged voice.
    let old_ids: BTreeSet<_> = live
        .iter()
        .filter_map(|row| row.speaker_id.as_ref())
        .collect();
    let mut next = 1;
    for id in final_ids {
        if id == "local-you" || mapping.contains_key(&id) {
            continue;
        }
        let target = if !used.contains(&id) && !old_ids.contains(&id) {
            id.clone()
        } else {
            loop {
                let candidate = format!("final-speaker-{next}");
                next += 1;
                if reserved.insert(candidate.clone()) {
                    break candidate;
                }
            }
        };
        used.insert(target.clone());
        mapping.insert(id, target);
    }
    for window in windows {
        if let Some(id) = &window.speaker_id {
            if let Some(stable) = mapping.get(id) {
                window.speaker_id = Some(stable.clone());
            }
        }
        for candidate in &mut window.candidate_speaker_ids {
            if let Some(stable) = mapping.get(candidate) {
                *candidate = stable.clone();
            }
        }
    }
}

fn speaker_labels(
    windows: &[FinalWindow],
    live: &[crate::database::repositories::diarization::TranscriptSpeakerMetadata],
    profile_labels: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    labels.insert("local-you".to_string(), "You".to_string());
    let mut manual_labels = HashMap::new();
    for transcript in live {
        if let (Some(id), Some(label)) = (&transcript.speaker_id, &transcript.speaker_label) {
            if !label.trim().is_empty()
                && !matches!(label.as_str(), "Multiple speakers" | "Unknown speaker")
            {
                labels.insert(id.clone(), label.clone());
                if transcript.diarization_method.as_deref() == Some("manual") {
                    manual_labels.insert(id.clone(), label.clone());
                }
            }
        }
    }
    // A strong post-call match replaces automatic live labels. A name set by
    // the user takes precedence over either automatic pass.
    labels.extend(profile_labels.clone());
    labels.extend(manual_labels);
    let mut used_labels: BTreeSet<String> = labels.values().cloned().collect();
    let mut next = 1;
    for window in windows {
        if let Some(id) = &window.speaker_id {
            labels.entry(id.clone()).or_insert_with(|| loop {
                let label = format!("Speaker {next}");
                next += 1;
                if used_labels.insert(label.clone()) {
                    break label;
                }
            });
        }
    }
    labels
}

async fn recognize_final_profiles<R: Runtime>(
    app: &AppHandle<R>,
    windows: &mut [FinalWindow],
    sources: &[SidecarSource],
    cancelled: &AtomicBool,
) -> Result<HashMap<String, String>> {
    let state = app.state::<AppState>();
    let profiles = crate::database::repositories::speaker_profile::SpeakerProfilesRepository::list(
        state.speaker_store.pool(),
    )
    .await
    .unwrap_or_default()
    .into_iter()
    .filter(|profile| profile.model_version == crate::diarization::models::EMBEDDING_MODEL_VERSION)
    .collect::<Vec<_>>();
    if profiles.is_empty() {
        return Ok(HashMap::new());
    }
    let Ok(model_path) = crate::diarization::models::embedding_model_path(app) else {
        return Ok(HashMap::new());
    };
    if crate::diarization::models::validate_model_file(&model_path).is_err() {
        return Ok(HashMap::new());
    }
    let Ok(mut extractor) = crate::diarization::embedding::EmbeddingExtractor::new(&model_path)
    else {
        return Ok(HashMap::new());
    };

    let ffmpeg = find_ffmpeg_path().context("FFmpeg is needed to read voice samples")?;

    let speaker_ids: BTreeSet<String> = windows
        .iter()
        .filter(|window| !window.is_overlap)
        .filter_map(|window| window.speaker_id.clone())
        .filter(|speaker_id| speaker_id != "local-you")
        .collect();

    // Collect each speaker's bounded 30-second sample slices, then run ONNX
    // extraction off the Tokio worker thread.
    let mut speaker_samples: Vec<(String, Vec<f32>)> = Vec::with_capacity(speaker_ids.len());
    for speaker_id in speaker_ids {
        let samples =
            load_profile_samples(&ffmpeg, sources, windows, &speaker_id, cancelled).await?;
        if samples.len() >= 16_000 {
            speaker_samples.push((speaker_id, samples));
        }
    }
    let embeddings = tokio::task::spawn_blocking(move || {
        let mut results = Vec::with_capacity(speaker_samples.len());
        for (speaker_id, samples) in speaker_samples {
            if let Ok(embedding) = extractor.compute(&samples) {
                results.push((speaker_id, embedding));
            }
        }
        results
    })
    .await
    .unwrap_or_default();

    let mut names = HashMap::new();
    let mut matches_by_speaker = HashMap::new();
    for (speaker_id, embedding) in embeddings {
        let mut matches = profiles
            .iter()
            .map(|profile| {
                (
                    profile,
                    crate::diarization::clustering::cosine_similarity(
                        &embedding,
                        &profile.embedding,
                    ),
                )
            })
            .collect::<Vec<_>>();
        matches.sort_by(|left, right| right.1.total_cmp(&left.1));
        if let Some((best, best_score)) = matches.first() {
            let second_score = matches.get(1).map(|entry| entry.1).unwrap_or(-1.0);
            if *best_score >= crate::diarization::clustering::PROFILE_MATCH_THRESHOLD
                && *best_score - second_score
                    >= crate::diarization::clustering::PROFILE_MATCH_MARGIN
            {
                names.insert(speaker_id.clone(), best.name.clone());
                matches_by_speaker.insert(speaker_id, best.id.clone());
            }
        }
    }
    for window in windows {
        if let Some(id) = &window.speaker_id {
            if let Some(profile_id) = matches_by_speaker.get(id) {
                window.speaker_profile_id = Some(profile_id.clone());
            }
        }
    }
    Ok(names)
}

const PROFILE_SAMPLE_RATE: usize = 16_000;
const MAX_PROFILE_SAMPLES: usize = 30 * PROFILE_SAMPLE_RATE;

async fn load_profile_samples(
    ffmpeg: &Path,
    sources: &[SidecarSource],
    windows: &[FinalWindow],
    speaker_id: &str,
    cancelled: &AtomicBool,
) -> Result<Vec<f32>> {
    let mut samples = Vec::new();
    for window in windows
        .iter()
        .filter(|window| !window.is_overlap && window.speaker_id.as_deref() == Some(speaker_id))
    {
        check_cancelled_flag(cancelled)?;
        if samples.len() == MAX_PROFILE_SAMPLES {
            break;
        }
        if !window.start.is_finite() || !window.end.is_finite() {
            continue;
        }
        let start = window.start.max(0.0);
        let count = (((window.end - start).max(0.0) * PROFILE_SAMPLE_RATE as f64) as usize)
            .min(MAX_PROFILE_SAMPLES - samples.len());
        if count == 0 {
            continue;
        }
        let Some(source) = sources.iter().find(|source| source.kind == window.source) else {
            continue;
        };
        samples.extend(
            read_profile_window(ffmpeg, Path::new(&source.path), start, count, cancelled).await?,
        );
    }
    Ok(samples)
}

/// Seek to selected speech and retain at most the remaining 30-second budget.
async fn read_profile_window(
    ffmpeg: &Path,
    path: &Path,
    start: f64,
    sample_count: usize,
    cancelled: &AtomicBool,
) -> Result<Vec<f32>> {
    check_cancelled_flag(cancelled)?;
    let mut child = Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            &start.to_string(),
            "-i",
        ])
        .arg(path)
        .args([
            "-t",
            &(sample_count as f64 / PROFILE_SAMPLE_RATE as f64).to_string(),
            "-map",
            "0:a:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Could not start voice sample decoder")?;
    let byte_limit = sample_count * std::mem::size_of::<f32>();
    let mut stdout = child
        .stdout
        .take()
        .context("Voice sample decoder has no output")?
        .take((byte_limit + 4) as u64);
    let read = async {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).await?;
        if bytes.len() > byte_limit {
            // Stop even if a decoder emits more than the requested duration.
            child.kill().await?;
            bytes.truncate(byte_limit);
        } else if !child.wait().await?.success() {
            return Err(anyhow!("Could not decode selected voice samples"));
        }
        if bytes.len() % 4 != 0 {
            return Err(anyhow!("Voice sample output is incomplete"));
        }
        Ok(bytes
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()).clamp(-1.0, 1.0))
            .collect())
    };
    tokio::select! {
        result = tokio::time::timeout(std::time::Duration::from_secs(60), read) => {
            result.context("Voice sample decoding timed out")?
        }
        _ = async {
            loop {
                if cancelled.load(Ordering::SeqCst) { break; }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        } => Err(anyhow!("Final speaker refinement was cancelled")),
    }
}

fn assignment_coverage(windows: &[FinalWindow], live: &[Transcript]) -> f64 {
    coverage_bridging_pauses(windows, live, 0.0)
}

/// Enhance joins speech across short pauses so each recognizer input keeps
/// its context. Rows without word times then span those pauses, and speaker
/// analysis correctly finds no voice there. Count a pause no longer than
/// `bridge_seconds` between two analyzed ranges as covered. Uncovered speech
/// at a row's edges and longer holes still lower the coverage.
fn enhancement_coverage(windows: &[FinalWindow], rows: &[Transcript]) -> f64 {
    coverage_bridging_pauses(
        windows,
        rows,
        crate::audio::enhancement::CONTEXT_MAX_GAP_MS / 1000.0,
    )
}

fn coverage_bridging_pauses(
    windows: &[FinalWindow],
    live: &[Transcript],
    bridge_seconds: f64,
) -> f64 {
    if live.is_empty() {
        return (!windows.is_empty()) as u8 as f64;
    }
    let voiced: f64 = live
        .iter()
        .map(|transcript| {
            transcript.duration.unwrap_or_else(|| {
                transcript.audio_end_time.unwrap_or(0.0)
                    - transcript.audio_start_time.unwrap_or(0.0)
            })
        })
        .map(|duration| duration.max(0.0))
        .sum();
    if voiced <= 0.0 {
        return 0.0;
    }
    let covered: f64 = live
        .iter()
        .map(|transcript| {
            let start = transcript.audio_start_time.unwrap_or(0.0);
            let end = transcript.audio_end_time.unwrap_or(start);
            let mut ranges = windows
                .iter()
                .map(|window| (start.max(window.start), end.min(window.end)))
                .filter(|(start, end)| end > start)
                .collect::<Vec<_>>();
            ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut covered = 0.0;
            let mut cursor = start;
            let mut analyzed = false;
            for (range_start, range_end) in ranges {
                let from = if analyzed && range_start - cursor <= bridge_seconds {
                    cursor
                } else {
                    cursor.max(range_start)
                };
                covered += (range_end - from).max(0.0);
                cursor = cursor.max(range_end);
                analyzed = true;
            }
            covered
        })
        .sum();
    (covered / voiced).clamp(0.0, 1.0)
}

pub(crate) async fn load_transcripts(
    pool: &sqlx::SqlitePool,
    meeting_id: &str,
) -> Result<Vec<Transcript>> {
    Ok(sqlx::query_as::<_, Transcript>(
        "SELECT id, meeting_id, transcript, timestamp, summary, action_items, key_points,
                audio_start_time, audio_end_time, duration
         FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time, id",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await?)
}

async fn load_core_backup(
    pool: &sqlx::SqlitePool,
    meeting_id: &str,
) -> Result<Vec<CoreTranscriptBackup>> {
    Ok(sqlx::query_as::<_, CoreTranscriptBackup>(
        "SELECT id, meeting_id, transcript, timestamp, summary, action_items, key_points,
                audio_start_time, audio_end_time, duration, speaker
         FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time, id",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await?)
}

#[allow(clippy::too_many_arguments)]
async fn publish_labels_atomically(
    core_pool: &sqlx::SqlitePool,
    feature_pool: &sqlx::SqlitePool,
    meeting_id: &str,
    run_id: &str,
    windows: &[FinalWindow],
    transcripts: &[FinalTranscript],
    original_transcripts: &[Transcript],
    quality_flags: &[String],
    coverage: f64,
    success_rate: f64,
) -> Result<()> {
    // Abort if another transcript operation changed the meeting while analysis ran.
    // This function never writes to the core transcript database.
    let current = load_transcripts(core_pool, meeting_id).await?;
    if serde_json::to_string(&current)? != serde_json::to_string(original_transcripts)? {
        return Err(anyhow!(
            "The transcript changed during speaker analysis. Run speaker identification again."
        ));
    }
    let mut feature_connection = feature_pool.acquire().await?;
    let mut feature_transaction = feature_connection.begin().await?;
    write_speaker_rows(
        &mut feature_transaction,
        "main",
        meeting_id,
        run_id,
        windows,
        transcripts,
    )
    .await?;
    finish_speaker_run(
        &mut feature_transaction,
        "main",
        meeting_id,
        run_id,
        quality_flags,
        coverage,
        success_rate,
    )
    .await?;
    feature_transaction.commit().await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn write_speaker_rows(
    connection: &mut sqlx::SqliteConnection,
    schema: &str,
    meeting_id: &str,
    run_id: &str,
    windows: &[FinalWindow],
    transcripts: &[FinalTranscript],
) -> Result<()> {
    assert!(matches!(schema, "main" | "speaker_feature"));
    sqlx::query(&format!(
        "DELETE FROM {schema}.speaker_segments WHERE meeting_id = ?"
    ))
    .bind(meeting_id)
    .execute(&mut *connection)
    .await?;
    for window in windows {
        sqlx::query(&format!(
            "INSERT INTO {schema}.speaker_segments (
                id, meeting_id, source, start_time, end_time, speaker_id, speaker_label,
                speaker_profile_id, confidence, is_overlap, diarization_status,
                diarization_method, candidate_speaker_ids
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'final',
                       'fluid_audio_offline_0.12.4', ?)"
        ))
        .bind(format!("speaker-segment-{}", Uuid::new_v4()))
        .bind(meeting_id)
        .bind(&window.source)
        .bind(window.start)
        .bind(window.end)
        .bind(&window.speaker_id)
        .bind(if window.speaker_id.is_none() {
            Some("Multiple speakers")
        } else {
            None::<&str>
        })
        .bind(&window.speaker_profile_id)
        .bind(window.confidence)
        .bind(window.is_overlap as i64)
        .bind(serde_json::to_string(&window.candidate_speaker_ids)?)
        .execute(&mut *connection)
        .await?;
    }
    sqlx::query(&format!(
        "DELETE FROM {schema}.transcript_speakers WHERE meeting_id = ?"
    ))
    .bind(meeting_id)
    .execute(&mut *connection)
    .await?;
    for transcript in transcripts {
        sqlx::query(&format!(
            "INSERT INTO {schema}.transcript_speakers (
                transcript_id, meeting_id, audio_start_time, audio_end_time,
                speaker_id, speaker_label, speaker_profile_id, speaker_source,
                speaker_color, is_overlap, candidate_speaker_ids,
                diarization_status, diarization_method, diarization_confidence,
                run_id, published
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'final',
                       'fluid_audio_offline_0.12.4', ?, ?, 1)"
        ))
        .bind(&transcript.id)
        .bind(meeting_id)
        .bind(transcript.start)
        .bind(transcript.end)
        .bind(&transcript.speaker_id)
        .bind(&transcript.speaker_label)
        .bind(&transcript.speaker_profile_id)
        .bind(&transcript.source)
        .bind(if transcript.is_overlap {
            "#f97316"
        } else {
            "#3b82f6"
        })
        .bind(transcript.is_overlap as i64)
        .bind(serde_json::to_string(&transcript.candidates)?)
        .bind(transcript.confidence)
        .bind(run_id)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

async fn finish_speaker_run(
    connection: &mut sqlx::SqliteConnection,
    schema: &str,
    meeting_id: &str,
    run_id: &str,
    quality_flags: &[String],
    coverage: f64,
    success_rate: f64,
) -> Result<()> {
    assert!(matches!(schema, "main" | "speaker_feature"));
    sqlx::query(&format!(
        "UPDATE {schema}.diarization_runs SET status = 'applied', progress = 100,
            assigned_coverage = ?, transcription_success_rate = ?, completed_at = CURRENT_TIMESTAMP
         WHERE id = ?"
    ))
    .bind(coverage)
    .bind(success_rate)
    .bind(run_id)
    .execute(&mut *connection)
    .await?;
    sqlx::query(&format!(
        "INSERT INTO {schema}.meeting_diarization_status (
            meeting_id, enabled, live_enabled, post_call_enabled, current_status,
            quality_flags, run_id, progress, method, assigned_coverage,
            transcription_success_rate, processed_at, updated_at
         ) VALUES (?, 1, 1, 1, 'completed', ?, ?, 100, 'fluid_audio_offline_0.12.4',
                   ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)
         ON CONFLICT(meeting_id) DO UPDATE SET
            current_status = 'completed', quality_flags = excluded.quality_flags,
            run_id = excluded.run_id, progress = 100, method = excluded.method,
            failure_reason = NULL, assigned_coverage = excluded.assigned_coverage,
            transcription_success_rate = excluded.transcription_success_rate,
            processed_at = CURRENT_TIMESTAMP, updated_at = CURRENT_TIMESTAMP"
    ))
    .bind(meeting_id)
    .bind(serde_json::to_string(quality_flags)?)
    .bind(run_id)
    .bind(coverage)
    .bind(success_rate)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

async fn set_status(
    pool: &sqlx::SqlitePool,
    meeting_id: &str,
    run_id: &str,
    status: &str,
    progress: i64,
    failure_reason: Option<&str>,
    quality_flags: &[String],
    coverage: Option<f64>,
    success_rate: Option<f64>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO meeting_diarization_status (
            meeting_id, enabled, live_enabled, post_call_enabled, current_status,
            quality_flags, run_id, progress, method, failure_reason,
            assigned_coverage, transcription_success_rate, updated_at
         ) VALUES (?, 1, 1, 1, ?, ?, ?, ?, 'fluid_audio_offline_0.12.4', ?, ?, ?, CURRENT_TIMESTAMP)
         ON CONFLICT(meeting_id) DO UPDATE SET
            current_status = excluded.current_status, quality_flags = excluded.quality_flags,
            run_id = excluded.run_id, progress = excluded.progress, method = excluded.method,
            failure_reason = excluded.failure_reason,
            assigned_coverage = excluded.assigned_coverage,
            transcription_success_rate = excluded.transcription_success_rate,
            updated_at = CURRENT_TIMESTAMP",
    )
    .bind(meeting_id)
    .bind(status)
    .bind(serde_json::to_string(quality_flags)?)
    .bind(run_id)
    .bind(progress)
    .bind(failure_reason)
    .bind(coverage)
    .bind(success_rate)
    .execute(pool)
    .await?;
    Ok(())
}

fn emit_progress<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    status: &str,
    progress: u32,
    error: Option<String>,
) {
    let _ = app.emit(
        "diarization-progress",
        serde_json::json!({
            "meetingId": meeting_id,
            "status": status,
            "progress": progress,
            "error": error,
        }),
    );
}

fn check_cancelled() -> Result<()> {
    check_cancelled_flag(&CANCEL_REQUESTED)
}

fn check_cancelled_flag(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::SeqCst) {
        Err(anyhow!("Final speaker refinement was cancelled"))
    } else {
        Ok(())
    }
}

fn hash_json(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

#[derive(sqlx::FromRow)]
struct InterruptedRun {
    id: String,
    meeting_id: String,
    #[allow(dead_code)]
    transcript_backup: String,
    proposed_transcripts: String,
    proposed_speaker_metadata: String,
    live_rows_hash: String,
    final_rows_hash: String,
    quality_flags: Option<String>,
    assigned_coverage: Option<f64>,
    transcription_success_rate: Option<f64>,
}

/// Reconcile the only cross-database transition before transcript UI data is
/// served. The core database is compared with both staged hashes; no guess is
/// made when neither hash matches.
pub async fn reconcile_interrupted_runs(
    core_pool: &sqlx::SqlitePool,
    feature_pool: &sqlx::SqlitePool,
) -> Result<()> {
    crate::audio::enhancement::reconcile_publications(core_pool, feature_pool).await?;
    let prepared: Vec<(String, String)> =
        sqlx::query_as("SELECT id, meeting_id FROM diarization_runs WHERE status = 'prepared'")
            .fetch_all(feature_pool)
            .await?;
    for (run_id, meeting_id) in prepared {
        if !is_current_recovery_run(feature_pool, &meeting_id, &run_id).await? {
            mark_stale_run(feature_pool, &run_id).await?;
            continue;
        }
        sqlx::query(
            "UPDATE diarization_runs SET status = 'fallback_to_live',
                error = 'Interrupted before transcript apply',
                completed_at = CURRENT_TIMESTAMP WHERE id = ?",
        )
        .bind(&run_id)
        .execute(feature_pool)
        .await?;
        set_status(
            feature_pool,
            &meeting_id,
            &run_id,
            "fallback_to_live",
            100,
            Some("Final speaker refinement was interrupted; the live transcript was retained."),
            &[],
            None,
            None,
        )
        .await?;
    }

    let runs = sqlx::query_as::<_, InterruptedRun>(
        "SELECT id, meeting_id, transcript_backup, proposed_transcripts,
                proposed_speaker_metadata, live_rows_hash, final_rows_hash,
                quality_flags, assigned_coverage, transcription_success_rate
         FROM diarization_runs
         WHERE status IN ('applying', 'recovery_required', 'fallback_to_live', 'failed')
           AND transcript_backup IS NOT NULL
           AND proposed_transcripts IS NOT NULL
           AND proposed_speaker_metadata IS NOT NULL
           AND live_rows_hash IS NOT NULL
           AND final_rows_hash IS NOT NULL",
    )
    .fetch_all(feature_pool)
    .await?;

    for run in runs {
        if !is_current_recovery_run(feature_pool, &run.meeting_id, &run.id).await? {
            mark_stale_run(feature_pool, &run.id).await?;
            continue;
        }
        let actual = load_core_backup(core_pool, &run.meeting_id).await?;
        let actual_hash = hash_json(&serde_json::to_string(&actual)?);
        if actual_hash == run.final_rows_hash {
            let manual_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM transcript_speakers WHERE meeting_id = ? AND published = 1 AND diarization_method = 'manual'",
            ).bind(&run.meeting_id).fetch_one(feature_pool).await?;
            if manual_count > 0 {
                mark_stale_run(feature_pool, &run.id).await?;
                set_status(feature_pool, &run.meeting_id, &run.id, "needs_review", 100,
                    Some("Manual speaker corrections were retained. Run speaker identification again only if you want to replace them."),
                    &[], None, None).await?;
                continue;
            }
            let transcripts: Vec<FinalTranscript> =
                serde_json::from_str(&run.proposed_transcripts)?;
            let windows: Vec<FinalWindow> = serde_json::from_str(&run.proposed_speaker_metadata)?;
            publish_recovered_metadata(feature_pool, &run, &windows, &transcripts).await?;
        } else if actual_hash == run.live_rows_hash {
            sqlx::query(
                "UPDATE diarization_runs SET status = 'fallback_to_live',
                    error = 'Interrupted before core transcript replacement',
                    final_rows_hash = NULL, completed_at = CURRENT_TIMESTAMP WHERE id = ?",
            )
            .bind(&run.id)
            .execute(feature_pool)
            .await?;
            set_status(
                feature_pool,
                &run.meeting_id,
                &run.id,
                "fallback_to_live",
                100,
                Some("Final speaker refinement was interrupted; the live transcript was retained."),
                &quality_flags_from_json(run.quality_flags.as_deref()),
                None,
                None,
            )
            .await?;
        } else {
            // A later edit or retranscription can legitimately match neither old hash.
            // Keep current text and retain the backup for explicit recovery.
            sqlx::query(
                "UPDATE diarization_runs SET status = 'needs_review',
                    error = 'Current transcript differs from both staged versions; current text retained',
                    completed_at = CURRENT_TIMESTAMP WHERE id = ?",
            )
            .bind(&run.id)
            .execute(feature_pool)
            .await?;
            set_status(
                feature_pool, &run.meeting_id, &run.id, "needs_review", 100,
                Some("An older speaker update does not match the current transcript. Current text was retained; identify speakers again to update labels."),
                &quality_flags_from_json(run.quality_flags.as_deref()), None, None,
            ).await?;
        }
    }
    Ok(())
}

async fn is_current_recovery_run(
    pool: &sqlx::SqlitePool,
    meeting_id: &str,
    run_id: &str,
) -> Result<bool> {
    let current: Option<String> =
        sqlx::query_scalar("SELECT run_id FROM meeting_diarization_status WHERE meeting_id = ?")
            .bind(meeting_id)
            .fetch_optional(pool)
            .await?
            .flatten();
    if let Some(current) = current {
        return Ok(current == run_id);
    }
    let latest: Option<String> = sqlx::query_scalar(
        "SELECT id FROM diarization_runs WHERE meeting_id = ? ORDER BY started_at DESC, rowid DESC LIMIT 1",
    ).bind(meeting_id).fetch_optional(pool).await?;
    Ok(latest.as_deref() == Some(run_id))
}

async fn mark_stale_run(pool: &sqlx::SqlitePool, run_id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE diarization_runs SET status = 'needs_review',
        error = 'A newer run or manual correction takes precedence; current data retained',
        completed_at = CURRENT_TIMESTAMP WHERE id = ?",
    )
    .bind(run_id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn publish_recovered_metadata(
    pool: &sqlx::SqlitePool,
    run: &InterruptedRun,
    windows: &[FinalWindow],
    transcripts: &[FinalTranscript],
) -> Result<()> {
    let mut transaction = pool.begin().await?;
    sqlx::query("DELETE FROM speaker_segments WHERE meeting_id = ?")
        .bind(&run.meeting_id)
        .execute(&mut *transaction)
        .await?;
    for window in windows {
        sqlx::query(
            "INSERT INTO speaker_segments (
                id, meeting_id, source, start_time, end_time, speaker_id,
                speaker_profile_id, confidence, is_overlap, diarization_status,
                diarization_method, candidate_speaker_ids
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'final',
                       'fluid_audio_offline_0.12.4', ?)",
        )
        .bind(format!("speaker-segment-{}", Uuid::new_v4()))
        .bind(&run.meeting_id)
        .bind(&window.source)
        .bind(window.start)
        .bind(window.end)
        .bind(&window.speaker_id)
        .bind(&window.speaker_profile_id)
        .bind(window.confidence)
        .bind(window.is_overlap as i64)
        .bind(serde_json::to_string(&window.candidate_speaker_ids)?)
        .execute(&mut *transaction)
        .await?;
    }
    sqlx::query("DELETE FROM transcript_speakers WHERE meeting_id = ?")
        .bind(&run.meeting_id)
        .execute(&mut *transaction)
        .await?;
    for transcript in transcripts {
        sqlx::query(
            "INSERT INTO transcript_speakers (
                transcript_id, meeting_id, audio_start_time, audio_end_time, speaker_id,
                speaker_label, speaker_profile_id, speaker_source, speaker_color, is_overlap,
                candidate_speaker_ids, diarization_status, diarization_method,
                diarization_confidence, run_id, published
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'final',
                       'fluid_audio_offline_0.12.4', ?, ?, 1)",
        )
        .bind(&transcript.id)
        .bind(&run.meeting_id)
        .bind(transcript.start)
        .bind(transcript.end)
        .bind(&transcript.speaker_id)
        .bind(&transcript.speaker_label)
        .bind(&transcript.speaker_profile_id)
        .bind(&transcript.source)
        .bind(if transcript.is_overlap {
            "#f97316"
        } else {
            "#3b82f6"
        })
        .bind(transcript.is_overlap as i64)
        .bind(serde_json::to_string(&transcript.candidates)?)
        .bind(transcript.confidence)
        .bind(&run.id)
        .execute(&mut *transaction)
        .await?;
    }
    sqlx::query(
        "UPDATE diarization_runs SET status = 'applied', progress = 100,
            completed_at = CURRENT_TIMESTAMP WHERE id = ?",
    )
    .bind(&run.id)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    set_status(
        pool,
        &run.meeting_id,
        &run.id,
        "completed",
        100,
        None,
        &quality_flags_from_json(run.quality_flags.as_deref()),
        run.assigned_coverage,
        run.transcription_success_rate,
    )
    .await
}

fn quality_flags_from_json(value: Option<&str>) -> Vec<String> {
    value
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default()
}
