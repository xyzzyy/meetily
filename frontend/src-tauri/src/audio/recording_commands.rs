// audio/recording_commands.rs
//
// Slim Tauri command layer for recording functionality.
// Delegates to transcription and recording modules for actual implementation.

use anyhow::Result;
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Weak, Mutex,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::task::JoinHandle;

use super::{
    recording_manager::{RecordingStartError, RecordingStopOutcome},
    device_from_id,
    DeviceType,
    default_input_device,   // Get default microphone
    default_output_device,  // Get default system audio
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

// Import transcription modules
use super::transcription::{self, reset_speech_detected_flag};

// Re-export TranscriptUpdate for backward compatibility
pub use super::transcription::TranscriptUpdate;

// ============================================================================
// GLOBAL STATE
// ============================================================================

// Simple recording state tracking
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
/// The session of the latest claimed stop. It stays set after that stop ends, so a
/// late Quit confirmation can detect that another recording has stopped since.
static LAST_STOPPED_SESSION: Mutex<Option<Weak<super::RecordingState>>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitBlockState {
    Ready,
    Recording,
    Saving,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuitStopOutcome {
    ExitNow,
    WaitForSave,
    CancelQuit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveCompletionAction {
    KeepRunning,
    ExitNow,
}

struct PendingSavesState {
    tokens: Vec<String>,
    next_quit_id: u64,
    quit_requests: Vec<u64>,
}

impl PendingSavesState {
    const fn new() -> Self {
        Self {
            tokens: Vec::new(),
            next_quit_id: 0,
            quit_requests: Vec::new(),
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
    use super::{
        claim_recording_stop_for_quit, PendingRecordingSaves, QuitStopClaim, QuitStopOutcome,
        RecordingManager, SaveCompletionAction,
    };
    use std::sync::{atomic::AtomicBool, Arc, Mutex};

    #[test]
    fn a_save_acknowledged_during_shutdown_exits_when_the_stop_is_released() {
        let recording = AtomicBool::new(false);
        let stopping = AtomicBool::new(false);
        let saves = PendingRecordingSaves::default();
        let guard = super::StoppingGuard::try_acquire(&stopping).unwrap();
        let token = saves.begin();
        saves.request_quit_after_save();
        assert_eq!(saves.finish(&token, true, true), SaveCompletionAction::KeepRunning);
        assert!(super::release_stop_and_take_ready_quit(guard, &recording, &saves));
    }

    #[test]
    fn releasing_a_stop_keeps_running_while_its_save_is_pending() {
        let recording = AtomicBool::new(false);
        let stopping = AtomicBool::new(false);
        let saves = PendingRecordingSaves::default();
        let guard = super::StoppingGuard::try_acquire(&stopping).unwrap();
        let token = saves.begin();
        saves.request_quit_after_save();
        assert!(!super::release_stop_and_take_ready_quit(guard, &recording, &saves));
        assert_eq!(saves.finish(&token, true, false), SaveCompletionAction::ExitNow);
    }

    #[test]
    fn stale_quit_confirmation_is_ignored_after_a_newer_recording_stopped() {
        let recording = AtomicBool::new(false);
        let stopping = AtomicBool::new(false);
        let session_a = crate::audio::RecordingState::new();
        let session_b = crate::audio::RecordingState::new();
        let stopping_session = Mutex::new(Some(Arc::downgrade(&session_b)));
        let manager = Mutex::new(None);
        let saves = PendingRecordingSaves::default();
        let confirm_a = || {
            claim_recording_stop_for_quit(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                &saves,
                &session_a,
            )
        };

        assert!(matches!(confirm_a(), QuitStopClaim::CancelQuit));
        let token_b = saves.begin();
        assert!(matches!(confirm_a(), QuitStopClaim::CancelQuit));
        assert_eq!(saves.finish(&token_b, true, false), SaveCompletionAction::KeepRunning);
    }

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

    #[test]
    fn stale_quit_confirmation_ignores_a_newer_active_or_stopping_recording() {
        let recording = AtomicBool::new(true);
        let stopping = AtomicBool::new(false);
        let stopping_session = Mutex::new(None);
        let manager = Mutex::new(Some(RecordingManager::new()));
        let session_b = manager.lock().unwrap().as_ref().unwrap().get_state().clone();
        let session_a = crate::audio::RecordingState::new();
        let saves = PendingRecordingSaves::default();

        // Recording A ended and Recording B is active before confirmation ran.
        assert!(matches!(
            claim_recording_stop_for_quit(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                &saves,
                &session_a,
            ),
            QuitStopClaim::CancelQuit
        ));
        assert!(manager.lock().unwrap().is_some(), "recording B must stay active");

        // Now Recording B begins stopping without a quit request.
        let taken_b = manager.lock().unwrap().take();
        *stopping_session.lock().unwrap() = Some(Arc::downgrade(&session_b));
        stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(
            claim_recording_stop_for_quit(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                &saves,
                &session_a,
            ),
            QuitStopClaim::CancelQuit
        ));
        // Finishing Recording B must not exit because A's stale confirmation was ignored.
        let token_b = saves.begin();
        assert_eq!(
            saves.finish(&token_b, true, false),
            SaveCompletionAction::KeepRunning
        );
        drop(taken_b);
    }

    #[test]
    fn stale_quit_confirmation_preserves_a_later_quit_request_on_recording_b() {
        let recording = AtomicBool::new(true);
        let stopping = AtomicBool::new(true);
        let session_a = crate::audio::RecordingState::new();
        let session_b = crate::audio::RecordingState::new();
        let stopping_session = Mutex::new(Some(Arc::downgrade(&session_b)));
        let manager = Mutex::new(None);
        let saves = PendingRecordingSaves::default();

        // Recording B is stopping and received its own Quit request.
        let token_b = saves.begin();
        let quit_b = saves.request_quit_after_save();

        // Confirming A's stale dialog must not cancel B's Quit request.
        assert!(matches!(
            claim_recording_stop_for_quit(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                &saves,
                &session_a,
            ),
            QuitStopClaim::CancelQuit
        ));
        // Cancelling an unrelated quit request id must also preserve B's request.
        saves.cancel_quit_request(quit_b + 1);
        assert_eq!(
            saves.finish(&token_b, true, false),
            SaveCompletionAction::ExitNow
        );
    }

    #[test]
    fn matching_stopping_session_and_idle_session_request_quit_or_exit() {
        let recording = AtomicBool::new(true);
        let stopping = AtomicBool::new(true);
        let session_a = crate::audio::RecordingState::new();
        let stopping_session = Mutex::new(Some(Arc::downgrade(&session_a)));
        let manager = Mutex::new(None);
        let saves = PendingRecordingSaves::default();

        // Recording A itself is already stopping when A's Quit dialog is confirmed.
        let token_a = saves.begin();
        assert!(matches!(
            claim_recording_stop_for_quit(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                &saves,
                &session_a,
            ),
            QuitStopClaim::AlreadyStoppingSession
        ));
        assert_eq!(
            saves.finish(&token_a, true, false),
            SaveCompletionAction::ExitNow
        );

        // Recording A ended and its save already finished (idle).
        recording.store(false, std::sync::atomic::Ordering::SeqCst);
        stopping.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(
            claim_recording_stop_for_quit(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                &saves,
                &session_a,
            ),
            QuitStopClaim::ExitNow
        ));

        // Recording A ended, no new recording started, and A's save is still pending.
        let token_pending = saves.begin();
        assert!(matches!(
            claim_recording_stop_for_quit(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                &saves,
                &session_a,
            ),
            QuitStopClaim::WaitForSave
        ));
        assert_eq!(
            saves.finish(&token_pending, true, false),
            SaveCompletionAction::ExitNow
        );
        assert_eq!(saves.request_quit_or_exit_now(), QuitStopOutcome::ExitNow);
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
            state.quit_requests.clear();
            return SaveCompletionAction::KeepRunning;
        }
        if !state.quit_requests.is_empty() && state.tokens.is_empty() && !still_blocking {
            state.quit_requests.clear();
            SaveCompletionAction::ExitNow
        } else {
            SaveCompletionAction::KeepRunning
        }
    }

    fn has_pending(&self) -> bool {
        !self.0.lock().unwrap().tokens.is_empty()
    }

    fn request_quit_after_save(&self) -> u64 {
        let mut state = self.0.lock().unwrap();
        state.next_quit_id += 1;
        let id = state.next_quit_id;
        state.quit_requests.push(id);
        id
    }

    fn cancel_pending_quit(&self) {
        self.0.lock().unwrap().quit_requests.clear();
    }

    fn cancel_quit_request(&self, request_id: u64) {
        self.0
            .lock()
            .unwrap()
            .quit_requests
            .retain(|&id| id != request_id);
    }

    fn take_ready_quit(&self, still_blocking: bool) -> bool {
        let mut state = self.0.lock().unwrap();
        if !state.quit_requests.is_empty() && state.tokens.is_empty() && !still_blocking {
            state.quit_requests.clear();
            true
        } else {
            false
        }
    }

    fn request_quit_or_exit_now(&self) -> QuitStopOutcome {
        let mut state = self.0.lock().unwrap();
        if state.tokens.is_empty() {
            state.quit_requests.clear();
            QuitStopOutcome::ExitNow
        } else {
            state.next_quit_id += 1;
            let id = state.next_quit_id;
            state.quit_requests.push(id);
            QuitStopOutcome::WaitForSave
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
    let _ = PENDING_RECORDING_SAVES.request_quit_after_save();
}

pub(crate) fn cancel_pending_quit() {
    PENDING_RECORDING_SAVES.cancel_pending_quit();
}

pub(crate) fn active_recording_session() -> Option<Arc<super::RecordingState>> {
    RECORDING_MANAGER
        .lock()
        .unwrap()
        .as_ref()
        .map(|manager| Arc::clone(manager.get_state()))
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

/// Guard for exclusive stop ownership. Sets the flag on acquisition and clears
/// it on Drop, including during unwind. A failed stop cannot leave the flag
/// set and disable microphone recovery for later recordings.
///
/// This unwind-clears behaviour depends on `panic = "unwind"` (the default).
/// If a release profile ever sets `panic = "abort"`, Drop won't run on panic
/// and the stuck-flag failure mode returns — add a start-time reset then.
struct StoppingGuard<'a> {
    flag: &'a AtomicBool,
}
impl<'a> StoppingGuard<'a> {
    /// Acquire stop ownership only if another stop does not already own it.
    #[cfg(test)]
    fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self { flag })
    }
}
impl Drop for StoppingGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

fn is_session(
    stopped: Option<&Weak<super::RecordingState>>,
    expected: &Arc<super::RecordingState>,
) -> bool {
    stopped.map_or(false, |stopped| std::ptr::eq(stopped.as_ptr(), Arc::as_ptr(expected)))
}

/// Release stop ownership, then report whether a deferred Quit is now ready. The
/// frontend can acknowledge the save while the stop is still held, and that
/// acknowledgement cannot exit the app.
fn release_stop_and_take_ready_quit(
    guard: StoppingGuard<'_>,
    recording: &AtomicBool,
    pending_saves: &PendingRecordingSaves,
) -> bool {
    let stopping = guard.flag;
    drop(guard);
    pending_saves.take_ready_quit(
        recording.load(Ordering::SeqCst) || stopping.load(Ordering::SeqCst),
    )
}

/// Shared start-path finalize. Both start commands MUST call this so a new
/// start path can't silently ship with a per-session flag left unreset (e.g.
/// the mic-recovery budget already exhausted).
fn finalize_recording_start() {
    info!("🔍 Setting IS_RECORDING to true and resetting SPEECH_DETECTED_EMITTED");
    cancel_pending_quit();
    IS_RECORDING.store(true, Ordering::SeqCst);
    MIC_FALLBACK_FAILED_ATTEMPTS.store(0, Ordering::SeqCst); // fresh mic-recovery budget per session
    reset_speech_detected_flag(); // reset speech-detected emit latch for the new session
}

// Global recording manager and transcription task to keep them alive during recording
static RECORDING_MANAGER: Mutex<Option<RecordingManager>> = Mutex::new(None);
static TRANSCRIPTION_TASK: Mutex<Option<JoinHandle<Result<(), String>>>> = Mutex::new(None);

// Listener ID for proper cleanup - prevents microphone from staying active after recording stops
static TRANSCRIPT_LISTENER_ID: Mutex<Option<tauri::EventId>> = Mutex::new(None);

const TRANSCRIPTION_RUNTIME_START_ERROR_CODE: &str =
    "TRANSCRIPTION_RUNTIME_INITIALIZATION_FAILED";
const TRANSCRIPTION_RUNTIME_USER_MESSAGE: &str = "Speech recognition could not initialize. Restart Meetily. If the problem continues, repair or reinstall the app.";

// ============================================================================
// PUBLIC TYPES
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct RecordingArgs {
    pub save_path: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct TranscriptionStatus {
    pub chunks_in_queue: usize,
    pub is_processing: bool,
    pub last_activity_ms: u64,
}

fn map_recording_start_error<R: Runtime>(
    app: &AppHandle<R>,
    error: RecordingStartError,
) -> String {
    crate::tray::update_tray_menu(app);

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

// ============================================================================
// DEVICE RESOLUTION
// ============================================================================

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

// ============================================================================
// RECORDING COMMANDS
// ============================================================================

/// Start recording with default devices
pub async fn start_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    start_recording_with_meeting_name(app, None).await
}

/// Start recording with default devices and optional meeting name
pub async fn start_recording_with_meeting_name<R: Runtime>(
    app: AppHandle<R>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    info!(
        "Starting recording with default devices; meeting_name_configured={}",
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

    // Check if already recording
    let current_recording_state = IS_RECORDING.load(Ordering::SeqCst);
    info!("🔍 IS_RECORDING state check: {}", current_recording_state);
    if current_recording_state || IS_RECORDING_STOPPING.load(Ordering::SeqCst) {
        return Err("Recording already in progress".to_string());
    }

    if let Err(error) = crate::ensure_onnx_runtime_available() {
        return Err(map_recording_start_error(
            &app,
            RecordingStartError::TranscriptionRuntime(error),
        ));
    }

    // Validate that transcription models are available before starting recording
    info!("🔍 Validating transcription model availability before starting recording...");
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
    info!("✅ Transcription model validation passed");

    // Notify frontend that startup has begun (surfaces STARTING state)
    app.emit("recording-starting", serde_json::json!({
        "message": "Recording initialization started"
    })).map_err(|e| e.to_string())?;

    // Load recording preferences to get auto_save AND device preferences
    let (auto_save, preferred_mic_name, preferred_system_name) =
        match super::recording_preferences::load_recording_preferences(&app).await {
            Ok(prefs) => {
                info!("📋 Loaded recording preferences: auto_save={}, preferred_mic={:?}, preferred_system={:?}",
                      prefs.auto_save, prefs.preferred_mic_device, prefs.preferred_system_device);
                let (mic, system) = prefs.start_device_selection(
                    prefs.preferred_mic_device.clone(),
                    prefs.preferred_system_device.clone(),
                    cfg!(target_os = "linux"),
                )?;
                (prefs.auto_save, mic, system)
            }
            Err(e) => {
                return Err(format!("Failed to load recording preferences: {}", e));
            }
        };

    #[cfg(target_os = "linux")]
    let (microphone_device, system_device) = resolve_linux_devices_for_start(&app, preferred_mic_name.as_deref(), preferred_system_name.as_deref()).await?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let microphone_device = resolve_mic_or_default(&app, preferred_mic_name.as_deref());

    #[cfg(not(target_os = "linux"))]
    let system_device = resolve_system_for_start(&app, preferred_system_name.as_deref());

    #[cfg(target_os = "macos")]
    prepare_audio_for_recording(system_device.as_deref()).await?;

    #[cfg(target_os = "macos")]
    let microphone_device = resolve_mic_or_default(&app, preferred_mic_name.as_deref());

    // Async-first approach - no more blocking operations!
    info!("🚀 Starting async recording initialization");

    // Create new recording manager only after startup validation succeeds
    let mut manager = RecordingManager::new();
    let diarization_enabled = crate::diarization::commands::diarization_enabled_for_app(&app).await;
    manager.set_diarization_enabled(diarization_enabled);

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        // Example: Meeting 2025-10-03_08-25-23
        let now = chrono::Local::now();
        format!("Meeting {}", now.format("%Y-%m-%d_%H-%M-%S"))
    });
    manager.set_meeting_name(Some(effective_meeting_name));

    #[cfg(target_os = "linux")]
    {
        let cancel = Arc::new(AtomicBool::new(START_GENERATION.load(Ordering::SeqCst) != start_generation));
        *START_CANCEL.lock().unwrap() = Some(cancel.clone());
        *manager.get_state().capture_cancel.lock().unwrap() = cancel;
    }
    // Set up error callback
    let app_for_error = app.clone();
    manager.set_error_callback(move |error| {
        let _ = app_for_error.emit("recording-error", error.user_message());
        #[cfg(target_os = "linux")]
        let _ = app_for_error.emit("linux-audio-notice", serde_json::json!({"error": true, "message": error.user_message()}));
    });

    // Start recording with resolved devices (replaces start_recording_with_defaults_and_auto_save call)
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
    if let (Some(requested), Some(active)) = (preferred_system_name.as_deref(), manager.get_state().get_system_device()) {
        if requested != active.name {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false, "message": format!("System audio switched to {} for this meeting.", super::devices::device_label(&active.name))}));
        }
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (preferred_mic_name.as_deref(), manager.get_state().get_microphone_device()) {
        if requested != active.name {
            let _ = app.emit("mic-device-switched", serde_json::json!({"device_name": active.name, "device_label": super::devices::device_label(&active.name)}));
        }
    }
    // Take the device event receiver BEFORE storing manager globally.
    // A background task will process device events (hot-swap) without frontend polling.
    let device_event_receiver = manager.take_device_event_receiver();
    let session = manager.get_state().clone();

    // Store the manager globally to keep it alive
    {
        let mut global_manager = RECORDING_MANAGER.lock().unwrap();
        *global_manager = Some(manager);
    }

    // Spawn background device event processor (mic-disconnect fallback).
    if let Some(receiver) = device_event_receiver {
        spawn_device_event_processor(app.clone(), receiver, session.clone(), (preferred_mic_name.is_none(), preferred_system_name.is_none()));
    }

    // Flip recording live + reset per-session flags (speech-detected latch,
    // mic-recovery budget). Shared with the other start path — see helper.
    finalize_recording_start();

    // CRITICAL: Listen for transcript-update events and save to recording manager
    // This enables transcript history persistence for page reload sync
    // Store listener ID for cleanup during stop_recording to ensure microphone is released
    {
        use tauri::Listener;
        let listener_id = app.listen("transcript-update", move |event: tauri::Event| {
            // Parse the transcript update from the event payload
            if let Ok(update) = serde_json::from_str::<TranscriptUpdate>(event.payload()) {
                // Create structured transcript segment
                let segment = update.into();

                // Save to recording manager
                if let Ok(manager_guard) = RECORDING_MANAGER.lock() {
                    if let Some(manager) = manager_guard.as_ref() {
                        manager.add_transcript_segment(segment);
                    }
                }
            }
        });
        let mut global_listener = TRANSCRIPT_LISTENER_ID.lock().unwrap();
        *global_listener = Some(listener_id);
        info!("✅ Transcript-update event listener registered for history persistence");
    }

    // Emit success event
    let start_event_result = app.emit(
        "recording-started",
        recording_started_payload(
            &RECORDING_MANAGER,
            "Recording started successfully with parallel processing",
            ["Default Microphone".to_string(), "Default System Audio".to_string()],
        ),
    )
    .map_err(|e| e.to_string());

    // Update tray menu to reflect recording state
    crate::tray::update_tray_menu(&app);

    // Keep every resource under shutdown control before returning a start error.
    start_managed_transcription(app.clone(), transcription_receiver, session.clone());
    drop(engine_lifecycle_guard);
    complete_recording_start(start_event_result, || {
        stop_recording_session(app, Some(session), None, Some(false))
    }).await?;

    info!("✅ Recording started successfully with async-first approach");

    Ok(())
}

