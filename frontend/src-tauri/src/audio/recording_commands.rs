use anyhow::Result;
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::task::JoinHandle;

use super::{
    recording_manager::{RecordingStartError, RecordingStopOutcome},
    device_from_id,
    DeviceType,
    default_input_device,
    default_output_device,
    RecordingManager,
};
use super::device_monitor::{DeviceEvent, DeviceMonitorType};
#[cfg(target_os = "linux")]
use super::capture::pulse_enumerator::PulseListError;
#[cfg(target_os = "linux")]
use super::devices::AudioDevice;
#[cfg(target_os = "linux")]
use super::stream::LinuxStreamKind;
#[cfg(target_os = "linux")]
use super::devices::discovery::linux_device_query;

use super::common::{unload_shared_engine, BatchEngine};
use super::transcription::{self, reset_speech_detected_flag};

use super::transcription::TranscriptUpdate;

static IS_RECORDING: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
static START_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(target_os = "linux")]
static START_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// True for the whole `stop_recording` tail (manager taken -> `recording-stopped`
/// emitted). `IS_RECORDING` must stay true through the tail — the frontend polls
/// it to keep the stop UI up — so the mic-disconnect fallback checks this flag
/// too, otherwise a fallback queued before Stop retries against a taken manager
/// and surfaces a spurious "Microphone fallback failed" toast.
static IS_RECORDING_STOPPING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitBlockState {
    Ready,
    Recording,
    Saving,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveCompletionAction {
    KeepRunning,
    ExitNow,
}

struct PendingSavesState {
    tokens: Vec<String>,
    quit_after_save: bool,
}

impl PendingSavesState {
    const fn new() -> Self {
        Self {
            tokens: Vec::new(),
            quit_after_save: false,
        }
    }
}

struct PendingRecordingSaves(Mutex<PendingSavesState>);

impl Default for PendingRecordingSaves {
    fn default() -> Self {
        Self(Mutex::new(PendingSavesState::new()))
    }
}

#[cfg(test)]
mod pending_save_tests {
    use super::{PendingRecordingSaves, SaveCompletionAction};

    #[test]
    fn a_stop_holds_exit_until_its_frontend_save_finishes() {
        let saves = PendingRecordingSaves::default();
        assert!(!saves.has_pending());
        let old = saves.begin();
        let current = saves.begin();
        assert_ne!(old, current);
        assert_eq!(saves.finish(&old, true, false), SaveCompletionAction::KeepRunning);
        assert!(saves.has_pending());
        assert_eq!(saves.finish(&old, true, false), SaveCompletionAction::KeepRunning);
        assert!(saves.has_pending(), "an old acknowledgement cannot release a later save");
        assert_eq!(saves.finish(&current, true, false), SaveCompletionAction::KeepRunning);
        assert!(!saves.has_pending());
    }

    #[test]
    fn a_failed_completion_releases_its_token_and_keeps_other_saves_blocked() {
        let saves = PendingRecordingSaves::default();
        let failed = saves.begin();
        let current = saves.begin();
        saves.request_quit_after_save();
        let result = saves.send_completion(&failed, || Err("Event delivery failed".into()));
        assert_eq!(result, Err("Event delivery failed".into()));
        assert!(saves.has_pending(), "a failed event must not release a different save");
        assert_eq!(
            saves.finish(&current, true, false),
            SaveCompletionAction::KeepRunning,
            "a failed event must cancel a pending quit"
        );
        assert!(!saves.has_pending(), "the failed event must not leave its own token pending");
    }

    #[test]
    fn a_successful_completion_keeps_exit_blocked_until_the_frontend_acknowledges() {
        let saves = PendingRecordingSaves::default();
        let token = saves.begin();
        let delivered = std::cell::Cell::new(false);
        saves.send_completion(&token, || {
            delivered.set(true);
            Ok(())
        }).unwrap();
        assert!(delivered.get());
        assert!(saves.has_pending());
        assert_eq!(saves.finish(&token, true, false), SaveCompletionAction::KeepRunning);
        assert!(!saves.has_pending());
    }

    #[test]
    fn pending_quit_exits_only_after_the_last_save_succeeds_and_nothing_blocks() {
        let saves = PendingRecordingSaves::default();
        let first = saves.begin();
        let second = saves.begin();
        saves.request_quit_after_save();
        assert_eq!(saves.finish(&first, true, false), SaveCompletionAction::KeepRunning);
        assert_eq!(
            saves.finish(&second, true, true),
            SaveCompletionAction::KeepRunning,
            "active recording or stopping state must keep exit blocked"
        );
        let third = saves.begin();
        saves.request_quit_after_save();
        assert_eq!(saves.finish(&third, true, false), SaveCompletionAction::ExitNow);
        assert!(!saves.take_ready_quit(false), "exit signal must be consumed once");
    }

    #[test]
    fn failed_save_cancels_pending_quit_and_releases_token() {
        let saves = PendingRecordingSaves::default();
        let token = saves.begin();
        saves.request_quit_after_save();
        assert_eq!(saves.finish(&token, false, false), SaveCompletionAction::KeepRunning);
        assert!(!saves.has_pending());
        assert!(!saves.take_ready_quit(false));
    }

    #[test]
    fn take_ready_quit_waits_until_no_saves_or_recordings_remain() {
        let saves = PendingRecordingSaves::default();
        saves.request_quit_after_save();
        let token = saves.begin();
        assert!(!saves.take_ready_quit(false));
        assert!(!saves.take_ready_quit(true));
        saves.finish(&token, true, true);
        assert!(!saves.take_ready_quit(true));
        saves.request_quit_after_save();
        assert!(saves.take_ready_quit(false));
    }
}

impl PendingRecordingSaves {
    fn begin(&self) -> String {
        let token = uuid::Uuid::new_v4().to_string();
        self.0.lock().unwrap().tokens.push(token.clone());
        token
    }

    fn finish(
        &self,
        token: &str,
        save_succeeded: bool,
        still_blocking: bool,
    ) -> SaveCompletionAction {
        let mut state = self.0.lock().unwrap();
        state.tokens.retain(|pending| pending != token);
        if !save_succeeded {
            state.quit_after_save = false;
            return SaveCompletionAction::KeepRunning;
        }
        if state.quit_after_save && state.tokens.is_empty() && !still_blocking {
            state.quit_after_save = false;
            SaveCompletionAction::ExitNow
        } else {
            SaveCompletionAction::KeepRunning
        }
    }

    fn has_pending(&self) -> bool {
        !self.0.lock().unwrap().tokens.is_empty()
    }

    fn request_quit_after_save(&self) {
        self.0.lock().unwrap().quit_after_save = true;
    }

    fn cancel_pending_quit(&self) {
        self.0.lock().unwrap().quit_after_save = false;
    }

    fn take_ready_quit(&self, still_blocking: bool) -> bool {
        let mut state = self.0.lock().unwrap();
        if state.quit_after_save && state.tokens.is_empty() && !still_blocking {
            state.quit_after_save = false;
            true
        } else {
            false
        }
    }

    fn send_completion(
        &self,
        token: &str,
        send: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        send().map_err(|error| {
            self.finish(token, false, true);
            error
        })
    }
}

static PENDING_RECORDING_SAVES: PendingRecordingSaves =
    PendingRecordingSaves(Mutex::new(PendingSavesState::new()));

pub(crate) fn exit_block_state() -> ExitBlockState {
    if IS_RECORDING_STOPPING.load(Ordering::SeqCst) || PENDING_RECORDING_SAVES.has_pending() {
        ExitBlockState::Saving
    } else if IS_RECORDING.load(Ordering::SeqCst) {
        ExitBlockState::Recording
    } else {
        ExitBlockState::Ready
    }
}

pub(crate) fn request_quit_after_save() {
    PENDING_RECORDING_SAVES.request_quit_after_save();
}

pub(crate) fn cancel_pending_quit() {
    PENDING_RECORDING_SAVES.cancel_pending_quit();
}

pub(crate) fn take_ready_quit() -> bool {
    let still_blocking =
        IS_RECORDING.load(Ordering::SeqCst) || IS_RECORDING_STOPPING.load(Ordering::SeqCst);
    PENDING_RECORDING_SAVES.take_ready_quit(still_blocking)
}

#[tauri::command]
pub fn complete_recording_save<R: Runtime>(
    app: AppHandle<R>,
    save_token: String,
    save_succeeded: Option<bool>,
) {
    let still_blocking =
        IS_RECORDING.load(Ordering::SeqCst) || IS_RECORDING_STOPPING.load(Ordering::SeqCst);
    let action =
        PENDING_RECORDING_SAVES.finish(&save_token, save_succeeded.unwrap_or(true), still_blocking);
    if action == SaveCompletionAction::ExitNow {
        info!("Pending recording save completed; exiting as requested");
        app.exit(0);
    }
}

/// Recording is live and not being torn down — the only state in which the
/// mic-disconnect fallback should run or report.
fn recording_live() -> bool {
    IS_RECORDING.load(Ordering::SeqCst) && !IS_RECORDING_STOPPING.load(Ordering::SeqCst)
}

/// Recording is live AND the global manager is still the session `s` belongs to.
/// Used by the mic-disconnect fallback to refuse acting on a *later* recording
/// after a Stop/Start swapped the manager out from under an in-flight task.
///
/// NOTE: this locks `RECORDING_MANAGER`. Never call it while already holding
/// that lock (e.g. inside a `RECORDING_MANAGER.lock()` scope) — the std Mutex
/// is non-reentrant and it would self-deadlock. All current callers invoke it
/// outside any held lock; keep it that way.
fn session_live(s: &Arc<super::RecordingState>) -> bool {
    recording_live()
        && RECORDING_MANAGER
            .lock()
            .unwrap()
            .as_ref()
            .map_or(false, |m| Arc::ptr_eq(m.get_state(), s))
}

/// Result of a stop request, sent to the frontend as snake_case text. Only
/// `Stopped` owns the stop and may trigger post-processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    Stopped,
    AlreadyStopping,
    NotActive,
}

/// Guard for exclusive ownership of a stop or a device swap. Sets the flag on
/// acquisition and clears it on Drop, including during unwind. A failed stop cannot
/// leave the flag set and disable microphone recovery for later recordings.
///
/// This unwind-clears behaviour depends on `panic = "unwind"` (the default).
/// If a release profile ever sets `panic = "abort"`, Drop won't run on panic
/// and the stuck-flag failure mode returns — add a start-time reset then.
struct FlagGuard<'a> {
    flag: &'a AtomicBool,
}
impl<'a> FlagGuard<'a> {
    /// Acquire ownership only if nothing else already owns the flag.
    fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self { flag })
    }
}
impl Drop for FlagGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// Mark the recording live and reset the per-session flags.
fn finalize_recording_start() {
    cancel_pending_quit();
    IS_RECORDING.store(true, Ordering::SeqCst);
    MIC_FALLBACK_FAILED_ATTEMPTS.store(0, Ordering::SeqCst); // fresh mic-recovery budget per session
    reset_speech_detected_flag(); // reset speech-detected emit latch for the new session
}

// Global recording manager and transcription task to keep them alive during recording
static RECORDING_MANAGER: Mutex<Option<RecordingManager>> = Mutex::new(None);
static TRANSCRIPTION_TASK: Mutex<Option<JoinHandle<Result<(), String>>>> = Mutex::new(None);

static TRANSCRIPT_LISTENER_ID: Mutex<Option<tauri::EventId>> = Mutex::new(None);

const TRANSCRIPTION_RUNTIME_START_ERROR_CODE: &str =
    "TRANSCRIPTION_RUNTIME_INITIALIZATION_FAILED";
const TRANSCRIPTION_RUNTIME_USER_MESSAGE: &str = "Speech recognition could not initialize. Restart Meetily. If the problem continues, repair or reinstall the app.";

#[derive(Debug, Deserialize)]
pub struct RecordingArgs {
    pub save_path: String,
}

fn map_recording_start_error<R: Runtime>(
    app: &AppHandle<R>,
    error: RecordingStartError,
) -> String {
    match error {
        RecordingStartError::TranscriptionRuntime(source) => {
            error!("Failed to initialize speech recognition: {source:#}");
            let error = RecordingStartError::TranscriptionRuntime(source);
            if let Err(emit_error) = app.emit("transcription-error", serde_json::json!({
                "error": error.to_string(),
                "userMessage": TRANSCRIPTION_RUNTIME_USER_MESSAGE,
                "actionable": false,
                "phase": "startup"
            })) {
                error!("Failed to emit transcription runtime startup error: {emit_error}");
            }
            TRANSCRIPTION_RUNTIME_START_ERROR_CODE.to_string()
        }
        RecordingStartError::Other(error) => format!("Failed to start recording: {error:#}"),
    }
}