/// Start recording with specific devices
pub async fn start_recording_with_devices<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
) -> Result<(), String> {
    start_recording_with_devices_and_meeting(app, mic_device_name, system_device_name, None).await
}

/// Start recording with specific devices and optional meeting name
pub async fn start_recording_with_devices_and_meeting<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    info!(
        "Starting recording with specific devices; microphone_configured={}, system_audio_configured={}, meeting_name_configured={}",
        mic_device_name.is_some(),
        system_device_name.is_some(),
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

    // Check if already recording
    let current_recording_state = IS_RECORDING.load(Ordering::SeqCst);
    info!("🔍 IS_RECORDING state check: {}", current_recording_state);
    if current_recording_state || IS_RECORDING_STOPPING.load(Ordering::SeqCst) {
        return Err("Recording already in progress".to_string());
    }

    if let Err(error) = crate::ensure_onnx_runtime_available() {
        return Err(map_recording_start_error(
            &app,
            RecordingStartError::TranscriptionRuntime(error),
        ));
    }

    // Validate that transcription models are available before starting recording
    info!("🔍 Validating transcription model availability before starting recording...");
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
    info!("✅ Transcription model validation passed");

    // Notify frontend that startup has begun (surfaces STARTING state)
    app.emit("recording-starting", serde_json::json!({
        "message": "Recording initialization started"
    })).map_err(|e| e.to_string())?;

    let prefs = super::recording_preferences::load_recording_preferences(&app).await
        .map_err(|e| format!("Failed to load recording preferences: {}", e))?;
    let (mic_device_name, system_device_name) = super::recording_preferences::resolve_start_devices(&prefs, mic_device_name, system_device_name).await?;
    let auto_save = prefs.auto_save;

    #[cfg(target_os = "linux")]
    let (mic_device, system_device) = resolve_linux_devices_for_start(&app, mic_device_name.as_deref(), system_device_name.as_deref()).await?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let mic_device = resolve_mic_or_default(&app, mic_device_name.as_deref());

    #[cfg(not(target_os = "linux"))]
    let system_device = resolve_system_for_start(&app, system_device_name.as_deref());

    #[cfg(target_os = "macos")]
    prepare_audio_for_recording(system_device.as_deref()).await?;

    #[cfg(target_os = "macos")]
    let mic_device = resolve_mic_or_default(&app, mic_device_name.as_deref());

    // Async-first approach for custom devices - no more blocking operations!
    info!("🚀 Starting async recording initialization with custom devices");

    // Create new recording manager
    let mut manager = RecordingManager::new();
    let diarization_enabled = crate::diarization::commands::diarization_enabled_for_app(&app).await;
    manager.set_diarization_enabled(diarization_enabled);

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        let now = chrono::Local::now();
        format!("Meeting {}", now.format("%Y-%m-%d_%H-%M-%S"))
    });
    manager.set_meeting_name(Some(effective_meeting_name));

    #[cfg(target_os = "linux")]
    {
        let cancel = Arc::new(AtomicBool::new(START_GENERATION.load(Ordering::SeqCst) != start_generation));
        *START_CANCEL.lock().unwrap() = Some(cancel.clone());
        *manager.get_state().capture_cancel.lock().unwrap() = cancel;
    }
    // Set up error callback
    let app_for_error = app.clone();
    manager.set_error_callback(move |error| {
        let _ = app_for_error.emit("recording-error", error.user_message());
        #[cfg(target_os = "linux")]
        let _ = app_for_error.emit("linux-audio-notice", serde_json::json!({"error": true, "message": error.user_message()}));
    });

    // Start recording with specified devices and auto_save setting
    let transcription_receiver = manager
        .start_recording(mic_device, system_device, auto_save)
        .await
        .map_err(|error| map_recording_start_error(&app, error))?;

    #[cfg(target_os = "linux")]
    if START_GENERATION.load(Ordering::SeqCst) != start_generation {
        manager.cleanup_without_save().await;
        return Err("Recording startup cancelled".into());
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (system_device_name.as_deref(), manager.get_state().get_system_device()) {
        if requested != active.name {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false, "message": format!("System audio switched to {} for this meeting.", super::devices::device_label(&active.name))}));
        }
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (mic_device_name.as_deref(), manager.get_state().get_microphone_device()) {
        if requested != active.name {
            let _ = app.emit("mic-device-switched", serde_json::json!({"device_name": active.name, "device_label": super::devices::device_label(&active.name)}));
        }
    }
    // Take the device event receiver BEFORE storing manager globally.
    // A background task will process device events (hot-swap) without frontend polling.
    let device_event_receiver = manager.take_device_event_receiver();
    let session = manager.get_state().clone();

    // Store the manager globally to keep it alive
    {
        let mut global_manager = RECORDING_MANAGER.lock().unwrap();
        *global_manager = Some(manager);
    }

    // Spawn background device event processor (mic-disconnect fallback).
    if let Some(receiver) = device_event_receiver {
        spawn_device_event_processor(app.clone(), receiver, session.clone(), (mic_device_name.is_none(), system_device_name.is_none()));
    }

    // Flip recording live + reset per-session flags (speech-detected latch,
    // mic-recovery budget). Shared with the other start path — see helper.
    finalize_recording_start();

    // CRITICAL: Listen for transcript-update events and save to recording manager
    // This enables transcript history persistence for page reload sync
    // Store listener ID for cleanup during stop_recording to ensure microphone is released
    {
        use tauri::Listener;
        let listener_id = app.listen("transcript-update", move |event: tauri::Event| {
            // Parse the transcript update from the event payload
            if let Ok(update) = serde_json::from_str::<TranscriptUpdate>(event.payload()) {
                // Create structured transcript segment
                let segment = update.into();

                // Save to recording manager
                if let Ok(manager_guard) = RECORDING_MANAGER.lock() {
                    if let Some(manager) = manager_guard.as_ref() {
                        manager.add_transcript_segment(segment);
                    }
                }
            }
        });
        let mut global_listener = TRANSCRIPT_LISTENER_ID.lock().unwrap();
        *global_listener = Some(listener_id);
        info!("✅ Transcript-update event listener registered for history persistence");
    }

    // Emit success event
    let start_event_result = app.emit(
        "recording-started",
        recording_started_payload(
            &RECORDING_MANAGER,
            "Recording started with custom devices and parallel processing",
            [
                mic_device_name.unwrap_or_else(|| "Default Microphone".to_string()),
                system_device_name.unwrap_or_else(|| "Default System Audio".to_string()),
            ],
        ),
    )
    .map_err(|e| e.to_string());

    // Update tray menu to reflect recording state
    crate::tray::update_tray_menu(&app);

    // Keep every resource under shutdown control before returning a start error.
    start_managed_transcription(app.clone(), transcription_receiver, session.clone());
    drop(engine_lifecycle_guard);
    complete_recording_start(start_event_result, || {
        stop_recording_session(app, Some(session), None, Some(false))
    }).await?;

    info!("✅ Recording started with custom devices using async-first approach");

    Ok(())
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
            if let Err(error) = stop_recording_session(app, Some(session), Some(error), Some(false)).await {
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
    stopping_session: &Mutex<Option<Weak<super::RecordingState>>>,
    manager: &Mutex<Option<RecordingManager>>,
    expected: Option<&Arc<super::RecordingState>>,
) -> Result<(StoppingGuard<'a>, Option<RecordingManager>), StopOutcome> {
    if !recording.load(Ordering::SeqCst) {
        return Err(StopOutcome::NotActive);
    }
    let mut manager = manager.lock().unwrap();
    let mut active_stopping = stopping_session.lock().unwrap();
    if stopping.load(Ordering::SeqCst) {
        return if expected.map_or(true, |expected| is_session(active_stopping.as_ref(), expected)) {
            Err(StopOutcome::AlreadyStopping)
        } else {
            Err(StopOutcome::NotActive)
        };
    }
    if !recording.load(Ordering::SeqCst)
        || !matches_stop_session(manager.as_ref().map(|manager| manager.get_state()), expected)
    {
        return Err(StopOutcome::NotActive);
    }
    let taken = manager.take();
    *active_stopping = taken.as_ref().map(|manager| Arc::downgrade(manager.get_state()));
    stopping.store(true, Ordering::SeqCst);
    Ok((
        StoppingGuard { flag: stopping },
        taken,
    ))
}

enum QuitStopClaim<'a> {
    Claimed {
        guard: StoppingGuard<'a>,
        manager: Option<RecordingManager>,
        quit_request_id: u64,
    },
    AlreadyStoppingSession,
    ExitNow,
    WaitForSave,
    CancelQuit,
}

/// Atomically match a Quit dialog confirmation against its original recording
/// session so a stale dialog never stops a later recording, waits on a later
/// recording's shutdown, or cancels another session's pending Quit request.
fn claim_recording_stop_for_quit<'a>(
    recording: &AtomicBool,
    stopping: &'a AtomicBool,
    stopping_session: &Mutex<Option<Weak<super::RecordingState>>>,
    manager: &Mutex<Option<RecordingManager>>,
    pending_saves: &PendingRecordingSaves,
    expected: &Arc<super::RecordingState>,
) -> QuitStopClaim<'a> {
    let mut manager = manager.lock().unwrap();
    let mut active_stopping = stopping_session.lock().unwrap();
    if stopping.load(Ordering::SeqCst) {
        if is_session(active_stopping.as_ref(), expected) {
            let _ = pending_saves.request_quit_after_save();
            return QuitStopClaim::AlreadyStoppingSession;
        }
        return QuitStopClaim::CancelQuit;
    }
    if recording.load(Ordering::SeqCst) {
        if !matches_stop_session(manager.as_ref().map(|m| m.get_state()), Some(expected)) {
            return QuitStopClaim::CancelQuit;
        }
        let taken = manager.take();
        *active_stopping = taken.as_ref().map(|m| Arc::downgrade(m.get_state()));
        stopping.store(true, Ordering::SeqCst);
        let quit_request_id = pending_saves.request_quit_after_save();
        return QuitStopClaim::Claimed {
            guard: StoppingGuard { flag: stopping },
            manager: taken,
            quit_request_id,
        };
    }
    // Another recording stopped after this dialog opened.
    if active_stopping.is_some() && !is_session(active_stopping.as_ref(), expected) {
        return QuitStopClaim::CancelQuit;
    }
    match pending_saves.request_quit_or_exit_now() {
        QuitStopOutcome::ExitNow => QuitStopClaim::ExitNow,
        QuitStopOutcome::WaitForSave => QuitStopClaim::WaitForSave,
        QuitStopOutcome::CancelQuit => QuitStopClaim::CancelQuit,
    }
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