/// Resolve the microphone to record with: requested device (if it actually
/// enumerates) → system default → none (system-audio-only recording).
///
/// The device picker has no "no microphone" option: choosing "Default
/// Microphone" sends `None`, so `None` here means "use the system default",
/// NOT "record without a mic". A specifically-requested mic that isn't in
/// cpal's current enumeration (a stale saved device, or a Continuity
/// "iPhone Microphone" that isn't available right now) is downgraded to the
/// system default — the same `default_input_device()` helper the
/// mid-recording disconnect path uses — so start never hard-fails with
/// "Device not found".
///
/// Emits at most one event per call:
/// - `mic-device-switched` — a specific mic was requested but unavailable,
///   and we fell back to the default (reuses the existing frontend listener).
/// - `mic-unavailable` — no usable mic at all; recording proceeds with
///   system audio only. If system audio is also unavailable, start_streams'
///   own guard reports it.
/// Resolving `None` to the default is the user's actual choice, so it's silent.
///
/// ponytail: sync pre-flight substitution (matches Pro), not catch-and-retry —
/// stream.rs keeps its hard-fail as the last line of defense. cpal calls
/// block briefly either way.
fn resolve_mic_or_default<R: Runtime>(
    app: &AppHandle<R>,
    requested_name: Option<&str>,
) -> Option<Arc<super::AudioDevice>> {
    let requested_specific = requested_name.is_some();

    match choose_microphone(requested_name, microphone_enumerated, default_input_device) {
        MicChoice::Requested(device) => {
            info!("✅ Using requested microphone: '{}'", device.name);
            Some(Arc::new(device))
        }
        MicChoice::Default(device) => {
            info!("✅ Using default microphone: '{}'", device.name);
            if requested_specific && !cfg!(target_os = "linux") {
                // Tell the user their selected mic wasn't available and which
                // mic is actually recording. Reuses the mic-device-switched
                // listener the disconnect path wires up.
                let _ = app.emit(
                    "mic-device-switched",
                    serde_json::json!({ "device_name": device.name, "device_label": device.label.clone().unwrap_or_else(|| super::devices::device_label(&device.name)) }),
                );
            }
            Some(Arc::new(device))
        }
        MicChoice::Unavailable(e) => {
            warn!("❌ No microphone available: {} — recording system audio only", e);
            let _ = app.emit("mic-unavailable", serde_json::json!({}));
            None
        }
    }
}

enum MicChoice {
    Requested(super::AudioDevice),
    Default(super::AudioDevice),
    Unavailable(anyhow::Error),
}

/// Pure decision core of `resolve_mic_or_default`. The requested value is the
/// exact device ID the picker sent (or the saved preference), never a
/// "<name> (input)" form.
fn choose_microphone(
    requested_id: Option<&str>,
    is_enumerated: impl FnOnce(&super::AudioDevice) -> bool,
    default_device: impl FnOnce() -> Result<super::AudioDevice>,
) -> MicChoice {
    if let Some(id) = requested_id {
        match device_from_id(id, DeviceType::Input) {
            Ok(device) => {
                if is_enumerated(&device) {
                    return MicChoice::Requested(device);
                }
                warn!(
                    "⚠️ Requested mic '{}' not enumerated — falling back to system default",
                    device.name
                );
            }
            Err(e) => {
                warn!(
                    "⚠️ Requested mic '{}' not available: {} — falling back to system default",
                    id, e
                );
            }
        }
    }

    match default_device() {
        Ok(device) => MicChoice::Default(device),
        Err(e) => MicChoice::Unavailable(e),
    }
}

fn microphone_enumerated(device: &super::AudioDevice) -> bool {
    use cpal::traits::{DeviceTrait, HostTrait};

    let cpal_has = || {
        #[cfg(target_os = "linux")]
        let _guard = super::devices::platform::linux::ALSA_GLOBAL_LOCK
            .lock().unwrap_or_else(|e| e.into_inner());
        cpal::default_host()
            .input_devices()
            .map(|mut it| it.any(|d| d.name().map(|n| n == device.name).unwrap_or(false)))
            .unwrap_or(false)
    };

    #[cfg(target_os = "linux")]
    {
        match super::capture::list_pulse_sources() {
            Ok(sources) => sources.iter().any(|s| s.source_name == device.name),
            // Unknown inventory is not evidence the selected mic disappeared; native open validates the ID.
            Err(e) if e.is::<PulseListError>() => true,
            Err(_) => cpal_has(),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        cpal_has()
    }
}

/// System-audio analog of `resolve_mic_or_default`: `Some(id)` -> that exact
/// device; `None` ("Default System Audio" in the UI) -> default output. Returns
/// `None` only when no output device exists — system audio is optional,
/// mic-only recording proceeds.
///
/// ponytail: no cpal enumeration check (unlike the mic helper) — Linux system
/// devices are Pulse/ALSA monitor *inputs* tagged Output, so output_devices()
/// would false-negative them. stream.rs still hard-fails on a missing device.
fn resolve_system_for_start<R: Runtime>(app: &AppHandle<R>, requested: Option<&str>) -> Option<Arc<super::AudioDevice>> {
    #[cfg(not(target_os = "linux"))]
    { let _ = app; resolve_system_or_default(requested) }
    #[cfg(target_os = "linux")]
    {
        if let Some(id) = requested {
            if super::capture::find_sink_by_name(id).is_ok() {
                return Some(Arc::new(super::AudioDevice::new(id.into(), DeviceType::Output)));
            }
        }
        match default_output_device() {
            Ok(device) => {
                // Success is announced only after the capture worker is ready.
                Some(Arc::new(device))
            }
            Err(e) => {
                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": e.to_string()}));
                None
            }
        }
    }
}

#[cfg(target_os = "linux")]
async fn resolve_linux_devices_for_start<R: Runtime>(
    app: &AppHandle<R>, mic: Option<&str>, system: Option<&str>,
) -> Result<(Option<Arc<AudioDevice>>, Option<Arc<AudioDevice>>), String> {
    let (app, mic, system) = (app.clone(), mic.map(str::to_owned), system.map(str::to_owned));
    linux_device_query(move || Ok((
        resolve_mic_or_default(&app, mic.as_deref()),
        resolve_system_for_start(&app, system.as_deref()),
    ))).await.map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
async fn linux_default_device(microphone: bool) -> Result<AudioDevice> {
    linux_device_query(move || if microphone { default_input_device() } else { default_output_device() }).await
}

fn resolve_system_or_default(requested_id: Option<&str>) -> Option<Arc<super::AudioDevice>> {
    choose_system(requested_id, default_output_device).map(Arc::new)
}

fn choose_system(
    requested_id: Option<&str>,
    default_device: impl FnOnce() -> Result<super::AudioDevice>,
) -> Option<super::AudioDevice> {
    if let Some(id) = requested_id {
        match device_from_id(id, DeviceType::Output) {
            Ok(device) => {
                info!("✅ Using requested system audio: '{}'", device.name);
                return Some(device);
            }
            Err(e) => warn!(
                "⚠️ Requested system audio '{}' not available: {} — falling back to system default",
                id, e
            ),
        }
    }

    match default_device() {
        Ok(device) => {
            info!("✅ Using default system audio: '{}'", device.name);
            Some(device)
        }
        Err(e) => {
            warn!("⚠️ No system audio available: {} — recording will continue with microphone only", e);
            None
        }
    }
}

/// Wake idle audio hardware before checking microphone callbacks, and finish
/// validation before creating any recording resources.
#[cfg(target_os = "macos")]
async fn prepare_audio_for_recording(
    system_device: Option<&super::AudioDevice>,
) -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let wake_name = system_device
        .map(|s| s.name.clone())
        .or_else(|| {
            cpal::default_host()
                .default_output_device()
                .and_then(|d| d.name().ok())
        });
    if let Some(name) = wake_name {
        if let Err(e) = super::recording_manager::wake_audio_connection(&name).await {
            warn!("[AUDIO_WAKE] Wake failed: {} — proceeding anyway", e);
        }
    }

    if let Err(e) = super::devices::verify_microphone_access().await {
        error!("Microphone access verification failed: {}", e);
        return Err(format!("Microphone access required: {}", e));
    }
    Ok(())
}

/// Start recording with the saved devices and an optional meeting name
pub async fn start_recording_with_meeting_name<R: Runtime>(
    app: AppHandle<R>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    start_recording_and_refresh_tray(app, None, meeting_name).await
}

/// Start recording with specific devices and optional meeting name
pub async fn start_recording_with_devices_and_meeting<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    start_recording_and_refresh_tray(app, Some((mic_device_name, system_device_name)), meeting_name).await
}

/// The tray shows "Starting Recording..." before a start, so every failure must refresh it.
async fn start_recording_and_refresh_tray<R: Runtime>(
    app: AppHandle<R>,
    requested_devices: Option<(Option<String>, Option<String>)>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    let result = start_recording_session(app.clone(), requested_devices, meeting_name).await;
    if result.is_err() {
        crate::tray::update_tray_menu(&app);
    }
    result
}

/// `requested_devices` holds the microphone and system audio IDs from the picker, where
/// `None` means the system default. Without a request, use the saved devices.
async fn start_recording_session<R: Runtime>(
    app: AppHandle<R>,
    requested_devices: Option<(Option<String>, Option<String>)>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    info!(
        "Starting recording; devices_requested={}, meeting_name_configured={}",
        requested_devices.is_some(),
        meeting_name.is_some()
    );

    #[cfg(target_os = "linux")]
    let start_generation = START_GENERATION.load(Ordering::SeqCst);
    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    if super::common::batch_processing_active() {
        return Err("Wait for audio processing to finish or cancel it before starting a recording.".into());
    }
    #[cfg(target_os = "linux")]
    if START_GENERATION.load(Ordering::SeqCst) != start_generation { return Err("Recording startup cancelled".into()); }

    if IS_RECORDING.load(Ordering::SeqCst) || IS_RECORDING_STOPPING.load(Ordering::SeqCst) {
        return Err("Recording already in progress".to_string());
    }

    if let Err(error) = crate::ensure_onnx_runtime_available() {
        return Err(map_recording_start_error(
            &app,
            RecordingStartError::TranscriptionRuntime(error),
        ));
    }

    if let Err(validation_error) = transcription::validate_transcription_model_ready(&app).await {
        error!("Model validation failed: {}", validation_error);

        // Emit error event for frontend - actionable: false to show toast instead of modal
        // (download progress is already shown in top-right toast)
        let _ = app.emit("transcription-error", serde_json::json!({
            "error": validation_error,
            "userMessage": format!("Recording cannot start: {}", validation_error),
            "actionable": false,
            "phase": "startup"
        }));

        return Err(validation_error);
    }

    // Notify frontend that startup has begun (surfaces STARTING state)
    app.emit("recording-starting", serde_json::json!({
        "message": "Recording initialization started"
    })).map_err(|e| e.to_string())?;

    let prefs = super::recording_preferences::load_recording_preferences(&app).await
        .map_err(|e| format!("Failed to load recording preferences: {}", e))?;
    let auto_save = prefs.auto_save;
    let (mic_name, system_name) = match requested_devices {
        Some((mic, system)) => {
            super::recording_preferences::resolve_start_devices(&prefs, mic, system).await?
        }
        None => prefs.start_device_selection(
            prefs.preferred_mic_device.clone(),
            prefs.preferred_system_device.clone(),
            cfg!(target_os = "linux"),
        )?,
    };

    #[cfg(target_os = "linux")]
    let (microphone_device, system_device) = resolve_linux_devices_for_start(&app, mic_name.as_deref(), system_name.as_deref()).await?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let microphone_device = resolve_mic_or_default(&app, mic_name.as_deref());

    #[cfg(not(target_os = "linux"))]
    let system_device = resolve_system_for_start(&app, system_name.as_deref());

    #[cfg(target_os = "macos")]
    prepare_audio_for_recording(system_device.as_deref()).await?;

    #[cfg(target_os = "macos")]
    let microphone_device = resolve_mic_or_default(&app, mic_name.as_deref());

    let mut manager = RecordingManager::new();
    let diarization_enabled = crate::diarization::commands::diarization_enabled_for_app(&app).await;
    manager.set_diarization_enabled(diarization_enabled);

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.unwrap_or_else(|| {
        // Example: Meeting 2025-10-03_08-25-23
        format!("Meeting {}", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"))
    });
    manager.set_meeting_name(Some(effective_meeting_name));

    #[cfg(target_os = "linux")]
    {
        let cancel = Arc::new(AtomicBool::new(START_GENERATION.load(Ordering::SeqCst) != start_generation));
        *START_CANCEL.lock().unwrap() = Some(cancel.clone());
        *manager.get_state().capture_cancel.lock().unwrap() = cancel;
    }
    install_error_callback(&app, &manager);

    let transcription_receiver = manager
        .start_recording(microphone_device, system_device, auto_save)
        .await
        .map_err(|error| map_recording_start_error(&app, error))?;

    #[cfg(target_os = "linux")]
    if START_GENERATION.load(Ordering::SeqCst) != start_generation {
        manager.cleanup_without_save().await;
        return Err("Recording startup cancelled".into());
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (system_name.as_deref(), manager.get_state().get_system_device()) {
        if requested != active.name {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false, "message": format!("System audio switched to {} for this meeting.", super::devices::device_label(&active.name))}));
        }
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (mic_name.as_deref(), manager.get_state().get_microphone_device()) {
        if requested != active.name {
            let _ = app.emit("mic-device-switched", serde_json::json!({"device_name": active.name, "device_label": super::devices::device_label(&active.name)}));
        }
    }
    // Take the device event receiver BEFORE storing manager globally.
    // A background task will process device events (hot-swap) without frontend polling.
    let device_event_receiver = manager.take_device_event_receiver();
    let session = manager.get_state().clone();
    let transcript_sink = manager.transcript_sink();

    *RECORDING_MANAGER.lock().unwrap() = Some(manager);

    // Spawn background device event processor (mic-disconnect fallback).
    if let Some(receiver) = device_event_receiver {
        spawn_device_event_processor(app.clone(), receiver, session.clone(), (mic_name.is_none(), system_name.is_none()));
    }

    finalize_recording_start();

    // Store finished segments with the recording. The frontend reads them after a page
    // reload, and shutdown writes them to transcripts.json.
    {
        use tauri::Listener;
        let listener_id = app.listen("transcript-update", move |event: tauri::Event| {
            if let Ok(update) = serde_json::from_str::<TranscriptUpdate>(event.payload()) {
                transcript_sink.add_segment(update.into());
            }
        });
        *TRANSCRIPT_LISTENER_ID.lock().unwrap() = Some(listener_id);
    }

    let start_event_result = app
        .emit("recording-started", recording_started_payload(&RECORDING_MANAGER))
        .map_err(|e| e.to_string());

    crate::tray::update_tray_menu(&app);

    // Keep every resource under shutdown control before returning a start error.
    start_managed_transcription(app.clone(), transcription_receiver, session.clone());
    drop(engine_lifecycle_guard);
    complete_recording_start(start_event_result, || {
        stop_recording_session(app, Some(session), None, Some(false))
    }).await
}