/// Stop one specific recording session from the Quit confirmation dialog so a
/// stale confirmation cannot stop a later recording, wait on a later
/// recording's shutdown, or cancel another session's pending Quit request.
pub(crate) async fn stop_recording_session_for_quit<R: Runtime>(
    app: AppHandle<R>,
    _args: RecordingArgs,
    expected_session: Arc<super::RecordingState>,
) -> Result<QuitStopOutcome, String> {
    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    let (stopping_guard, manager_for_cleanup, quit_request_id) =
        match claim_recording_stop_for_quit(
            &IS_RECORDING,
            &IS_RECORDING_STOPPING,
            &LAST_STOPPED_SESSION,
            &RECORDING_MANAGER,
            &PENDING_RECORDING_SAVES,
            &expected_session,
        ) {
            QuitStopClaim::Claimed {
                guard,
                manager,
                quit_request_id,
            } => (guard, manager, quit_request_id),
            QuitStopClaim::AlreadyStoppingSession | QuitStopClaim::WaitForSave => {
                return Ok(QuitStopOutcome::WaitForSave);
            }
            QuitStopClaim::ExitNow => return Ok(QuitStopOutcome::ExitNow),
            QuitStopClaim::CancelQuit => return Ok(QuitStopOutcome::CancelQuit),
        };

    match complete_claimed_recording_stop(
        app,
        stopping_guard,
        manager_for_cleanup,
        engine_lifecycle_guard,
        None,
        Some(true),
    )
    .await
    {
        Ok(StopOutcome::Stopped) => Ok(QuitStopOutcome::WaitForSave),
        Ok(StopOutcome::AlreadyStopping | StopOutcome::NotActive) => {
            PENDING_RECORDING_SAVES.cancel_quit_request(quit_request_id);
            Ok(QuitStopOutcome::CancelQuit)
        }
        Err(error) => {
            PENDING_RECORDING_SAVES.cancel_quit_request(quit_request_id);
            Err(error)
        }
    }
}

/// `complete_event` is the `recording-stop-complete` payload this stop sends
/// itself: `None` when the caller handles post-processing, `Some(false)` to
/// keep a failed recording out of the database, `Some(true)` to save it.
async fn stop_recording_session<R: Runtime>(
    app: AppHandle<R>,
    expected_session: Option<Arc<super::RecordingState>>,
    fatal_error: Option<String>,
    complete_event: Option<bool>,
) -> Result<StopOutcome, String> {
    info!(
        "🛑 Starting optimized recording shutdown - ensuring ALL transcript chunks are preserved"
    );

    // A manual Stop also cancels a Linux startup that is still waiting on
    // native capture. Start holds the lifecycle lock until it finishes.
    #[cfg(target_os = "linux")]
    if expected_session.is_none() {
        cancel_linux_start();
    }

    // Wait for start to store the manager, worker, and listener together.
    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;

    let (stopping_guard, manager_for_cleanup) = match claim_recording_stop(
        &IS_RECORDING,
        &IS_RECORDING_STOPPING,
        &LAST_STOPPED_SESSION,
        &RECORDING_MANAGER,
        expected_session.as_ref(),
    ) {
        Ok(claim) => claim,
        Err(outcome) => return Ok(outcome),
    };

    complete_claimed_recording_stop(
        app,
        stopping_guard,
        manager_for_cleanup,
        engine_lifecycle_guard,
        fatal_error,
        complete_event,
    )
    .await
}