/// Why a recording stops without a user request. Only the stop owner reports it.
enum StopFailure {
    Transcription(String),
    /// User message about lost audio capture.
    Capture(String),
}

/// Forward capture errors to the frontend. After a fatal error the state has already
/// stopped capture, so end the whole session too: without that the app would keep
/// showing a running recording that no longer receives audio.
fn install_error_callback<R: Runtime>(app: &AppHandle<R>, manager: &RecordingManager) {
    let app = app.clone();
    // The state owns this callback, so a strong reference would never be released.
    let session = Arc::downgrade(manager.get_state());
    let stop_requested = AtomicBool::new(false);
    manager.set_error_callback(move |error| {
        let _ = app.emit("recording-error", error.user_message());
        #[cfg(target_os = "linux")]
        let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": error.user_message()}));

        let Some(session) = session.upgrade().filter(|session| !session.is_recording()) else {
            return;
        };
        if stop_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        let message = format!("{}. Stopping and saving this recording.", error.user_message());
        // Capture threads call this and must not wait for their own shutdown. During a
        // normal stop the session has another owner and this request does nothing.
        tauri::async_runtime::spawn(stop_after_capture_failure(app.clone(), session, message));
    });
}

/// Stop, save and report a recording that lost its audio capture.
async fn stop_after_capture_failure<R: Runtime>(
    app: AppHandle<R>,
    session: Arc<super::RecordingState>,
    message: String,
) {
    let failure = StopFailure::Capture(message);
    if let Err(e) = stop_recording_session(app.clone(), Some(session), Some(failure), Some(true)).await {
        error!("Automatic recording shutdown failed: {}", e);
        let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": format!("Could not finish saving the recording: {}", e)}));
    }
}

/// Keep worker failure handling outside the worker: shutdown joins the worker.
/// Store its handle before starting the failure monitor.
fn start_managed_transcription<R: Runtime>(
    app: AppHandle<R>,
    receiver: tokio::sync::mpsc::UnboundedReceiver<super::AudioChunk>,
    session: Arc<super::RecordingState>,
) {
    let (worker, init_result) = transcription::start_transcription_task(app.clone(), receiver);
    *TRANSCRIPTION_TASK.lock().unwrap() = Some(worker);
    tokio::spawn(async move {
        if let Err(error) = wait_for_transcription_init(init_result).await {
            if let Err(error) = stop_recording_session(app, Some(session), Some(StopFailure::Transcription(error)), Some(false)).await {
                error!("Recording shutdown after a transcription failure failed: {error}");
            }
        }
    });
}

/// Roll back native capture before returning a failed startup notification.
async fn complete_recording_start<F, S>(
    result: Result<(), String>,
    stop: F,
) -> Result<(), String>
where
    F: FnOnce() -> S,
    S: std::future::Future<Output = Result<StopOutcome, String>>,
{
    if let Err(start_error) = result {
        return match stop().await {
            Ok(_) => Err(format!("Could not report recording start: {start_error}")),
            Err(stop_error) => Err(format!(
                "Could not report recording start: {start_error}. {stop_error}"
            )),
        };
    }
    Ok(())
}

/// Claim shutdown and its manager before sending any failure event.
fn claim_recording_stop<'a>(
    recording: &AtomicBool,
    stopping: &'a AtomicBool,
    manager: &Mutex<Option<RecordingManager>>,
    expected: Option<&Arc<super::RecordingState>>,
) -> Result<(FlagGuard<'a>, Option<RecordingManager>), StopOutcome> {
    if !recording.load(Ordering::SeqCst) {
        return Err(StopOutcome::NotActive);
    }
    let guard = FlagGuard::try_acquire(stopping).ok_or(StopOutcome::AlreadyStopping)?;
    let mut manager = manager.lock().unwrap();
    if !recording.load(Ordering::SeqCst)
        || !matches_stop_session(manager.as_ref().map(|manager| manager.get_state()), expected)
    {
        return Err(StopOutcome::NotActive);
    }
    Ok((guard, manager.take()))
}

/// Cancel a Linux startup that has not finished and stop its native capture wait.
#[cfg(target_os = "linux")]
fn cancel_linux_start() {
    START_GENERATION.fetch_add(1, Ordering::SeqCst);
    if let Some(cancel) = START_CANCEL.lock().unwrap().as_ref() {
        cancel.store(true, Ordering::SeqCst);
    }
}

/// Require a success signal. An unexpected worker exit must stop capture too.
async fn wait_for_transcription_init(
    result: tokio::sync::oneshot::Receiver<Result<(), String>>,
) -> Result<(), String> {
    result.await.unwrap_or_else(|_| {
        Err("The speech recognition worker exited before initialization finished. Restart Meetily.".to_string())
    })
}

/// A delayed worker failure can stop only the recording that owns the worker.
fn matches_stop_session(
    current: Option<&Arc<super::RecordingState>>,
    expected: Option<&Arc<super::RecordingState>>,
) -> bool {
    expected.map_or(true, |expected| {
        current.map_or(false, |current| Arc::ptr_eq(current, expected))
    })
}

/// Local engine to release after a recording stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelUnload {
    Whisper,
    Parakeet,
    FunAsr,
    None,
}

/// Map the saved transcript provider to the engine that was actually used.
///
/// Unknown providers deliberately map to `None`: the old catch-all unloaded
/// Whisper, which both leaked the real engine and could force an unnecessary
/// reload. `None` for the provider means the config could not be read and
/// keeps the previous Whisper fallback.
fn model_to_unload(provider: Option<&str>) -> ModelUnload {
    match provider {
        Some("parakeet") => ModelUnload::Parakeet,
        Some("funasr") => ModelUnload::FunAsr,
        Some("localWhisper") | None => ModelUnload::Whisper,
        Some(_) => ModelUnload::None,
    }
}

/// Return true when queued transcript chunks may not have been processed.
fn transcription_wait_lost_chunks(
    result: Result<Result<Result<(), String>, tokio::task::JoinError>, tokio::time::error::Elapsed>,
) -> bool {
    match result {
        Ok(Ok(Ok(()))) => {
            info!("✅ ALL transcription chunks processed successfully - no data lost");
            false
        }
        Ok(Ok(Err(error))) => {
            warn!("Transcription finished with missing chunks or a failed worker: {error}");
            true
        }
        Ok(Err(e)) => {
            // Continue anyway, but queued final chunks may not have been transcribed.
            warn!("⚠️ Transcription task completed with error: {:?}", e);
            true
        }
        Err(_) => {
            // Continue shutdown even on timeout - better to lose some chunks than hang forever
            warn!("⏱️ Transcription timeout (10 minutes) reached, continuing shutdown to prevent indefinite hang");
            true
        }
    }
}

/// Report audio failures as save errors and final transcript failures as
/// warnings. The manager has already logged both.
fn recording_stop_errors(outcome: RecordingStopOutcome) -> (Option<String>, bool) {
    let shutdown_error = outcome.audio_error.map(|error| {
        format!("Recording shutdown failed: {error:#}. Audio may be incomplete.")
    });
    (shutdown_error, outcome.transcript_error.is_some())
}

/// Stop and save one recording. Only the `Stopped` outcome owns the stop and
/// may trigger frontend post-processing.
pub async fn stop_recording<R: Runtime>(
    app: AppHandle<R>,
    _args: RecordingArgs,
) -> Result<StopOutcome, String> {
    stop_recording_session(app, None, None, None).await
}

/// Tray stops dispatch their completion while the owning save token is in scope.
pub(crate) async fn stop_recording_from_tray<R: Runtime>(
    app: AppHandle<R>,
    _args: RecordingArgs,
) -> Result<StopOutcome, String> {
    stop_recording_session(app, None, None, Some(true)).await
}