async fn complete_claimed_recording_stop<R: Runtime>(
    app: AppHandle<R>,
    stopping_guard: StoppingGuard<'static>,
    manager_for_cleanup: Option<RecordingManager>,
    engine_lifecycle_guard: tokio::sync::OwnedMutexGuard<()>,
    fatal_error: Option<String>,
    complete_event: Option<bool>,
) -> Result<StopOutcome, String> {
    #[cfg(target_os = "linux")]
    {
        cancel_linux_start();
        if let Some(manager) = manager_for_cleanup.as_ref() {
            manager.request_capture_finish();
        }
    }

    // Only the owner may report this fatal error. A delayed failure must not
    // open the model selector after its recording stopped or a new one started.
    if let Some(error) = fatal_error {
        let _ = app.emit("transcription-error", serde_json::json!({
            "error": error,
            "userMessage": "Speech recognition failed. Recording is stopping. Check your model settings.",
            "actionable": true,
            "phase": "active"
        }));
    }
    // Model unload below can acquire this lock. Release it before waiting for
    // worker completion or doing any engine cleanup.
    drop(engine_lifecycle_guard);

    // Emit shutdown progress to frontend
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "stopping_audio",
            "message": "Stopping audio capture...",
            "progress": 20
        }),
    );

    // Step 1: Stop audio capture immediately (no more new chunks) with proper error handling
    let stop_result = if let Some(mut manager) = manager_for_cleanup {
        // Use FORCE FLUSH to immediately process all accumulated audio - eliminates 30s delay!
        info!("🚀 Using FORCE FLUSH to eliminate pipeline accumulation delays");
        let result = manager.stop_streams_and_force_flush().await;
        // Store manager back for later cleanup
        let manager_for_cleanup = Some(manager);
        (result, manager_for_cleanup)
    } else {
        warn!("No recording manager found to stop");
        (RecordingStopOutcome::default(), None)
    };

    let (mut stop_result, manager_for_cleanup) = stop_result;

    if let Some(error) = stop_result.capture_warning.take() {
        let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true,
            "message": format!("Some queued audio could not be preserved: {error:#}. Saving the available recording.")}));
    }
    let (shutdown_error, mut transcript_incomplete) = recording_stop_errors(stop_result);

    // Step 1.5: Clean up transcript listener to release microphone
    // Unlisten transcript-update event to prevent lingering references
    {
        use tauri::Listener;
        if let Some(listener_id) = TRANSCRIPT_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(listener_id);
            info!("✅ Transcript-update listener removed");
        }
    }

    // Step 2: Signal transcription workers to finish processing ALL queued chunks
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "processing_transcripts",
            "message": "Processing remaining transcript chunks...",
            "progress": 40
        }),
    );

    // Wait for transcription task with enhanced progress monitoring (NO TIMEOUT - we must process all chunks)
    let transcription_task = {
        let mut global_task = TRANSCRIPTION_TASK.lock().unwrap();
        global_task.take()
    };

    if let Some(task_handle) = transcription_task {
        info!("⏳ Waiting for ALL transcription chunks to be processed (no timeout - preserving every chunk)");

        // Enhanced progress monitoring during shutdown
        let progress_app = app.clone();
        let progress_task = tokio::spawn(async move {
            let last_update = std::time::Instant::now();

            loop {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

                // Emit periodic progress updates during shutdown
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

        // Stop progress monitoring
        progress_task.abort();
    } else {
        info!("ℹ️ No transcription task found to wait for");
    }

    // Step 3: Now safely unload Whisper model after ALL chunks are processed
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "unloading_model",
            "message": "Unloading speech recognition model...",
            "progress": 70
        }),
    );

    info!("🧠 All transcript chunks processed. Now safely unloading transcription model...");

    // Determine which provider was used and unload the appropriate model (with timeout)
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
        ModelUnload::Parakeet => {
            info!("🦜 Unloading Parakeet model...");
            let engine_clone = {
                let engine_guard = crate::parakeet_engine::commands::PARAKEET_ENGINE
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                engine_guard.as_ref().cloned()
            };

            if let Some(engine) = engine_clone {
                let current_model = engine
                    .get_current_model()
                    .await
                    .unwrap_or_else(|| "unknown".to_string());
                info!("Current Parakeet model before unload: '{}'", current_model);

                if engine.unload_model().await {
                    info!(
                        "✅ Parakeet model '{}' unloaded successfully",
                        current_model
                    );
                } else {
                    warn!("⚠️ Failed to unload Parakeet model '{}'", current_model);
                }
            } else {
                warn!("⚠️ No Parakeet engine found to unload model");
            }
        }
        ModelUnload::FunAsr => {
            info!("Unloading FUN-ASR model...");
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
        ModelUnload::Whisper => {
            info!("🎤 Unloading Whisper model...");
            let engine_clone = {
                let engine_guard = crate::whisper_engine::commands::WHISPER_ENGINE
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                engine_guard.as_ref().cloned()
            };

            if let Some(engine) = engine_clone {
                let current_model = engine
                    .get_current_model()
                    .await
                    .unwrap_or_else(|| "unknown".to_string());
                info!("Current Whisper model before unload: '{}'", current_model);

                if engine.unload_model().await {
                    info!("✅ Whisper model '{}' unloaded successfully", current_model);
                } else {
                    warn!("⚠️ Failed to unload Whisper model '{}'", current_model);
                }
            } else {
                warn!("⚠️ No Whisper engine found to unload model");
            }
        }
        ModelUnload::None => {
            warn!("⚠️ Unrecognized transcription provider; leaving local models loaded");
        }
    }

    // Step 4: Finalize recording state and cleanup resources safely
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "finalizing",
            "message": "Finalizing recording and cleaning up resources...",
            "progress": 90
        }),
    );

    // Perform final cleanup with the manager if available
    let (meeting_folder, meeting_name, save_error) = if let Some(mut manager) = manager_for_cleanup {
        info!("🧹 Performing final cleanup and saving recording data");

        // Extract meeting info BEFORE async operations
        let meeting_folder = manager.get_meeting_folder();
        let meeting_name = manager.get_meeting_name();

        let save_error = match tokio::time::timeout(
            tokio::time::Duration::from_secs(300),
            manager.save_recording_only(&app),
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

    // Set recording flag to false
    info!("🔍 Setting IS_RECORDING to false");
    IS_RECORDING.store(false, Ordering::SeqCst);
    // IS_RECORDING_STOPPING is cleared when stopping_guard drops.

    // Step 4.5: Prepare metadata for frontend (NO database save)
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

    // Database save removed - frontend will handle this after receiving all transcripts
    info!("ℹ️ Skipping database save in Rust - frontend will save after all transcripts received");

    let transcript_warning = transcript_incomplete.then(|| {
        let location = meeting_folder.as_ref()
            .map(|folder| format!(" Recording folder: {}.", folder.display()))
            .unwrap_or_default();
        format!(
            "The final transcript may be incomplete. If saved audio is available, use Enhance in the meeting to transcribe it again.{location}"
        )
    });

    // Step 5: Complete shutdown
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": if save_error.is_some() { "error" } else if transcript_warning.is_some() { "warning" } else { "complete" },
            "message": save_error.as_deref().or(transcript_warning.as_deref())
                .unwrap_or("Recording stopped successfully"),
            "progress": 100
        }),
    );

    // Emit final stop event with folder_path and meeting_name for frontend to save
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

    // Update tray menu to reflect stopped state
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
    if release_stop_and_take_ready_quit(stopping_guard, &IS_RECORDING, &PENDING_RECORDING_SAVES) {
        info!("Recording save completed during shutdown; exiting as requested");
        app.exit(0);
    }
    Ok(StopOutcome::Stopped)
}