/// `complete_event` is the `recording-stop-complete` payload this stop sends
/// itself: `None` when the caller handles post-processing, `Some(false)` to
/// keep a failed recording out of the database, `Some(true)` to save it.
async fn stop_recording_session<R: Runtime>(
    app: AppHandle<R>,
    expected_session: Option<Arc<super::RecordingState>>,
    failure: Option<StopFailure>,
    complete_event: Option<bool>,
) -> Result<StopOutcome, String> {
    // A manual Stop also cancels a Linux startup that is still waiting on
    // native capture. Start holds the lifecycle lock until it finishes.
    #[cfg(target_os = "linux")]
    if expected_session.is_none() {
        cancel_linux_start();
    }

    // Wait for start to store the manager, worker, and listener together.
    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;

    let (_stopping_guard, manager_for_cleanup) = match claim_recording_stop(
        &IS_RECORDING,
        &IS_RECORDING_STOPPING,
        &RECORDING_MANAGER,
        expected_session.as_ref(),
    ) {
        Ok(claim) => claim,
        Err(outcome) => return Ok(outcome),
    };
    #[cfg(target_os = "linux")]
    {
        cancel_linux_start();
        if let Some(manager) = manager_for_cleanup.as_ref() {
            manager.request_capture_finish();
        }
    }

    // Only the owner may report the failure. A delayed one must not open the
    // model selector after its recording stopped or a new one started.
    match failure {
        Some(StopFailure::Transcription(error)) => {
            let _ = app.emit("transcription-error", serde_json::json!({
                "error": error,
                "userMessage": "Speech recognition failed. Recording is stopping. Check your model settings.",
                "actionable": true,
                "phase": "active"
            }));
        }
        Some(StopFailure::Capture(message)) => {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": message}));
        }
        None => {}
    }
    // Model unload below can acquire this lock. Release it before waiting for
    // worker completion or doing any engine cleanup.
    drop(engine_lifecycle_guard);

    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "stopping_audio",
            "message": "Stopping audio capture...",
            "progress": 20
        }),
    );

    let (mut stop_result, manager_for_cleanup) = if let Some(mut manager) = manager_for_cleanup {
        (manager.stop_streams_and_force_flush().await, Some(manager))
    } else {
        warn!("No recording manager found to stop");
        (RecordingStopOutcome::default(), None)
    };

    if let Some(error) = stop_result.capture_warning.take() {
        let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true,
            "message": format!("Some queued audio could not be preserved: {error:#}. Saving the available recording.")}));
    }
    let (shutdown_error, mut transcript_incomplete) = recording_stop_errors(stop_result);

    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "processing_transcripts",
            "message": "Processing remaining transcript chunks...",
            "progress": 40
        }),
    );

    let transcription_task = TRANSCRIPTION_TASK.lock().unwrap().take();

    if let Some(task_handle) = transcription_task {
        info!("Waiting up to 10 minutes for the remaining transcription chunks");

        let progress_app = app.clone();
        let progress_task = tokio::spawn(async move {
            let last_update = std::time::Instant::now();

            loop {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

                let elapsed = last_update.elapsed().as_secs();
                let _ = progress_app.emit(
                    "recording-shutdown-progress",
                    serde_json::json!({
                        "stage": "processing_transcripts",
                        "message": format!("Processing transcripts... ({}s elapsed)", elapsed),
                        "progress": 40,
                        "detailed": true,
                        "elapsed_seconds": elapsed
                    }),
                );
            }
        });

        // Wait up to 10 minutes for transcription completion to prevent indefinite hangs
        let wait_result = tokio::time::timeout(
            tokio::time::Duration::from_secs(600), // 10 minutes max
            task_handle,
        )
        .await;
        if transcription_wait_lost_chunks(wait_result) {
            transcript_incomplete = true;
        }

        progress_task.abort();
    }

    // The worker adds segments until it ends, so keep the listener until here.
    let listener_id = TRANSCRIPT_LISTENER_ID.lock().unwrap().take();
    if let Some(listener_id) = listener_id {
        use tauri::Listener;
        app.unlisten(listener_id);
    }

    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "unloading_model",
            "message": "Unloading speech recognition model...",
            "progress": 70
        }),
    );

    let config = match tokio::time::timeout(
        tokio::time::Duration::from_secs(30), // 30 seconds max for DB operation
        crate::api::api::api_get_transcript_config(app.clone(), app.clone().state(), None),
    )
    .await
    {
        Ok(Ok(Some(config))) => Some(config.provider),
        Ok(Ok(None)) => None,
        Ok(Err(e)) => {
            warn!("⚠️ Failed to get transcript config: {:?}", e);
            None
        }
        Err(_) => {
            warn!("⏱️ Transcript config timeout (30s), continuing shutdown");
            None
        }
    };

    match model_to_unload(config.as_deref()) {
        ModelUnload::Parakeet => unload_shared_engine(BatchEngine::Parakeet).await,
        ModelUnload::FunAsr => {
            // The helper owns the ~1.45 GB encoder/decoder/KV cache; leave
            // Whisper alone or FUN-ASR stays resident until app exit.
            //
            // A transcription can hold the sidecar for up to its 120 s
            // request timeout. Bound the unload so a shutdown that already
            // timed out waiting for chunks does not block for two more
            // minutes; the helper exits with the app if it is still busy.
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                crate::funasr_engine::commands::funasr_unload_model(),
            )
            .await
            {
                Ok(Ok(true)) => info!("✅ FUN-ASR model unloaded successfully"),
                Ok(Ok(false)) => info!("ℹ️ No FUN-ASR model was loaded"),
                Ok(Err(e)) => warn!("⚠️ Failed to unload FUN-ASR model: {}", e),
                Err(_) => warn!(
                    "⏱️ FUN-ASR unload timed out; the helper will exit when the app closes"
                ),
            }
        }
        ModelUnload::Whisper => unload_shared_engine(BatchEngine::Whisper).await,
        ModelUnload::None => {
            warn!("⚠️ Unrecognized transcription provider; leaving local models loaded");
        }
    }

    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "finalizing",
            "message": "Finalizing recording and cleaning up resources...",
            "progress": 90
        }),
    );

    let (meeting_folder, meeting_name, save_error) = if let Some(mut manager) = manager_for_cleanup {
        let meeting_folder = manager.get_meeting_folder();
        let meeting_name = manager.get_meeting_name();

        let save_error = match tokio::time::timeout(
            tokio::time::Duration::from_secs(300),
            manager.save_recording_only(),
        ).await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(_) => Some("Recording save timed out after 5 minutes".to_string()),
        };
        let save_error = save_error.map(|error| {
            let location = meeting_folder.as_ref()
                .map(|folder| format!(" Files kept in: {}.", folder.display()))
                .unwrap_or_default();
            format!("Recording save failed: {error}.{location} Audio may be incomplete.")
        });
        (meeting_folder, meeting_name, save_error)
    } else {
        (None, None, Some("Recording save failed: recording manager is missing".to_string()))
    };

    let save_error = match (shutdown_error, save_error) {
        (Some(shutdown), Some(save)) => Some(format!("{shutdown} {save}")),
        (shutdown, save) => shutdown.or(save),
    };

    // Keep exit blocked across the handoff to the frontend database save.
    let save_token = PENDING_RECORDING_SAVES.begin();

    IS_RECORDING.store(false, Ordering::SeqCst);
    // IS_RECORDING_STOPPING is cleared by _stopping_guard on scope exit.

    // NOTE: We do NOT save to database here. The frontend will save after all transcripts are displayed.
    // This ensures the user sees all transcripts streaming in before the database save happens.
    let (folder_path_str, meeting_name_str) = match (&meeting_folder, &meeting_name) {
        (Some(path), Some(name)) => (Some(path.to_string_lossy().to_string()), Some(name.clone())),
        _ => (None, None),
    };

    info!(
        "Preparing recording metadata for frontend save; folder_available={}, meeting_name_available={}",
        folder_path_str.is_some(),
        meeting_name_str.is_some()
    );

    let transcript_warning = transcript_incomplete.then(|| {
        let location = meeting_folder.as_ref()
            .map(|folder| format!(" Recording folder: {}.", folder.display()))
            .unwrap_or_default();
        format!(
            "The final transcript may be incomplete. If saved audio is available, use Enhance in the meeting to transcribe it again.{location}"
        )
    });

    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": if save_error.is_some() { "error" } else if transcript_warning.is_some() { "warning" } else { "complete" },
            "message": save_error.as_deref().or(transcript_warning.as_deref())
                .unwrap_or("Recording stopped successfully"),
            "progress": 100
        }),
    );

    app.emit(
        "recording-stopped",
        serde_json::json!({
            "message": save_error.as_deref().or(transcript_warning.as_deref())
                .unwrap_or("Recording stopped"),
            "folder_path": folder_path_str,
            "meeting_name": meeting_name_str,
            "save_error": save_error,
            "transcript_warning": transcript_warning,
            "save_token": save_token.clone()
        }),
    )
    .map_err(|e| {
        // No frontend can acknowledge a stop event that was not delivered.
        PENDING_RECORDING_SAVES.finish(&save_token, false, true);
        e.to_string()
    })?;

    crate::tray::update_tray_menu(&app);

    if let Some(error) = save_error {
        error!("{error}");
        cancel_pending_quit();
        // Tray and fatal-worker error paths do not call the frontend handler.
        // Finish recovery work and acknowledge the exit token there as well.
        if let Err(notification_error) = PENDING_RECORDING_SAVES.send_completion(&save_token, || {
            app.emit("recording-stop-complete", false).map_err(|error| error.to_string())
        }) {
            warn!("Could not notify frontend about the failed stop: {notification_error}");
        }
        return Err(error);
    }
    if let Some(call_api) = complete_event {
        // Dispatch completion while the owning save token is tracked; release it if delivery fails.
        PENDING_RECORDING_SAVES.send_completion(&save_token, || {
            app.emit("recording-stop-complete", call_api)
                .map_err(|error| error.to_string())
        })?;
    }
    if transcript_warning.is_some() {
        warn!("Recording stopped and saved; the final transcript may be incomplete");
    } else {
        info!("Recording stopped and saved successfully");
    }
    Ok(StopOutcome::Stopped)
}

pub async fn is_recording() -> bool {
    IS_RECORDING.load(Ordering::SeqCst)
}

/// Pause or resume through the active manager, then tell the frontend and the tray.
fn change_pause_state<R: Runtime>(
    app: &AppHandle<R>,
    change: fn(&RecordingManager) -> Result<()>,
    event: &str,
    message: &str,
) -> Result<(), String> {
    if !IS_RECORDING.load(Ordering::SeqCst) {
        return Err("No recording is currently active".to_string());
    }

    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    let manager = manager_guard
        .as_ref()
        .ok_or_else(|| "No recording manager found".to_string())?;
    change(manager).map_err(|e| e.to_string())?;
    app.emit(event, serde_json::json!({ "message": message }))
        .map_err(|e| e.to_string())?;
    crate::tray::update_tray_menu(app);
    Ok(())
}

#[tauri::command]
pub async fn pause_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    change_pause_state(&app, RecordingManager::pause_recording, "recording-paused", "Recording paused")
}

#[tauri::command]
pub async fn resume_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    change_pause_state(&app, RecordingManager::resume_recording, "recording-resumed", "Recording resumed")
}

#[tauri::command]
pub async fn is_recording_paused() -> bool {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        manager.is_paused()
    } else {
        false
    }
}

#[tauri::command]
pub async fn get_recording_state() -> serde_json::Value {
    let is_recording = IS_RECORDING.load(Ordering::SeqCst);
    let manager_guard = RECORDING_MANAGER.lock().unwrap();

    if let Some(manager) = manager_guard.as_ref() {
        serde_json::json!({
            "is_recording": is_recording,
            "is_paused": manager.is_paused(),
            "is_active": manager.is_active(),
            "recording_duration": manager.get_recording_duration(),
            "active_duration": manager.get_active_recording_duration()
        })
    } else {
        serde_json::json!({
            "is_recording": is_recording,
            "is_paused": false,
            "is_active": false,
            "recording_duration": null,
            "active_duration": null
        })
    }
}

/// Folder of the recording held by `manager`, if any.
fn meeting_folder_of(manager: &Mutex<Option<RecordingManager>>) -> Option<String> {
    let manager_guard = manager.lock().unwrap();
    manager_guard
        .as_ref()
        .and_then(|manager| manager.get_meeting_folder())
        .map(|path| path.to_string_lossy().to_string())
}

/// Payload of `recording-started`. It carries the folder so the frontend can
/// save it with the crash-recovery record from the start.
fn recording_started_payload(manager: &Mutex<Option<RecordingManager>>) -> serde_json::Value {
    serde_json::json!({ "folder_path": meeting_folder_of(manager) })
}

/// Get accumulated transcript segments from current recording session
/// Used for syncing frontend state after page reload during active recording
#[tauri::command]
pub async fn get_transcript_history(
) -> Result<Vec<crate::audio::recording_saver::TranscriptSegment>, String> {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();

    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager.get_transcript_segments())
    } else {
        Ok(Vec::new()) // No recording active, return empty
    }
}

/// Get meeting name from current recording session
/// Used for syncing frontend state after page reload during active recording
#[tauri::command]
pub async fn get_recording_meeting_name() -> Result<Option<String>, String> {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();

    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager.get_meeting_name())
    } else {
        Ok(None)
    }
}

// Guard against concurrent mic hot-swap tasks. Only used by the disconnect
// fallback path (trigger_mic_fallback_to_default) — the "chase the new
// default" auto-swap has been removed.
static MIC_SWAP_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

// Bounded retry budget for the disconnect fallback (P1 #2). Counts COMPLETED
// failed attempts; MIC_SWAP_IN_PROGRESS still prevents overlapping swaps.
static MIC_FALLBACK_FAILED_ATTEMPTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const MAX_MIC_FALLBACK_ATTEMPTS: u32 = 3;

/// Count one failed microphone recovery and announce when the budget is used up. Pass
/// the error to report it too; the swap task has already reported its own.
fn report_mic_fallback_failure<R: Runtime>(
    app: &AppHandle<R>,
    device_name: &str,
    error: Option<String>,
) {
    let device_label = super::devices::device_label(device_name);
    if let Some(error) = error {
        let _ = app.emit("mic-swap-failed", serde_json::json!({
            "error": error,
            "device_name": device_name,
            "device_label": device_label,
        }));
    }
    if MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1 == MAX_MIC_FALLBACK_ATTEMPTS {
        let _ = app.emit("mic-recovery-exhausted", serde_json::json!({
            "device_name": device_name,
            "device_label": device_label,
        }));
    }
}