/// Check if recording is active
pub async fn is_recording() -> bool {
    IS_RECORDING.load(Ordering::SeqCst)
}

/// Get recording statistics
pub async fn get_transcription_status() -> TranscriptionStatus {
    TranscriptionStatus {
        chunks_in_queue: 0,
        is_processing: IS_RECORDING.load(Ordering::SeqCst),
        last_activity_ms: 0,
    }
}

/// Pause the current recording
#[tauri::command]
pub async fn pause_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    info!("Pausing recording");

    // Check if currently recording
    if !IS_RECORDING.load(Ordering::SeqCst) {
        return Err("No recording is currently active".to_string());
    }

    // Access the recording manager and pause it
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        manager.pause_recording().map_err(|e| e.to_string())?;

        // Emit pause event to frontend
        app.emit(
            "recording-paused",
            serde_json::json!({
                "message": "Recording paused"
            }),
        )
        .map_err(|e| e.to_string())?;

        // Update tray menu to reflect paused state
        crate::tray::update_tray_menu(&app);

        info!("Recording paused successfully");
        Ok(())
    } else {
        Err("No recording manager found".to_string())
    }
}

/// Resume the current recording
#[tauri::command]
pub async fn resume_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    info!("Resuming recording");

    // Check if currently recording
    if !IS_RECORDING.load(Ordering::SeqCst) {
        return Err("No recording is currently active".to_string());
    }

    // Access the recording manager and resume it
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        manager.resume_recording().map_err(|e| e.to_string())?;

        // Emit resume event to frontend
        app.emit(
            "recording-resumed",
            serde_json::json!({
                "message": "Recording resumed"
            }),
        )
        .map_err(|e| e.to_string())?;

        // Update tray menu to reflect resumed state
        crate::tray::update_tray_menu(&app);

        info!("Recording resumed successfully");
        Ok(())
    } else {
        Err("No recording manager found".to_string())
    }
}

/// Check if recording is currently paused
#[tauri::command]
pub async fn is_recording_paused() -> bool {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        manager.is_paused()
    } else {
        false
    }
}

/// Get detailed recording state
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
            "active_duration": manager.get_active_recording_duration(),
            "total_pause_duration": manager.get_total_pause_duration(),
            "current_pause_duration": manager.get_current_pause_duration()
        })
    } else {
        serde_json::json!({
            "is_recording": is_recording,
            "is_paused": false,
            "is_active": false,
            "recording_duration": null,
            "active_duration": null,
            "total_pause_duration": 0.0,
            "current_pause_duration": null
        })
    }
}

/// Get the meeting folder path for the current recording
/// Returns the path if a meeting name was set and folder structure initialized
#[tauri::command]
pub async fn get_meeting_folder_path() -> Result<Option<String>, String> {
    Ok(meeting_folder_of(&RECORDING_MANAGER))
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
fn recording_started_payload(
    manager: &Mutex<Option<RecordingManager>>,
    message: &str,
    devices: [String; 2],
) -> serde_json::Value {
    serde_json::json!({
        "message": message,
        "devices": devices,
        "workers": 3,
        "folder_path": meeting_folder_of(manager)
    })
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

// ============================================================================
// DEVICE MONITORING COMMANDS (AirPods/Bluetooth disconnect/reconnect support)
// ============================================================================

/// Get information about the active audio output device
/// Used to warn users about Bluetooth playback issues
#[tauri::command]
pub async fn get_active_audio_output() -> Result<super::playback_monitor::AudioOutputInfo, String> {
    super::playback_monitor::get_active_audio_output()
        .await
        .map_err(|e| format!("Failed to get audio output info: {}", e))
}


// ============================================================================
// MIC HOT-SWAP (disconnect recovery)
// ============================================================================

// Guard against concurrent mic hot-swap tasks. Only used by the disconnect
// fallback path (trigger_mic_fallback_to_default) — the "chase the new
// default" auto-swap has been removed.
static MIC_SWAP_IN_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Bounded retry budget for the disconnect fallback (P1 #2). Counts COMPLETED
// failed attempts; MIC_SWAP_IN_PROGRESS still prevents overlapping swaps.
static MIC_FALLBACK_FAILED_ATTEMPTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const MAX_MIC_FALLBACK_ATTEMPTS: u32 = 3;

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

    match do_mic_swap(&new_device_name, expected_device_name, session).await {
        Ok(false) => Ok(false),
        Ok(true) => {
            info!("[HOT_SWAP] Mic switched to '{}'", new_device_name);
            let _ = app.emit("mic-device-switched", serde_json::json!({
                "device_name": new_device_name,
                "device_label": super::devices::device_label(&new_device_name),
            }));
            Ok(true)
        }
        Err(e) => {
            if !session_live(session) {
                return Err(e);
            }
            warn!("[HOT_SWAP] First attempt failed: {} — retrying in 500ms", e);
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

            match do_mic_swap(&new_device_name, expected_device_name, session).await {
                Ok(false) => Ok(false),
                Ok(true) => {
                    info!("[HOT_SWAP] Mic switched to '{}' on retry", new_device_name);
                    let _ = app.emit("mic-device-switched", serde_json::json!({
                        "device_name": new_device_name,
                        "device_label": super::devices::device_label(&new_device_name),
                    }));
                    Ok(true)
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
                    Err(e)
                }
            }
        }
    }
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
        None,
    ).await.map_err(|e| format!("Failed to create mic stream: {}", e))?;

    // Resolve the current default output OUTSIDE the lock — a CoreAudio stall here
    // must not block stop_recording (which needs RECORDING_MANAGER). (P1 #1)
    #[cfg(not(target_os = "linux"))]
    let system_name = default_output_device().ok().map(|d| d.name);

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
/// The ONLY mid-recording mic switch that is allowed is the fallback from a
/// dead device to the system default, triggered by the device monitor's
/// DeviceDisconnected event. Any other device event is explicitly ignored —
/// recording stays on whatever device was picked at start time until the
/// meeting ends.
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
                            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": "Audio capture is unavailable. Stopping and saving this recording."}));
                            let result = stop_recording_session(app.clone(), Some(session.clone()), None, Some(true)).await;
                            if let Err(e) = result {
                                error!("Automatic recording shutdown failed: {}", e);
                                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": format!("Could not finish saving the recording: {}", e)}));
                            }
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

            match event {
                DeviceEvent::DeviceDisconnected { ref device_name, ref device_type } => {
                    info!("[DEVICE_EVENTS] Device disconnected: '{}' ({:?})", device_name, device_type);
                    // The only automatic mid-recording mic change allowed:
                    // when the active microphone dies, fall back to the
                    // system default input. Triggered after the device
                    // monitor's polling threshold fires.
                    #[cfg(target_os = "linux")]
                    {
                        let microphone = matches!(device_type, DeviceMonitorType::Microphone);
                        let index = if microphone { 0 } else { 1 };
                        repair_linux_stream(&app, &session, microphone, &mut default_attempts[index], Some(device_name)).await;
                    }
                    #[cfg(not(target_os = "linux"))]
                    if matches!(device_type, DeviceMonitorType::Microphone) {
                        let name = device_name.clone();
                        let app_clone = app.clone();
                        let session = session.clone();
                        tokio::spawn(async move {
                            trigger_mic_fallback_to_default(app_clone, name, session).await;
                        });
                    }
                }
                DeviceEvent::DeviceReconnected { ref device_name, ref device_type } => {
                    // Per product decision: once we have fallen back to the
                    // built-in mic we stay there for the rest of the meeting.
                    // This is intentional — just log and do nothing.
                    info!("[DEVICE_EVENTS] Device reconnected: '{}' ({:?}) — staying on current mic (fallback is sticky)", device_name, device_type);
                }
                DeviceEvent::DeviceListChanged => {
                    debug!("[DEVICE_EVENTS] Device list changed");
                }
            }
        }
        info!("[DEVICE_EVENTS] Background event processor stopped (channel closed)");
    });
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

    if MIC_SWAP_IN_PROGRESS
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        info!(
            "[MIC_FALLBACK] Swap already in progress — skipping fallback for '{}'",
            disconnected_name
        );
        return;
    }

    // Guard that clears MIC_SWAP_IN_PROGRESS on any return path below so a
    // panic or early return can't leave the flag stuck.
    struct SwapGuard;
    impl Drop for SwapGuard {
        fn drop(&mut self) {
            MIC_SWAP_IN_PROGRESS.store(false, Ordering::SeqCst);
        }
    }
    let _guard = SwapGuard;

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
            let _ = app.emit(
                "mic-swap-failed",
                serde_json::json!({
                    "error": format!("Failed to query default input: {}", e),
                    "device_name": disconnected_name,
                    "device_label": super::devices::device_label(&disconnected_name),
                }),
            );
            let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
            if n == MAX_MIC_FALLBACK_ATTEMPTS {
                let _ = app.emit(
                    "mic-recovery-exhausted",
                    serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                );
            }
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
                let _ = app.emit(
                    "mic-swap-failed",
                    serde_json::json!({
                        "error": "System default input still reports disconnected device after retry",
                        "device_name": disconnected_name,
                        "device_label": super::devices::device_label(&disconnected_name),
                    }),
                );
                let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
                if n == MAX_MIC_FALLBACK_ATTEMPTS {
                    let _ = app.emit(
                        "mic-recovery-exhausted",
                        serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                    );
                }
                return;
            }
            Err(e) => {
                error!("[MIC_FALLBACK] Failed to re-query default input device: {}", e);
                let _ = app.emit(
                    "mic-swap-failed",
                    serde_json::json!({
                        "error": format!("Failed to re-query default input: {}", e),
                        "device_name": disconnected_name,
                        "device_label": super::devices::device_label(&disconnected_name),
                    }),
                );
                let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
                if n == MAX_MIC_FALLBACK_ATTEMPTS {
                    let _ = app.emit(
                        "mic-recovery-exhausted",
                        serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                    );
                }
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
            let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
            if n == MAX_MIC_FALLBACK_ATTEMPTS {
                let _ = app.emit(
                    "mic-recovery-exhausted",
                    serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                );
            }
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

    fn devices() -> [String; 2] {
        ["Microphone".to_string(), "System audio".to_string()]
    }

    #[test]
    fn start_event_carries_the_started_recording_folder() {
        let base = tempfile::tempdir().unwrap();
        let mut started = RecordingManager::new();
        started
            .prepare_meeting_folder_at_for_test(&base.path().to_path_buf(), "Standup")
            .unwrap();
        let folder = started.get_meeting_folder().unwrap();
        assert!(folder.starts_with(base.path()));

        let payload = recording_started_payload(&Mutex::new(Some(started)), "Started", devices());
        assert_eq!(payload["folder_path"], folder.to_string_lossy().as_ref());
        assert_eq!(payload["devices"], serde_json::json!(["Microphone", "System audio"]));
    }

    #[test]
    fn start_event_has_no_folder_without_a_recording() {
        let payload = recording_started_payload(&Mutex::new(None), "Started", devices());
        assert!(payload["folder_path"].is_null());
    }
}