/// Perform mic hot-swap using phased locking — never holds RECORDING_MANAGER during I/O
/// except the brief mic-stream stop in Phase 1.
/// If CPAL hangs during stream creation, only this task blocks; stop flow stays unblocked.
async fn perform_mic_hot_swap_task<R: Runtime>(
    new_device_name: String,
    expected_device_name: &str,
    session: &Arc<super::RecordingState>,
    app: AppHandle<R>,
) -> Result<bool, String> {
    info!("[HOT_SWAP] Starting mic hot-swap to '{}'", new_device_name);

    let mut result = do_mic_swap(&new_device_name, expected_device_name, session).await;
    if let Err(e) = &result {
        if !session_live(session) {
            return result;
        }
        warn!("[HOT_SWAP] First attempt failed: {} — retrying in 500ms", e);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        result = do_mic_swap(&new_device_name, expected_device_name, session).await;
    }

    match &result {
        Ok(false) => {}
        Ok(true) => {
            info!("[HOT_SWAP] Mic switched to '{}'", new_device_name);
            let _ = app.emit("mic-device-switched", serde_json::json!({
                "device_name": new_device_name,
                "device_label": super::devices::device_label(&new_device_name),
            }));
        }
        Err(e) => {
            error!("[HOT_SWAP] Mic swap failed after retry: {}", e);
            if session_live(session) {
                let _ = app.emit("mic-swap-failed", serde_json::json!({
                    "error": e,
                    "device_name": new_device_name,
                    "device_label": super::devices::device_label(&new_device_name),
                }));
            }
        }
    }
    result
}

/// Phased mic swap — lock is never held during async I/O.
async fn do_mic_swap(device_name: &str, expected_device_name: &str, session: &Arc<super::RecordingState>) -> Result<bool, String> {
    // Phase 1: Lock briefly — verify identity, take old stream OUT (no teardown under lock)
    let old_mic = {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        let manager = guard.as_mut().ok_or_else(|| "Recording manager not available".to_string())?;
        if !manager.is_recording() {
            return Err("Recording stopped — aborting mic hot-swap".to_string());
        }
        if !Arc::ptr_eq(manager.get_state(), session) {
            return Err("Session changed before hot-swap — aborting".to_string());
        }
        #[cfg(target_os = "linux")]
        if manager.get_state().get_microphone_device().as_ref().map(|d| d.name.as_str()) != Some(expected_device_name) {
            return Ok(false);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = expected_device_name;
        manager.take_mic_stream_for_swap()
    }; // lock released

    // Tear down the dead mic OUTSIDE the lock — cpal stop()/drop on a
    // disconnected BT device can stall on the CoreAudio HAL lock; doing it
    // under RECORDING_MANAGER would freeze stop_recording (deep-review #2).
    // Non-fatal: the replacement stream is created next regardless, so a
    // teardown error/stall on the already-dead device must not abort the swap.
    if let Some(s) = old_mic {
        if let Err(e) = s.stop().await {
            warn!("[HOT_SWAP] Failed to stop old mic stream (proceeding): {}", e);
        }
    }

    // Phase 2: Async I/O WITHOUT lock — may be slow, that's OK
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Build the AudioDevice directly from the name — the caller
    // (trigger_mic_fallback_to_default) already resolved it via
    // default_input_device(). Skipping list_audio_devices() here avoids a
    // full cpal enumeration on the exact BT-transition hot path where it's
    // known to hang 100+ s (see H2 in PR-175 review). The real device
    // validation happens inside AudioStream::create → get_device_and_config
    // which does a targeted host.input_devices() lookup by name.
    let device_arc = std::sync::Arc::new(super::AudioDevice::new(
        device_name.to_string(),
        super::DeviceType::Input,
    ));

    info!("[HOT_SWAP] Creating new mic stream for '{}' (lock released)", device_name);
    let new_stream = super::stream::AudioStream::create(
        device_arc.clone(),
        session.clone(),
        super::recording_state::DeviceType::Microphone,
    ).await.map_err(|e| format!("Failed to create mic stream: {}", e))?;

    // macOS system capture is not bound to an output device, so the monitor only has to
    // track the new default. Elsewhere the lost output has its own recovery.
    // Resolve it OUTSIDE the lock — a CoreAudio stall here must not block
    // stop_recording (which needs RECORDING_MANAGER). (P1 #1)
    #[cfg(not(target_os = "linux"))]
    let system_name = if cfg!(target_os = "macos") {
        default_output_device().ok().map(|d| d.name)
    } else {
        None
    };

    #[cfg(target_os = "linux")]
    {
        let mut stream = Some(new_stream);
        {
            let mut guard = RECORDING_MANAGER.lock().unwrap();
            if let Some(manager) = guard.as_mut() {
                if recording_live() && Arc::ptr_eq(manager.get_state(), session) {
                    manager.set_mic_stream_after_swap(stream.take().unwrap(), device_arc, None);
                }
            }
        }
        if let Some(stale) = stream {
            let _ = stale.stop().await;
            return Err("Recording stopped during microphone recovery".into());
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
    // Phase 3: Lock briefly — install ONLY if still the same session
    {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        match guard.as_mut() {
            Some(manager) if Arc::ptr_eq(manager.get_state(), session) => {
                manager.set_mic_stream_after_swap(new_stream, device_arc, system_name);
                info!("[HOT_SWAP] Mic hot-swap to '{}' completed", device_name);
            }
            Some(_) => {
                return Err("Session changed during hot-swap — discarding stale mic stream".to_string());
            }
            None => {
                return Err("Recording manager gone during hot-swap".to_string());
            }
        }
    } // lock released
    }

    Ok(true)
}

/// Background processor for device monitor events during a recording session.
///
/// The ONLY mid-recording switch that is allowed is the fallback from a dead
/// device to the system default, triggered by the device monitor's
/// DeviceDisconnected event. The fallback is sticky: recording does not go back
/// when the old device returns.
///
/// Rationale: auto-swapping to a freshly-connected BT device during recording
/// triggers a reliable hang inside cpal's stream creation on macOS. Locking
/// the device at start eliminates that hang and also makes the recording
/// session predictable.
///
/// The task stops automatically when the receiver is dropped (recording
/// ends / monitor stops).
fn spawn_device_event_processor<R: Runtime>(
    app: AppHandle<R>,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<DeviceEvent>,
    session: Arc<super::RecordingState>,
    follow_defaults: (bool, bool),
) {
    tokio::spawn(async move {
        #[cfg(not(target_os = "linux"))]
        let _ = follow_defaults;
        #[cfg(not(target_os = "linux"))]
        let system_recovery = Arc::new(SystemAudioRecovery::default());
        #[cfg(target_os = "linux")]
        let mut default_attempts = [(String::new(), 0u8), (String::new(), 0u8)];
        #[cfg(target_os = "linux")]
        let mut audio_loss_since = None;
        #[cfg(target_os = "linux")]
        let mut recovery_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(2),
        );
        #[cfg(target_os = "linux")]
        recovery_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        info!("[DEVICE_EVENTS] Background event processor started");

        loop {
            let event = tokio::select! {
                event = receiver.recv() => { let Some(event) = event else { break; }; event },
                _ = async {
                    #[cfg(target_os = "linux")]
                    recovery_tick.tick().await;
                    #[cfg(not(target_os = "linux"))]
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                } => {
                    #[cfg(not(target_os = "linux"))]
                    if system_recovery.lost.load(Ordering::SeqCst) {
                        tokio::spawn(recover_system_audio(app.clone(), session.clone(), system_recovery.clone()));
                    }
                    #[cfg(target_os = "linux")]
                    {
                        let all_ended = {
                            let guard = RECORDING_MANAGER.lock().unwrap();
                            guard.as_ref().is_some_and(|m| recording_live() && Arc::ptr_eq(m.get_state(), &session) && !m.has_working_streams())
                        };
                        linux_audio_loss_expired(&mut audio_loss_since, all_ended, tokio::time::Instant::now());
                        for (index, follow) in [follow_defaults.0, follow_defaults.1].into_iter().enumerate() {
                            if follow {
                                follow_linux_default(&app, &session, index == 0, &mut default_attempts[index]).await;
                            } else {
                                repair_linux_stream(&app, &session, index == 0, &mut default_attempts[index], None).await;
                            }
                        }
                        let all_ended = {
                            let guard = RECORDING_MANAGER.lock().unwrap();
                            guard.as_ref().is_some_and(|m| recording_live() && Arc::ptr_eq(m.get_state(), &session) && !m.has_working_streams())
                        };
                        if linux_audio_loss_expired(&mut audio_loss_since, all_ended, tokio::time::Instant::now())
                            && !MIC_SWAP_IN_PROGRESS.load(Ordering::SeqCst)
                        {
                            let message = "Audio capture is unavailable. Stopping and saving this recording.".to_string();
                            stop_after_capture_failure(app.clone(), session.clone(), message).await;
                            break;
                        }
                    }
                    continue;
                }
            };
            // Skip if recording has stopped
            if !recording_live() {
                info!("[DEVICE_EVENTS] Recording stopped — ignoring event: {:?}", event);
                continue;
            }

            let DeviceEvent::DeviceDisconnected { device_name, device_type } = event;
            info!("[DEVICE_EVENTS] Device disconnected: '{}' ({:?})", device_name, device_type);
            #[cfg(target_os = "linux")]
            {
                let microphone = matches!(device_type, DeviceMonitorType::Microphone);
                let index = if microphone { 0 } else { 1 };
                repair_linux_stream(&app, &session, microphone, &mut default_attempts[index], Some(device_name.as_str())).await;
            }
            #[cfg(not(target_os = "linux"))]
            match device_type {
                DeviceMonitorType::Microphone => {
                    tokio::spawn(trigger_mic_fallback_to_default(app.clone(), device_name, session.clone()));
                }
                // The macOS process tap captures all output and is not bound to one
                // device, so only Windows loopback capture ends with its device.
                DeviceMonitorType::SystemAudio if cfg!(target_os = "macos") => {}
                DeviceMonitorType::SystemAudio => {
                    // A late event for a device that was already replaced needs no recovery.
                    let active = session.get_system_device();
                    if active.is_some_and(|device| device.name == device_name) {
                        system_recovery.lost.store(true, Ordering::SeqCst);
                        tokio::spawn(recover_system_audio(app.clone(), session.clone(), system_recovery.clone()));
                    }
                }
            }
        }
        info!("[DEVICE_EVENTS] Background event processor stopped (channel closed)");
    });
}

/// Recovery of the system audio stream after its output device disappeared. The event
/// processor retries every 2 seconds while `lost` is set, because an output device may
/// only become available later in the meeting.
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
struct SystemAudioRecovery {
    lost: AtomicBool,
    running: AtomicBool,
    /// The user was told about this loss. Repeated failures stay silent.
    reported: AtomicBool,
}

/// Move system audio to the current default output and tell the user what happened.
#[cfg(not(target_os = "linux"))]
async fn recover_system_audio<R: Runtime>(
    app: AppHandle<R>,
    session: Arc<super::RecordingState>,
    recovery: Arc<SystemAudioRecovery>,
) {
    let Some(_guard) = FlagGuard::try_acquire(&recovery.running) else { return };
    if !recovery.lost.load(Ordering::SeqCst) || !session_live(&session) {
        return;
    }

    let result = swap_system_stream_to_default(&session).await;
    if !session_live(&session) {
        return;
    }
    // Despite its name, the frontend shows this event on every platform.
    match result {
        Ok(device) => {
            recovery.lost.store(false, Ordering::SeqCst);
            recovery.reported.store(false, Ordering::SeqCst);
            info!("[SYSTEM_FALLBACK] System audio now recorded from '{}'", device.name);
            let _ = app.emit("linux-audio-notice", serde_json::json!({
                "error": false,
                "message": format!(
                    "Your audio output was disconnected. System audio switched to {} for this meeting.",
                    super::devices::device_label(&device.name)
                ),
            }));
        }
        Err(e) => {
            warn!("[SYSTEM_FALLBACK] Could not recover system audio: {}", e);
            if !recovery.reported.swap(true, Ordering::SeqCst) {
                let _ = app.emit("linux-audio-notice", serde_json::json!({
                    "error": true,
                    "message": "Your audio output was disconnected, so system audio is not being recorded. Meetily keeps trying to use another output device.",
                }));
            }
        }
    }
}

/// Phased like `do_mic_swap`: RECORDING_MANAGER is never held during device I/O.
#[cfg(not(target_os = "linux"))]
async fn swap_system_stream_to_default(
    session: &Arc<super::RecordingState>,
) -> Result<Arc<super::AudioDevice>, String> {
    let device = tokio::task::spawn_blocking(default_output_device)
        .await
        .map_err(|e| format!("Device lookup failed: {e}"))?
        .map(Arc::new)
        .map_err(|e| format!("No output device is available: {e}"))?;

    let old_stream = {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        match guard.as_mut() {
            Some(manager) if recording_live() && Arc::ptr_eq(manager.get_state(), session) => {
                manager.take_system_stream_for_swap()
            }
            _ => return Err("Recording stopped".into()),
        }
    };
    if let Some(stream) = old_stream {
        if let Err(e) = stream.stop().await {
            warn!("[SYSTEM_FALLBACK] Failed to stop the old system stream (proceeding): {}", e);
        }
    }

    let mut stream = Some(
        super::stream::AudioStream::create(
            device.clone(),
            session.clone(),
            super::recording_state::DeviceType::System,
        )
        .await
        .map_err(|e| format!("Failed to create system stream: {e}"))?,
    );
    {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        if let Some(manager) = guard.as_mut() {
            if recording_live() && Arc::ptr_eq(manager.get_state(), session) {
                if let Some(stream) = stream.take() {
                    manager.set_system_stream_after_swap(stream, device.clone());
                }
            }
        }
    }
    if let Some(stale) = stream {
        let _ = stale.stop().await;
        return Err("Recording stopped".into());
    }
    Ok(device)
}

#[cfg(target_os = "linux")]
fn linux_audio_loss_expired(
    since: &mut Option<tokio::time::Instant>,
    all_ended: bool,
    now: tokio::time::Instant,
) -> bool {
    if !all_ended {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) >= std::time::Duration::from_secs(10)
}

#[cfg(target_os = "linux")]
async fn swap_linux_stream<R: Runtime>(
    app: &AppHandle<R>,
    session: &Arc<super::RecordingState>,
    device: Arc<AudioDevice>,
    microphone: bool,
    follow_default: bool,
) -> Result<(), String> {
    if !session_live(session) { return Err("Recording stopped".into()); }
    let role = if microphone { super::recording_state::DeviceType::Microphone } else { super::recording_state::DeviceType::System };
    let stream = super::stream::AudioStream::prepare_linux(device.clone(), session.clone(), role).await.map_err(|e| e.to_string())?;
    if follow_default {
        let latest = linux_default_device(microphone).await;
        if latest.map_or(true, |d| d.name != device.name) {
            let _ = stream.stop().await;
            return Err("The default audio device changed during preparation".into());
        }
    }
    if !session_live(session) || stream.has_ended() {
        let _ = stream.stop().await;
        return Err("Audio replacement is no longer available".into());
    }
    loop {
        let finished = {
            let guard = RECORDING_MANAGER.lock().unwrap();
            match guard.as_ref() {
                Some(manager) if recording_live() && Arc::ptr_eq(manager.get_state(), session) => Some(manager.finish_role(microphone)),
                _ => None,
            }
        };
        match finished {
            Some(true) => break,
            Some(false) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            None => { let _ = stream.stop().await; return Err("Recording stopped".into()); }
        }
    }
    if stream.has_ended() { let _ = stream.stop().await; return Err("Audio replacement ended during preparation".into()); }
    // Retirement commits this successor; follow any newer default on the next cycle.
    let mut prepared = Some(stream);
    let old = {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        match guard.as_mut() {
            Some(manager) if recording_live() && Arc::ptr_eq(manager.get_state(), session) => {
                let old = if microphone { manager.take_mic_stream_for_swap() } else { manager.take_system_stream_for_swap() };
                prepared.as_ref().unwrap().set_delivery(true);
                if microphone { manager.set_mic_stream_after_swap(prepared.take().unwrap(), device.clone(), None); }
                else { manager.set_system_stream_after_swap(prepared.take().unwrap(), device.clone()); }
                old
            }
            _ => None,
        }
    };
    if let Some(stream) = prepared { let _ = stream.stop().await; return Err("Recording stopped".into()); }
    if let Some(old) = old {
        if let Err(e) = old.stop().await {
            if session_live(session) {
                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true,
                    "message": format!("Some audio from the previous device could not be preserved: {}", e)}));
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn follow_linux_default<R: Runtime>(app: &AppHandle<R>, session: &Arc<super::RecordingState>, microphone: bool, attempts: &mut (String, u8)) {
    if !session_live(session) { return; }
    let target = linux_default_device(microphone).await;
    if !session_live(session) { return; }
    let Ok(target) = target else { return; };
    let active = if microphone { session.get_microphone_device() } else { session.get_system_device() };
    let working = {
        let guard = RECORDING_MANAGER.lock().unwrap();
        guard.as_ref().is_some_and(|m| Arc::ptr_eq(m.get_state(), session) && m.has_working_stream(microphone))
    };
    if working && active.as_ref().is_some_and(|d| d.name == target.name) {
        *attempts = (String::new(), 0);
        return;
    }
    if attempts.0 != target.name { *attempts = (target.name.clone(), 0); }
    if working && attempts.1 >= 3 { return; }
    attempts.1 = attempts.1.saturating_add(1);
    let device = Arc::new(target);
    match swap_linux_stream(app, session, device.clone(), microphone, true).await {
        Ok(()) => {
            *attempts = (String::new(), 0);
            if session_live(session) {
                let role = if microphone { "Microphone" } else { "System audio" };
                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false, "message": format!("{} switched to {} to follow your system default.", role, super::devices::device_label(&device.name))}));
            }
        }
        Err(e) if attempts.1 == 1 && session_live(session) => {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": format!("Could not follow the default audio device: {}", e)}));
        }
        Err(_) => {}
    }
}

#[cfg(target_os = "linux")]
fn linux_mic_uses_legacy_recovery(kind: Option<LinuxStreamKind>, failed_attempts: u32) -> bool {
    kind == Some(LinuxStreamKind::Cpal) || (kind.is_none() && failed_attempts > 0)
}

#[cfg(target_os = "linux")]
async fn attempt_linux_recovery<
    F: std::future::Future<Output = Result<(), String>>,
    I: std::future::Future<Output = Result<bool, String>>,
    D: std::future::Future<Output = Result<AudioDevice, String>>,
>(
    working: bool,
    recheck_availability: bool,
    active: Arc<AudioDevice>,
    attempts: &mut (String, u8),
    inspect: impl FnOnce(&AudioDevice) -> I,
    default_device: impl FnOnce() -> D,
    replace: impl FnOnce(Arc<AudioDevice>) -> F,
) -> Result<Option<Arc<AudioDevice>>, String> {
    // A live native worker can outlast its unavailable microphone port.
    if working && !recheck_availability { return Ok(None); }
    let present = match inspect(&active).await {
        Ok(present) => present,
        Err(e) => {
            warn!("Could not inspect native audio devices for recovery: {}", e);
            return Ok(None);
        }
    };
    if working && present { return Ok(None); }
    let target = if present {
        Ok(active.clone())
    } else {
        default_device().await.and_then(|device| {
            if device.name == active.name { Err("No replacement default audio device is available".into()) }
            else { Ok(Arc::new(device)) }
        })
    };
    let key = target.as_ref().map_or(active.name.as_str(), |device| device.name.as_str());
    if attempts.0 != key { *attempts = (key.to_string(), 0); }
    // Failed native capture stays retryable; this counter only throttles notices.
    attempts.1 = attempts.1.saturating_add(1);
    let device = target?;
    replace(device.clone()).await?;
    *attempts = (String::new(), 0);
    Ok(Some(device))
}

#[cfg(target_os = "linux")]
async fn repair_linux_stream<R: Runtime>(
    app: &AppHandle<R>,
    session: &Arc<super::RecordingState>,
    microphone: bool,
    attempts: &mut (String, u8),
    expected_device: Option<&str>,
) {
    let (device, kind, working) = {
        let guard = RECORDING_MANAGER.lock().unwrap();
        let Some(manager) = guard.as_ref() else { return; };
        if !recording_live() || !Arc::ptr_eq(manager.get_state(), session) { return; }
        let active = if microphone { session.get_microphone_device() } else { session.get_system_device() };
        let Some(device) = active else { return; };
        if expected_device.is_some_and(|expected| expected != device.name) { return; }
        (device, manager.linux_stream_kind(microphone), manager.has_working_stream(microphone))
    };
    if microphone && linux_mic_uses_legacy_recovery(kind, MIC_FALLBACK_FAILED_ATTEMPTS.load(Ordering::SeqCst)) {
        // Keep the existing CPAL event/retry policy, including empty slots after a failed swap.
        if expected_device.is_some() || (!working && linux_device_query(super::capture::list_pulse_sources).await
            .is_ok_and(|sources| !sources.iter().any(|source| source.source_name == device.name)))
        {
            trigger_mic_fallback_to_default(app.clone(), device.name.clone(), session.clone()).await;
        }
        return;
    }
    if kind != Some(LinuxStreamKind::Pulse) { return; }
    let previous_name = device.name.clone();
    let result = attempt_linux_recovery(working, microphone && expected_device.is_some(), device, attempts,
        |device| {
            let name = device.name.clone();
            async move {
                linux_device_query(move || {
                    if microphone {
                        super::capture::list_pulse_sources().map(|sources| sources.iter().any(|s| s.source_name == name))
                    } else {
                        super::capture::list_pulse_sinks().map(|sinks| sinks.iter().any(|s| s.name == name))
                    }
                }).await.map_err(|e| e.to_string())
            }
        },
        || async { linux_default_device(microphone).await.map_err(|e| e.to_string()) },
        |device| async move { swap_linux_stream(app, session, device, microphone, false).await },
    ).await;
    if !session_live(session) { return; }
    let role = if microphone { "Microphone" } else { "System audio" };
    match result {
        Ok(Some(device)) if device.name != previous_name => {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false,
                "message": format!("{} switched to {} for this meeting.", role, super::devices::device_label(&device.name))}));
        }
        Err(e) if attempts.1 == 1 => {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true,
                "message": format!("{} is unavailable: {}", role, e)}));
        }
        _ => {}
    }
}