#[cfg(test)]
mod stopping_tests {
    use super::{
        claim_recording_stop, complete_recording_start, matches_stop_session,
        wait_for_transcription_init, RecordingManager, StoppingGuard,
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
        let stopping_session = Mutex::new(None);
        let manager = Mutex::new(None);
        let session = crate::audio::RecordingState::new();
        assert!(matches!(
            claim_recording_stop(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                Some(&session)
            ),
            Err(super::StopOutcome::NotActive)
        ));
        assert!(!stopping.load(Ordering::SeqCst));
    }

    #[test]
    fn stale_worker_cannot_take_a_later_session_or_report_a_fatal_error() {
        let recording = AtomicBool::new(true);
        let stopping = AtomicBool::new(false);
        let stopping_session = Mutex::new(None);
        let manager = Mutex::new(Some(RecordingManager::new()));
        let current = manager.lock().unwrap().as_ref().unwrap().get_state().clone();
        let old = crate::audio::RecordingState::new();
        assert!(matches!(
            claim_recording_stop(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                Some(&old)
            ),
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
        let stopping_session = Mutex::new(None);
        let manager = Mutex::new(Some(RecordingManager::new()));
        let current = manager.lock().unwrap().as_ref().unwrap().get_state().clone();
        let other = crate::audio::RecordingState::new();
        let owner = claim_recording_stop(
            &recording,
            &stopping,
            &stopping_session,
            &manager,
            Some(&current),
        );
        assert!(owner.as_ref().unwrap().1.is_some());
        assert!(manager.lock().unwrap().is_none());
        assert!(matches!(
            claim_recording_stop(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                Some(&current)
            ),
            Err(super::StopOutcome::AlreadyStopping)
        ));
        assert!(matches!(
            claim_recording_stop(
                &recording,
                &stopping,
                &stopping_session,
                &manager,
                Some(&other)
            ),
            Err(super::StopOutcome::NotActive)
        ));
        drop(owner);
        assert!(!stopping.load(Ordering::SeqCst));
        assert!(super::is_session(stopping_session.lock().unwrap().as_ref(), &current));
    }

    #[tokio::test]
    async fn successful_worker_init_does_not_request_shutdown() {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        sender.send(Ok(())).unwrap();
        assert_eq!(wait_for_transcription_init(receiver).await, Ok(()));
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
                    let guard = StoppingGuard::try_acquire(&flag);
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
        assert!(StoppingGuard::try_acquire(&flag).is_some());
    }

    #[test]
    fn unwind_releases_stop_ownership() {
        let flag = AtomicBool::new(false);
        let result = std::panic::catch_unwind(|| {
            let _guard = StoppingGuard::try_acquire(&flag).unwrap();
            panic!("stop failed");
        });
        assert!(result.is_err());
        assert!(StoppingGuard::try_acquire(&flag).is_some());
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