/// Disconnect fallback: swap the active mic to the system default input
/// device. Triggered from the background device event processor after the
/// device monitor's polling threshold (3 × 2s) fires `DeviceDisconnected`
/// for the active microphone.
///
/// `disconnected_name` is the device that just died. We keep it to detect
/// the edge case where macOS hasn't yet updated the system default input
/// away from the dead device — we wait and retry in that case rather than
/// swapping back to the same broken device.
///
/// This function takes the MIC_SWAP_IN_PROGRESS guard itself; the caller
/// must NOT already hold it. If a swap is somehow already running this
/// returns immediately.
async fn trigger_mic_fallback_to_default<R: Runtime>(
    app: AppHandle<R>,
    disconnected_name: String,
    session: Arc<super::RecordingState>,
) {
    if !session_live(&session) {
        info!(
            "[MIC_FALLBACK] Not recording — skipping fallback for '{}'",
            disconnected_name
        );
        return;
    }

    #[cfg(target_os = "linux")]
    if session.get_microphone_device().as_ref().map(|d| d.name.as_str()) != Some(disconnected_name.as_str()) {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let working = {
            let guard = RECORDING_MANAGER.lock().unwrap();
            guard.as_ref().is_some_and(|m| Arc::ptr_eq(m.get_state(), &session) && m.has_working_stream(true))
        };
        // Preserve the legacy CPAL inventory check on Linux.
        if working {
            match linux_device_query(super::capture::list_pulse_sources).await {
                Ok(sources) if sources.iter().any(|s| s.source_name == disconnected_name) => return,
                Err(e) if e.is::<PulseListError>() => return,
                _ => {}
            }
        }
        if !session_live(&session) || session.get_microphone_device().as_ref().map(|d| d.name.as_str()) != Some(disconnected_name.as_str()) {
            return;
        }
    }

    if MIC_FALLBACK_FAILED_ATTEMPTS.load(Ordering::SeqCst) >= MAX_MIC_FALLBACK_ATTEMPTS {
        warn!(
            "[MIC_FALLBACK] {} failed attempts reached — giving up on '{}' (terminal event already announced)",
            MAX_MIC_FALLBACK_ATTEMPTS, disconnected_name
        );
        return;
    }

    let Some(_guard) = FlagGuard::try_acquire(&MIC_SWAP_IN_PROGRESS) else {
        info!(
            "[MIC_FALLBACK] Swap already in progress — skipping fallback for '{}'",
            disconnected_name
        );
        return;
    };

    info!(
        "[MIC_FALLBACK] Starting fallback from disconnected device '{}'",
        disconnected_name
    );

    // Let macOS finish swapping the system default input away from the dead
    // device. 150ms is enough in practice for the built-in mic to become the
    // default when an explicitly-selected BT device disconnects.
    tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;

    // A Stop-A/Start-B during the sleep swapped our session out. Bail silently —
    // emitting or spending the recovery budget here would fire against B with
    // A's device. Covers the default_input_device() error branch below.
    if !session_live(&session) {
        info!("[MIC_FALLBACK] Session no longer live after wait — aborting fallback for '{}'", disconnected_name);
        return;
    }

    // Query the current system default input. If it still reports the
    // disconnected device, back off once more and re-query — this handles
    // the edge case where the OS hasn't propagated the change yet.
    #[cfg(target_os = "linux")]
    let fallback = linux_default_device(true).await;
    #[cfg(not(target_os = "linux"))]
    let fallback = default_input_device();
    #[cfg(target_os = "linux")]
    if !session_live(&session) { return; }
    let fallback_name = match fallback {
        Ok(dev) => dev.name,
        Err(e) => {
            error!("[MIC_FALLBACK] Failed to query default input device: {}", e);
            report_mic_fallback_failure(&app, &disconnected_name, Some(format!("Failed to query default input: {}", e)));
            return;
        }
    };

    let fallback_name = if fallback_name == disconnected_name {
        warn!(
            "[MIC_FALLBACK] Default input still reports disconnected device '{}' — retrying after 300ms",
            disconnected_name
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
        if !session_live(&session) {
            info!("[MIC_FALLBACK] Session no longer live after retry wait — aborting fallback for '{}'", disconnected_name);
            return;
        }
        #[cfg(target_os = "linux")]
        let fallback = linux_default_device(true).await;
        #[cfg(not(target_os = "linux"))]
        let fallback = default_input_device();
        #[cfg(target_os = "linux")]
        if !session_live(&session) { return; }
        match fallback {
            Ok(dev) if dev.name != disconnected_name => dev.name,
            Ok(dev) => {
                error!(
                    "[MIC_FALLBACK] Default input still '{}' after retry — aborting fallback",
                    dev.name
                );
                report_mic_fallback_failure(&app, &disconnected_name, Some("System default input still reports disconnected device after retry".to_string()));
                return;
            }
            Err(e) => {
                error!("[MIC_FALLBACK] Failed to re-query default input device: {}", e);
                report_mic_fallback_failure(&app, &disconnected_name, Some(format!("Failed to re-query default input: {}", e)));
                return;
            }
        }
    } else {
        fallback_name
    };

    info!(
        "[MIC_FALLBACK] Falling back '{}' → '{}'",
        disconnected_name, fallback_name
    );

    // macOS Core Audio pre-wake for the hot-swap path — before we call the
    // rebuild path (which internally calls `AudioDeviceStart` on the new
    // mic), play 150ms of digital silence through the current system
    // output device to force the Core Audio hardware unit out of its idle
    // power state. Without this, `AudioDeviceStart` can return `noErr` but
    // the IO proc will not fire for 10-30 seconds until some other audio
    // nudges the hardware awake — the "backend idle until you play YouTube"
    // symptom from earlier testing.
    //
    // `wake_audio_connection_for_swap` has a built-in fallback: if the
    // current system device name doesn't enumerate (e.g. the BT output just
    // disappeared), it plays through `default_output_device()` instead,
    // which on macOS will now be the built-in speakers — exactly the
    // hardware unit we want to wake for the fallback mic.
    //
    // Non-fatal: on error we log and proceed to the swap anyway. A failed
    // wake is strictly better than no wake.
    #[cfg(target_os = "macos")]
    {
        // Read from the captured session directly (no manager lock) — this
        // stays correct even if the global manager has since been swapped by
        // a Stop/Start of a different session.
        let sys_device_name = session.get_system_device().map(|d| d.name.clone());
        if let Some(name) = sys_device_name {
            match super::recording_manager::wake_audio_connection_for_swap(&name).await {
                Ok(()) => info!("[MIC_FALLBACK] Pre-swap audio wake completed"),
                Err(e) => warn!(
                    "[MIC_FALLBACK] Pre-swap audio wake failed: {} — proceeding anyway",
                    e
                ),
            }
        } else {
            log::debug!("[MIC_FALLBACK] No system device recorded — skipping pre-swap wake");
        }
    }

    // Stop may have started during the sleeps above — bail before touching
    // the (possibly already taken) manager.
    if !session_live(&session) {
        info!("[MIC_FALLBACK] Recording stopping — aborting fallback for '{}'", disconnected_name);
        return;
    }

    // perform_mic_hot_swap_task performs its own retry-once logic on failure
    // and emits the mic-device-switched / mic-swap-failed events, so we can
    // just delegate here. It does NOT touch MIC_SWAP_IN_PROGRESS internally.
    match perform_mic_hot_swap_task(fallback_name.clone(), &disconnected_name, &session, app.clone()).await {
        Ok(false) => {},
        Ok(true) => {
            info!(
                "[MIC_FALLBACK] Fallback complete: now recording via '{}'",
                fallback_name
            );
            MIC_FALLBACK_FAILED_ATTEMPTS.store(0, Ordering::SeqCst);
        }
        Err(e) => {
            error!("[MIC_FALLBACK] Fallback swap failed: {}", e);
            if !session_live(&session) {
                return;
            }
            report_mic_fallback_failure(&app, &disconnected_name, None);
        }
    }
}

#[cfg(test)]
mod unload_tests {
    use super::{model_to_unload, ModelUnload};

    #[test]
    fn funasr_stop_unloads_the_funasr_engine() {
        assert_eq!(model_to_unload(Some("funasr")), ModelUnload::FunAsr);
    }

    #[test]
    fn each_local_provider_maps_to_its_own_engine() {
        assert_eq!(model_to_unload(Some("localWhisper")), ModelUnload::Whisper);
        assert_eq!(model_to_unload(Some("parakeet")), ModelUnload::Parakeet);
    }

    #[test]
    fn unknown_providers_do_not_fall_back_to_whisper() {
        assert_eq!(model_to_unload(Some("deepgram")), ModelUnload::None);
        assert_eq!(model_to_unload(Some("bogus")), ModelUnload::None);
    }
}

#[cfg(test)]
mod recording_started_tests {
    use super::{recording_started_payload, RecordingManager};
    use std::sync::Mutex;

    #[test]
    fn start_event_carries_the_started_recording_folder() {
        let base = tempfile::tempdir().unwrap();
        let mut started = RecordingManager::new();
        started
            .prepare_meeting_folder_at_for_test(&base.path().to_path_buf(), "Standup")
            .unwrap();
        let folder = started.get_meeting_folder().unwrap();
        assert!(folder.starts_with(base.path()));

        let payload = recording_started_payload(&Mutex::new(Some(started)));
        assert_eq!(payload["folder_path"], folder.to_string_lossy().as_ref());
    }

    #[test]
    fn start_event_has_no_folder_without_a_recording() {
        let payload = recording_started_payload(&Mutex::new(None));
        assert!(payload["folder_path"].is_null());
    }
}

#[cfg(test)]
mod stopping_tests {
    use super::{
        claim_recording_stop, complete_recording_start, matches_stop_session,
        wait_for_transcription_init, RecordingManager, FlagGuard,
    };
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Barrier, Mutex,
    };

    #[tokio::test]
    async fn successful_start_notification_keeps_capture_running() {
        assert!(complete_recording_start(Ok(()), || async {
            panic!("A successful start must not stop capture");
        }).await.is_ok());
    }

    #[tokio::test]
    async fn failed_start_notification_waits_for_capture_to_stop() {
        let recording = AtomicBool::new(true);
        let error = complete_recording_start(Err("Event send failed".to_string()), || async {
            tokio::task::yield_now().await;
            recording.store(false, Ordering::SeqCst);
            Ok(super::StopOutcome::Stopped)
        }).await.unwrap_err();
        assert!(!recording.load(Ordering::SeqCst));
        assert!(error.contains("Event send failed"));
    }

    #[tokio::test]
    async fn failed_start_keeps_both_notification_and_save_errors() {
        let error = complete_recording_start(Err("Event send failed".to_string()), || async {
            Err("Recording save failed".to_string())
        }).await.unwrap_err();
        assert!(error.contains("Event send failed"));
        assert!(error.contains("Recording save failed"));
    }

    #[test]
    fn stopped_worker_cannot_claim_shutdown_or_report_a_fatal_error() {
        let recording = AtomicBool::new(false);
        let stopping = AtomicBool::new(false);
        let manager = Mutex::new(None);
        let session = crate::audio::RecordingState::new();
        assert!(matches!(
            claim_recording_stop(&recording, &stopping, &manager, Some(&session)),
            Err(super::StopOutcome::NotActive)
        ));
        assert!(!stopping.load(Ordering::SeqCst));
    }

    #[test]
    fn stale_worker_cannot_take_a_later_session_or_report_a_fatal_error() {
        let recording = AtomicBool::new(true);
        let stopping = AtomicBool::new(false);
        let manager = Mutex::new(Some(RecordingManager::new()));
        let current = manager.lock().unwrap().as_ref().unwrap().get_state().clone();
        let old = crate::audio::RecordingState::new();
        assert!(matches!(
            claim_recording_stop(&recording, &stopping, &manager, Some(&old)),
            Err(super::StopOutcome::NotActive)
        ));
        assert!(matches_stop_session(
            manager.lock().unwrap().as_ref().map(|manager| manager.get_state()),
            Some(&current),
        ));
        assert!(!stopping.load(Ordering::SeqCst));
    }

    #[test]
    fn current_worker_claims_its_manager_once_before_reporting_an_error() {
        let recording = AtomicBool::new(true);
        let stopping = AtomicBool::new(false);
        let manager = Mutex::new(Some(RecordingManager::new()));
        let current = manager.lock().unwrap().as_ref().unwrap().get_state().clone();
        let owner = claim_recording_stop(&recording, &stopping, &manager, Some(&current));
        assert!(owner.as_ref().unwrap().1.is_some());
        assert!(manager.lock().unwrap().is_none());
        assert!(matches!(
            claim_recording_stop(&recording, &stopping, &manager, Some(&current)),
            Err(super::StopOutcome::AlreadyStopping)
        ));
        drop(owner);
        assert!(!stopping.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn failed_worker_init_preserves_the_error_for_shutdown() {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        sender.send(Err("Model load failed".to_string())).unwrap();
        assert_eq!(
            wait_for_transcription_init(receiver).await,
            Err("Model load failed".to_string())
        );
    }

    #[tokio::test]
    async fn panicked_worker_init_requests_shutdown() {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            let _sender = sender;
            panic!("Model initialization panicked");
        });
        let error = wait_for_transcription_init(receiver).await.unwrap_err();
        assert!(error.contains("exited before initialization finished"));
        assert!(worker.await.unwrap_err().is_panic());
    }

    #[test]
    fn failed_worker_can_stop_only_its_own_session() {
        let failed_session = crate::audio::RecordingState::new();
        let later_session = crate::audio::RecordingState::new();
        assert!(matches_stop_session(Some(&failed_session), Some(&failed_session)));
        assert!(!matches_stop_session(Some(&later_session), Some(&failed_session)));
        assert!(!matches_stop_session(None, Some(&failed_session)));
        assert!(matches_stop_session(Some(&later_session), None));
    }

    #[test]
    fn concurrent_stops_have_only_one_owner() {
        let flag = AtomicBool::new(false);
        let owners = AtomicUsize::new(0);
        let start = Barrier::new(8);
        let finish = Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    let guard = FlagGuard::try_acquire(&flag);
                    if guard.is_some() {
                        owners.fetch_add(1, Ordering::SeqCst);
                    }
                    finish.wait();
                    drop(guard);
                });
            }
        });
        assert_eq!(owners.load(Ordering::SeqCst), 1);
        assert!(!flag.load(Ordering::SeqCst));
        assert!(FlagGuard::try_acquire(&flag).is_some());
    }

    #[test]
    fn unwind_releases_stop_ownership() {
        let flag = AtomicBool::new(false);
        let result = std::panic::catch_unwind(|| {
            let _guard = FlagGuard::try_acquire(&flag).unwrap();
            panic!("stop failed");
        });
        assert!(result.is_err());
        assert!(FlagGuard::try_acquire(&flag).is_some());
    }
}

#[cfg(test)]
mod stop_outcome_tests {
    use super::{recording_stop_errors, transcription_wait_lost_chunks, RecordingStopOutcome};

    #[tokio::test]
    async fn failed_or_timed_out_transcription_worker_marks_transcript_incomplete() {
        let finished = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::spawn(async { Ok(()) }),
        )
        .await;
        assert!(!transcription_wait_lost_chunks(finished));

        let panicked = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::spawn(async { panic!("Injected worker panic") }),
        )
        .await;
        assert!(transcription_wait_lost_chunks(panicked));

        let timed_out = tokio::time::timeout(
            std::time::Duration::from_millis(1),
            tokio::spawn(std::future::pending::<Result<(), String>>()),
        )
        .await;
        assert!(transcription_wait_lost_chunks(timed_out));
    }

    #[tokio::test]
    async fn reported_inner_worker_failure_marks_transcript_incomplete() {
        let failed = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::spawn(async { Err("Inner worker failed".to_string()) }),
        ).await;
        assert!(transcription_wait_lost_chunks(failed));
    }

    #[test]
    fn final_transcript_failure_does_not_become_an_audio_save_failure() {
        let (shutdown_error, transcript_incomplete) = recording_stop_errors(RecordingStopOutcome {
            audio_error: None,
            transcript_error: Some(anyhow::anyhow!("Final VAD flush failed")),
            ..Default::default()
        });
        assert!(shutdown_error.is_none());
        assert!(transcript_incomplete);
    }

    #[test]
    fn audio_and_transcript_failures_are_both_preserved() {
        let (shutdown_error, transcript_incomplete) = recording_stop_errors(RecordingStopOutcome {
            audio_error: Some(anyhow::anyhow!("Capture could not stop")),
            transcript_error: Some(anyhow::anyhow!("Final send failed")),
            ..Default::default()
        });
        assert!(shutdown_error.unwrap().contains("Capture could not stop"));
        assert!(transcript_incomplete);
    }
}

#[cfg(test)]
mod device_resolution_tests {
    use super::*;
    use crate::audio::AudioDevice;
    use anyhow::anyhow;

    fn input(name: &str) -> AudioDevice {
        AudioDevice::new(name.to_string(), DeviceType::Input)
    }

    fn output(name: &str) -> AudioDevice {
        AudioDevice::new(name.to_string(), DeviceType::Output)
    }

    const IDS: [&str; 4] = [
        "alsa_input.usb-1.analog-stereo",
        "Microphone (Realtek High Definition Audio)",
        "MacBook Pro Microphone",
        "Speakers (USB Audio)",
    ];

    #[test]
    fn selected_available_mic_wins_over_the_default() {
        for id in IDS {
            let choice = choose_microphone(
                Some(id),
                |d| d.name == id,
                || Ok(input("some.other.default")),
            );
            match choice {
                MicChoice::Requested(d) => {
                    assert_eq!(d.name, id);
                    assert_eq!(d.device_type, DeviceType::Input);
                }
                _ => panic!("'{id}' should resolve to itself"),
            }
        }
    }

    #[test]
    fn missing_selected_mic_falls_back_to_the_default() {
        let choice = choose_microphone(Some("gone"), |_| false, || Ok(input("def")));
        match choice {
            MicChoice::Default(d) => assert_eq!(d.name, "def"),
            _ => panic!("expected default fallback"),
        }
    }

    #[test]
    fn no_request_follows_the_default_without_enumerating() {
        let choice = choose_microphone(
            None,
            |_| panic!("must not enumerate"),
            || Ok(input("def")),
        );
        assert!(matches!(choice, MicChoice::Default(d) if d.name == "def"));
    }

    #[test]
    fn unavailable_default_is_reported_as_unavailable_not_replaced() {
        let choice = choose_microphone(None, |_| true, || Err(anyhow!("excluded")));
        assert!(matches!(choice, MicChoice::Unavailable(_)));
    }

    #[test]
    fn selected_system_output_wins_over_the_default() {
        for id in IDS {
            let device = choose_system(Some(id), || Ok(output("some.other.default")))
                .expect("a requested output resolves");
            assert_eq!(device.name, id);
            assert_eq!(device.device_type, DeviceType::Output);
        }
    }

    #[test]
    fn no_request_follows_the_default_output() {
        let device = choose_system(None, || Ok(output("def"))).expect("default output");
        assert_eq!(device.name, "def");
        assert!(choose_system(None, || Err(anyhow!("none"))).is_none());
    }

    #[test]
    fn empty_requested_id_follows_the_default() {
        let device = choose_system(Some("  "), || Ok(output("def"))).expect("default output");
        assert_eq!(device.name, "def");
    }
}

#[cfg(test)]
mod stop_ipc_tests {
    use super::StopOutcome;

    #[test]
    fn stop_outcomes_match_the_ipc_contract() {
        for (outcome, wire) in [
            (StopOutcome::Stopped, "stopped"),
            (StopOutcome::AlreadyStopping, "already_stopping"),
            (StopOutcome::NotActive, "not_active"),
        ] {
            assert_eq!(serde_json::to_value(outcome).unwrap(), wire);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_audio_loss_tests {
    use super::linux_audio_loss_expired;
    use tokio::time::{Duration, Instant};

    #[test]
    fn total_loss_gets_ten_seconds_and_any_healthy_role_resets_it() {
        let start = Instant::now();
        let mut since = None;
        assert!(!linux_audio_loss_expired(&mut since, true, start));
        assert!(!linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(9)));
        assert!(linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(10)));
        assert!(!linux_audio_loss_expired(&mut since, false, start + Duration::from_secs(11)));
        assert_eq!(since, None);
        assert!(!linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(12)));
        assert!(!linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(21)));
        assert!(linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(22)));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_recovery_tests {
    use super::*;
    use std::future::ready;
    use super::super::stream::linux_clock_tests::test_stream;

    fn input(name: &str) -> Arc<AudioDevice> {
        Arc::new(AudioDevice::new(name.into(), DeviceType::Input))
    }

    #[tokio::test]
    async fn live_native_source_missing_after_disconnect_uses_default() {
        let mut attempts = (String::new(), 0);
        let replaced = std::cell::Cell::new(false);
        let result = attempt_linux_recovery(true, true, input("missing"), &mut attempts,
            |device| { assert_eq!(device.name, "missing"); ready(Ok(false)) },
            || ready(Ok(AudioDevice::new("replacement".into(), DeviceType::Input))),
            |device| {
                assert_eq!(device.name, "replacement");
                replaced.set(true);
                ready(Ok(()))
            },
        ).await.unwrap();
        assert_eq!(result.expect("a live worker cannot establish source availability").name, "replacement");
        assert!(replaced.get());
        assert_eq!(attempts, (String::new(), 0));
    }

    #[tokio::test]
    async fn live_native_source_reappeared_after_disconnect_is_not_reopened() {
        let mut attempts = ("previous".into(), 2);
        let inspected = std::cell::Cell::new(false);
        let result = attempt_linux_recovery(true, true, input("active"), &mut attempts,
            |_| { inspected.set(true); ready(Ok(true)) },
            || -> std::future::Ready<Result<AudioDevice, String>> { panic!("a present source must remain pinned") },
            |_| -> std::future::Ready<Result<(), String>> { panic!("a live present source must not restart") },
        ).await.unwrap();
        assert!(inspected.get());
        assert!(result.is_none());
        assert_eq!(attempts, ("previous".into(), 2));
    }

    #[tokio::test]
    async fn healthy_native_capture_does_not_inspect_or_replace() {
        let mut attempts = (String::new(), 0);
        let result = attempt_linux_recovery(true, false, input("active"), &mut attempts,
            |_| -> std::future::Ready<Result<bool, String>> { panic!("healthy capture must not enumerate") },
            || -> std::future::Ready<Result<AudioDevice, String>> { panic!("healthy capture must not query the default") },
            |_| std::future::ready(Err("healthy capture must not be replaced".into())),
        ).await.unwrap();
        assert!(result.is_none());
        assert_eq!(attempts, (String::new(), 0));
    }

    #[tokio::test]
    async fn unknown_inventory_does_not_select_a_default_or_replace() {
        for working in [false, true] {
            let mut attempts = ("previous".into(), 2);
            let inspected = std::cell::Cell::new(false);
            let result = attempt_linux_recovery(working, true, input("active"), &mut attempts,
                |_| { inspected.set(true); ready(Err("enumeration unavailable".into())) },
                || -> std::future::Ready<Result<AudioDevice, String>> { panic!("unknown inventory is not confirmed absence") },
                |_| -> std::future::Ready<Result<(), String>> { panic!("unknown inventory must not replace capture") },
            ).await.unwrap();
            assert!(inspected.get());
            assert!(result.is_none());
            assert_eq!(attempts, ("previous".into(), 2));
        }
    }

    #[tokio::test]
    async fn native_recovery_attempts_a_fourth_replacement_and_resets_on_success() {
        for working in [false, true] {
            let replacements = std::cell::Cell::new(0);
            let mut attempts = (String::new(), 0);
            for attempt in 1..=4 {
                let result = attempt_linux_recovery(working, true, input("missing"), &mut attempts,
                    |_| ready(Ok(false)),
                    || ready(Ok(AudioDevice::new("replacement".into(), DeviceType::Input))),
                    |device| {
                        assert_eq!(device.name, "replacement");
                        replacements.set(replacements.get() + 1);
                        std::future::ready(if attempt < 4 { Err("not ready".into()) } else { Ok(()) })
                    },
                ).await;
                assert_eq!(replacements.get(), attempt);
                if attempt < 4 {
                    assert!(result.is_err());
                    assert_eq!(attempts, ("replacement".into(), attempt));
                } else {
                    assert_eq!(result.unwrap().unwrap().name, "replacement");
                    assert_eq!(attempts, (String::new(), 0));
                }
            }
        }
    }

    #[tokio::test]
    async fn present_native_device_is_reopened_without_querying_the_default() {
        let mut attempts = ("active".into(), 3);
        let result = attempt_linux_recovery(false, false, input("active"), &mut attempts,
            |device| { assert_eq!(device.name, "active"); ready(Ok(true)) },
            || -> std::future::Ready<Result<AudioDevice, String>> { panic!("explicit present device must remain pinned") },
            |device| {
                assert_eq!(device.name, "active");
                std::future::ready(Ok(()))
            },
        ).await.unwrap().unwrap();
        assert_eq!(result.name, "active");
        assert_eq!(attempts, (String::new(), 0));
    }

    #[tokio::test]
    async fn unresolved_default_is_retryable_without_replacing_capture() {
        for working in [false, true] {
            let mut attempts = (String::new(), 0);
            for default in [Err("no default".into()), Ok((*input("missing")).clone())] {
                assert!(attempt_linux_recovery(working, true, input("missing"), &mut attempts,
                    |_| ready(Ok(false)), || ready(default),
                    |_| -> std::future::Ready<Result<(), String>> { panic!("an unresolved default must not replace capture") },
                ).await.is_err());
            }
            assert_eq!(attempts, ("missing".into(), 2));
        }
    }

    #[test]
    fn backend_routing_preserves_empty_slot_legacy_retries() {
        use super::super::stream::LinuxStreamKind;
        for failures in [0, 1, MAX_MIC_FALLBACK_ATTEMPTS] {
            assert!(!linux_mic_uses_legacy_recovery(Some(LinuxStreamKind::Pulse), failures));
            assert!(linux_mic_uses_legacy_recovery(Some(LinuxStreamKind::Cpal), failures));
            assert_eq!(linux_mic_uses_legacy_recovery(None, failures), failures > 0);
        }
    }

    #[tokio::test]
    async fn stale_disconnect_cannot_take_a_replacement_microphone() {
        struct Reset {
            manager: Option<RecordingManager>,
            worker: tokio::task::AbortHandle,
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                *RECORDING_MANAGER.lock().unwrap() = self.manager.take();
                self.worker.abort();
            }
        }
        let mut manager = super::super::RecordingManager::new();
        let session = manager.get_state().clone();
        session.start_recording().unwrap();
        let device = Arc::new(AudioDevice::new("replacement".into(), DeviceType::Input));
        let worker = tokio::spawn(std::future::pending());
        let abort = worker.abort_handle();
        let stream = test_stream("replacement", Arc::new(AtomicBool::new(false)), worker);
        manager.set_mic_stream_after_swap(stream, device, None);
        let previous = RECORDING_MANAGER.lock().unwrap().replace(manager);
        let _reset = Reset { manager: previous, worker: abort };
        let result = tokio::time::timeout(std::time::Duration::from_millis(100),
            do_mic_swap("default", "disconnected", &session)).await.unwrap().unwrap();
        assert!(!result);
        let guard = RECORDING_MANAGER.lock().unwrap();
        assert_eq!(guard.as_ref().unwrap().active_stream_count(), 1);
        assert_eq!(session.get_microphone_device().unwrap().name, "replacement");
    }
}
