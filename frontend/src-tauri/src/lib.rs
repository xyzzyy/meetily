use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex as StdMutex;
// Removed unused import

// Performance optimization: Conditional logging macros for hot paths
#[cfg(debug_assertions)]
macro_rules! perf_debug {
    ($($arg:tt)*) => {
        log::debug!($($arg)*)
    };
}

#[cfg(not(debug_assertions))]
macro_rules! perf_debug {
    ($($arg:tt)*) => {};
}

#[cfg(debug_assertions)]
macro_rules! perf_trace {
    ($($arg:tt)*) => {
        log::trace!($($arg)*)
    };
}

#[cfg(not(debug_assertions))]
macro_rules! perf_trace {
    ($($arg:tt)*) => {};
}

// Make these macros available to other modules
pub(crate) use perf_debug;
pub(crate) use perf_trace;

// Re-export async logging macros for external use (removed due to macro conflicts)

// Declare audio module
pub mod anthropic;
pub mod api;
pub mod audio;
pub mod config;
pub mod custom_openai;
pub mod console_utils;
pub mod database;
pub mod diarization;
pub mod groq;
pub(crate) mod http_error;
pub mod model_storage;
pub mod doodle;
pub mod notifications;
pub mod http;
mod gguf_server;
pub mod ollama;
pub mod onboarding;
pub mod openai;
pub mod openrouter;
pub mod parakeet_engine;
pub mod funasr_engine;
pub mod nemotron;
pub mod cohere;
pub mod state;
pub mod storage_safety;
pub mod summary;
pub mod tray;
pub mod utils;
pub mod whisper_engine;

use audio::{list_audio_devices, AudioDevice};
use log::{error as log_error, info as log_info};
use notifications::commands::NotificationManagerState;
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::RwLock;

type SplitLogger = (log::LevelFilter, Box<dyn log::Log>);

enum StartupLogDestination {
    Persistent(PathBuf),
    Stream,
}

fn startup_log_directory(app_data_dir: &Path) -> PathBuf {
    #[cfg(debug_assertions)]
    {
        app_data_dir.join("logs-dev")
    }

    #[cfg(not(debug_assertions))]
    {
        app_data_dir.join("logs")
    }
}

fn acquire_startup_logger<T, E>(
    app_data_dir: Option<PathBuf>,
    mut acquire: impl FnMut(StartupLogDestination) -> Result<T, E>,
) -> Result<(T, bool), E> {
    if let Some(app_data_dir) = app_data_dir {
        if let Ok(logger) = acquire(StartupLogDestination::Persistent(
            startup_log_directory(&app_data_dir),
        )) {
            return Ok((logger, true));
        }
    }

    acquire(StartupLogDestination::Stream).map(|logger| (logger, false))
}

fn meetily_log_builder(
    targets: Vec<tauri_plugin_log::Target>,
    verbose: bool,
) -> tauri_plugin_log::Builder {
    let builder = tauri_plugin_log::Builder::new()
        .targets(targets)
        .rotation_strategy({
            #[cfg(debug_assertions)]
            {
                tauri_plugin_log::RotationStrategy::KeepSome(10)
            }
            #[cfg(not(debug_assertions))]
            {
                tauri_plugin_log::RotationStrategy::KeepSome(5)
            }
        })
        .max_file_size(10_000_000)
        .timezone_strategy(tauri_plugin_log::TimezoneStrategy::UseLocal)
        .format(|out, message, record| {
            let line = utils::bounded_log_line(format_args!(
                "[{}][{}][{}][{}:{}] {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                record.level(),
                record.target(),
                record.file().unwrap_or("unknown"),
                record.line().unwrap_or(0),
                message
            ));
            out.finish(format_args!("{}", line))
        });

    if verbose {
        builder
            .level(log::LevelFilter::Info)
            .level_for("app_lib", log::LevelFilter::Debug)
    } else {
        builder
            .level(log::LevelFilter::Warn)
            .level_for("app_lib", log::LevelFilter::Info)
    }
}

fn split_startup_logger<R: Runtime>(
    app: &AppHandle<R>,
    app_data_dir: Option<PathBuf>,
    verbose: bool,
) -> Result<(SplitLogger, bool), tauri_plugin_log::Error> {
    acquire_startup_logger(app_data_dir, |destination| {
        let targets = match destination {
            StartupLogDestination::Persistent(path) => {
                #[cfg(debug_assertions)]
                {
                    vec![
                        tauri_plugin_log::Target::new(tauri_plugin_log::TargetKind::Stdout),
                        tauri_plugin_log::Target::new(tauri_plugin_log::TargetKind::Folder {
                            path,
                            file_name: None,
                        }),
                    ]
                }
                #[cfg(not(debug_assertions))]
                {
                    vec![tauri_plugin_log::Target::new(
                        tauri_plugin_log::TargetKind::Folder {
                            path,
                            file_name: None,
                        },
                    )]
                }
            }
            StartupLogDestination::Stream => {
                #[cfg(debug_assertions)]
                {
                    vec![tauri_plugin_log::Target::new(
                        tauri_plugin_log::TargetKind::Stdout,
                    )]
                }
                #[cfg(not(debug_assertions))]
                {
                    vec![tauri_plugin_log::Target::new(
                        tauri_plugin_log::TargetKind::Stderr,
                    )]
                }
            }
        };
        let (_, level, logger) = meetily_log_builder(targets, verbose).split(app)?;
        Ok((level, logger))
    })
}
static RECORDING_FLAG: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "windows")]
static ONNX_RUNTIME_INIT_ERROR: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub(crate) fn ensure_onnx_runtime_available() -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    if let Some(error) = ONNX_RUNTIME_INIT_ERROR.get() {
        anyhow::bail!("{error}");
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn catch_onnx_runtime_init<F, E>(init: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), E>,
    E: std::fmt::Display,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(init)) {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            Err(format!("ONNX Runtime initialization panicked: {message}"))
        }
    }
}

#[cfg(target_os = "windows")]
fn record_onnx_runtime_failure(error: String) {
    log::error!("{error}");
    let _ = ONNX_RUNTIME_INIT_ERROR.set(error);
}

#[cfg(all(test, target_os = "windows"))]
mod onnx_runtime_tests {
    use super::catch_onnx_runtime_init;

    #[test]
    fn catch_onnx_runtime_init_converts_errors_and_panics() {
        assert!(catch_onnx_runtime_init(|| Ok::<(), &str>(())).is_ok());
        assert_eq!(
            catch_onnx_runtime_init(|| Err::<(), _>("initializer error")),
            Err("initializer error".to_string())
        );

        let error = catch_onnx_runtime_init(|| -> Result<(), &str> {
            panic!("synthetic loader panic");
        })
        .unwrap_err();
        assert!(error.contains("synthetic loader panic"));
    }
}

fn show_startup_error<R: Runtime>(app: &AppHandle<R>, title: &str, message: &str) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    app.dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::Ok)
        .blocking_show();
}

// Global language preference storage (default to "auto-translate" for automatic translation to English)
static LANGUAGE_PREFERENCE: std::sync::LazyLock<StdMutex<String>> =
    std::sync::LazyLock::new(|| StdMutex::new("auto-translate".to_string()));

#[derive(Debug, Deserialize)]
struct RecordingArgs {
    save_path: String,
}

#[derive(Debug, Serialize, Clone)]
struct TranscriptionStatus {
    chunks_in_queue: usize,
    is_processing: bool,
    last_activity_ms: u64,
}

#[tauri::command]
async fn start_recording<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    log_info!(
        "Recording start requested; microphone_configured={}, system_audio_configured={}, meeting_name_configured={}",
        mic_device_name.is_some(),
        system_device_name.is_some(),
        meeting_name.is_some()
    );

    if is_recording().await {
        return Err("Recording already in progress".to_string());
    }

    // Call the actual audio recording system with meeting name
    match audio::recording_commands::start_recording_with_devices_and_meeting(
        app.clone(),
        mic_device_name,
        system_device_name,
        meeting_name.clone(),
    )
    .await
    {
        Ok(_) => {
            RECORDING_FLAG.store(true, Ordering::SeqCst);
            tray::update_tray_menu(&app);

            log_info!("Recording started successfully");

            // Show recording started notification through NotificationManager
            // This respects user's notification preferences
            let notification_manager_state = app.state::<NotificationManagerState<R>>();
            if let Err(e) = notifications::commands::show_recording_started_notification(
                &app,
                &notification_manager_state,
                meeting_name.clone(),
            )
            .await
            {
                log_error!("Failed to show recording started notification: {}", e);
            } else {
                log_info!("Successfully showed recording started notification");
            }

            Ok(())
        }
        Err(e) => {
            log_error!("Failed to start audio recording: {}", e);
            Err(format!("Failed to start recording: {}", e))
        }
    }
}

/// Stop one recording. Only the `Stopped` outcome owns the stop; callers must
/// not repeat notifications or post-processing for the other outcomes.
#[tauri::command]
async fn stop_recording<R: Runtime>(app: AppHandle<R>, args: RecordingArgs) -> Result<audio::recording_commands::StopOutcome, String> {
    log_info!("Attempting to stop recording...");

    // Call the actual audio recording system to stop
    match audio::recording_commands::stop_recording(
        app.clone(),
        audio::recording_commands::RecordingArgs {
            save_path: args.save_path.clone(),
        },
    )
    .await
    {
        Ok(audio::recording_commands::StopOutcome::Stopped) => {
            RECORDING_FLAG.store(false, Ordering::SeqCst);
            tray::update_tray_menu(&app);

            // Create the save directory if it doesn't exist
            if let Some(parent) = std::path::Path::new(&args.save_path).parent() {
                if !parent.exists() {
                    log_info!("Creating directory: {:?}", parent);
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        let err_msg = format!("Failed to create save directory: {}", e);
                        log_error!("{}", err_msg);
                        return Err(err_msg);
                    }
                }
            }

            // Show recording stopped notification through NotificationManager
            // This respects user's notification preferences
            let notification_manager_state = app.state::<NotificationManagerState<R>>();
            if let Err(e) = notifications::commands::show_recording_stopped_notification(
                &app,
                &notification_manager_state,
            )
            .await
            {
                log_error!("Failed to show recording stopped notification: {}", e);
            } else {
                log_info!("Successfully showed recording stopped notification");
            }

            Ok(audio::recording_commands::StopOutcome::Stopped)
        }
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            log_error!("Failed to stop audio recording: {}", e);
            // Still update the flag even if stopping failed
            RECORDING_FLAG.store(false, Ordering::SeqCst);
            tray::update_tray_menu(&app);
            Err(format!("Failed to stop recording: {}", e))
        }
    }
}

#[tauri::command]
async fn is_recording() -> bool {
    audio::recording_commands::is_recording().await
}

#[tauri::command]
fn get_transcription_status() -> TranscriptionStatus {
    TranscriptionStatus {
        chunks_in_queue: 0,
        is_processing: false,
        last_activity_ms: 0,
    }
}

#[tauri::command]
fn read_audio_file(file_path: String) -> Result<Vec<u8>, String> {
    match std::fs::read(&file_path) {
        Ok(data) => Ok(data),
        Err(e) => Err(format!("Failed to read audio file: {}", e)),
    }
}

#[tauri::command]
async fn save_transcript(file_path: String, content: String) -> Result<(), String> {
    log_info!("Saving transcript");

    // Ensure parent directory exists
    if let Some(parent) = std::path::Path::new(&file_path).parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory: {}", e))?;
        }
    }

    // Write content to file
    std::fs::write(&file_path, content)
        .map_err(|e| format!("Failed to write transcript: {}", e))?;

    log_info!("Transcript saved successfully");
    Ok(())
}

// Audio level monitoring commands
#[tauri::command]
async fn start_audio_level_monitoring<R: Runtime>(
    app: AppHandle<R>,
    device_names: Vec<String>,
) -> Result<(), String> {
    log_info!(
        "Starting audio level monitoring for devices: {:?}",
        device_names
    );

    audio::simple_level_monitor::start_monitoring(app, device_names)
        .await
        .map_err(|e| format!("Failed to start audio level monitoring: {}", e))
}

#[tauri::command]
async fn stop_audio_level_monitoring() -> Result<(), String> {
    log_info!("Stopping audio level monitoring");

    audio::simple_level_monitor::stop_monitoring()
        .await
        .map_err(|e| format!("Failed to stop audio level monitoring: {}", e))
}

#[tauri::command]
async fn is_audio_level_monitoring() -> bool {
    audio::simple_level_monitor::is_monitoring()
}

// Whisper commands are now handled by whisper_engine::commands module

#[tauri::command]
async fn get_audio_devices() -> Result<Vec<AudioDevice>, String> {
    list_audio_devices()
        .await
        .map_err(|e| format!("Failed to list audio devices: {}", e))
}

#[tauri::command]
async fn trigger_microphone_permission() -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        use cidre::{av::{CaptureDevice, MediaType}, blocks};

        let permission = {
            let (completion, mut callback) = blocks::comp1();
            CaptureDevice::request_access_for_media_type_ch(MediaType::audio(), &mut callback)
                .map_err(|error| format!("Could not check microphone access: {error:?}"))?;
            completion
        };
        Ok(permission.await)
    }
    #[cfg(not(target_os = "macos"))]
    {
        audio::trigger_audio_permission()
            .map_err(|error| format!("Could not check microphone access: {error}"))
    }
}

#[tauri::command]
async fn start_recording_with_devices<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
) -> Result<(), String> {
    start_recording_with_devices_and_meeting(app, mic_device_name, system_device_name, None).await
}

#[tauri::command]
async fn start_recording_with_devices_and_meeting<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    log_info!(
        "Recording start requested; microphone_configured={}, system_audio_configured={}, meeting_name_configured={}",
        mic_device_name.is_some(),
        system_device_name.is_some(),
        meeting_name.is_some()
    );
    let meeting_name_for_notification = meeting_name.clone();
    let recording_result = if mic_device_name.is_none() && system_device_name.is_none() {
        audio::recording_commands::start_recording_with_meeting_name(app.clone(), meeting_name)
            .await
    } else {
        audio::recording_commands::start_recording_with_devices_and_meeting(
            app.clone(),
            mic_device_name,
            system_device_name,
            meeting_name,
        )
        .await
    };

    match recording_result {
        Ok(_) => {
            log_info!("Recording started successfully via tauri command");

            // Show recording started notification through NotificationManager
            // This respects user's notification preferences
            let notification_manager_state = app.state::<NotificationManagerState<R>>();
            if let Err(e) = notifications::commands::show_recording_started_notification(
                &app,
                &notification_manager_state,
                meeting_name_for_notification.clone(),
            )
            .await
            {
                log_error!("Failed to show recording started notification: {}", e);
            }

            Ok(())
        }
        Err(e) => {
            log_error!("Failed to start recording via tauri command: {}", e);
            Err(e)
        }
    }
}

#[tauri::command]
async fn set_language_preference(language: String) -> Result<(), String> {
    let mut lang_pref = LANGUAGE_PREFERENCE
        .lock()
        .map_err(|e| format!("Failed to set language preference: {}", e))?;
    log_info!("Setting language preference to: {}", language);
    *lang_pref = language;
    Ok(())
}

// Internal helper function to get language preference (for use within Rust code)
pub fn get_language_preference_internal() -> Option<String> {
    LANGUAGE_PREFERENCE.lock().ok().map(|lang| lang.clone())
}

pub fn run() {
    let mut builder = tauri::Builder::default();

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            log_info!(
                "Second app instance requested; argument_count={}, cwd_present={}",
                args.len(),
                !cwd.is_empty()
            );

            tray::focus_main_window(app);
        }));
    }

    builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_log::Builder::new().skip_logger().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .manage(whisper_engine::parallel_commands::ParallelProcessorState::new())
        .manage(Arc::new(RwLock::new(
            None::<notifications::manager::NotificationManager<tauri::Wry>>,
        )) as NotificationManagerState<tauri::Wry>)
        .manage(audio::init_system_audio_state())
        .manage(summary::summary_engine::ModelManagerState(Arc::new(
            tokio::sync::Mutex::new(None),
        )))
        .setup(|app| {
            // This is the first operation in setup. Do not move any app-data,
            // database, settings, notification, recovery, or model work above it.
            if let Err(message) = storage_safety::validate_runtime_identity(app.handle()) {
                show_startup_error(app.handle(), "Meetily Branch safety check", &message);
                return Err(message.into());
            }
            if let Err(message) = storage_safety::adopt_legacy_speaker_test_installation(app.handle()) {
                show_startup_error(app.handle(), "Meetily Branch storage needs attention", &message);
                return Err(message.into());
            }

            let verbose = cfg!(debug_assertions)
                || std::env::var("MEETILY_DEBUG_LOG")
                    .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            let app_data_dir = app.path().app_data_dir().ok();
            let ok = split_startup_logger(app.handle(), app_data_dir, verbose)
                .ok()
                .is_some_and(|((level, logger), persistent)| {
                    tauri_plugin_log::attach_logger(level, logger).is_ok() && persistent
                });
            if !ok {
                eprintln!("Meetily logging is unavailable or degraded.");
            }

            log::info!("Starting application...");

            #[cfg(target_os = "windows")]
            match app.path().resolve("onnxruntime.dll", tauri::path::BaseDirectory::Resource) {
                Ok(runtime_path) => match catch_onnx_runtime_init(|| {
                    ort::init_from(runtime_path.to_string_lossy().into_owned())
                        .with_telemetry(false)
                        .commit()
                        .map(|_| ())
                }) {
                    Ok(()) => log::info!("Initialized bundled ONNX Runtime from {}", runtime_path.display()),
                    Err(error) => record_onnx_runtime_failure(format!(
                        "Failed to initialize bundled ONNX Runtime from {}: {error}",
                        runtime_path.display()
                    )),
                },
                Err(error) => record_onnx_runtime_failure(format!(
                    "Failed to resolve bundled ONNX Runtime resource: {error}"
                )),
            }

            if let Err(e) = tray::create_tray(app.handle()) {
                log::error!("Failed to create system tray: {e}");
            }

            let app_for_notif = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let notif_state = app_for_notif.state::<NotificationManagerState<tauri::Wry>>();
                match notifications::commands::initialize_notification_manager(app_for_notif.clone()).await {
                    Ok(manager) => {
                        if let Err(e) = manager.set_consent(true).await {
                            log::error!("Failed to set initial notification consent: {e}");
                        }
                        if let Err(e) = manager.request_permission().await {
                            log::error!("Failed to request initial notification permission: {e}");
                        }
                        *notif_state.write().await = Some(manager);
                    }
                    Err(e) => log::error!("Failed to initialize notification manager: {e}"),
                }
            });

            if let Err(message) = whisper_engine::commands::set_models_directory(app.handle())
                .and_then(|()| parakeet_engine::commands::set_models_directory(app.handle()))
                .and_then(|()| funasr_engine::commands::set_models_directory(app.handle()))
            {
                show_startup_error(app.handle(), "Meetily Branch storage needs attention", &message);
                return Err(message.into());
            }

            tauri::async_runtime::spawn(async {
                if let Err(e) = whisper_engine::commands::whisper_init().await {
                    log::error!("Failed to initialize Whisper engine on startup: {e}");
                }
            });
            tauri::async_runtime::spawn(async {
                if let Err(e) = parakeet_engine::commands::parakeet_init().await {
                    log::error!("Failed to initialize Parakeet engine on startup: {e}");
                }
            });
            tauri::async_runtime::spawn(async {
                if let Err(e) = funasr_engine::commands::funasr_init().await {
                    log::error!("Failed to initialize FUN-ASR engine on startup: {e}");
                }
            });
            let app_for_models = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = summary::summary_engine::commands::init_model_manager_at_startup(&app_for_models).await {
                    log::warn!("Failed to initialize ModelManager at startup: {e}");
                }
            });

            if let Err(message) = tauri::async_runtime::block_on(
                database::setup::initialize_database_on_startup(app.handle()),
            ) {
                show_startup_error(app.handle(), "Meetily Branch could not open its data", &message);
                // Tauri panics on a setup error. Request normal shutdown instead.
                app.handle().exit(1);
                return Ok(());
            }

            if let Ok(resource_path) = app.handle().path().resource_dir() {
                summary::templates::set_bundled_templates_dir(resource_path.join("templates"));
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    if let Err(e) = window.hide() {
                        log::error!("Failed to hide main window on close request: {}", e);
                    } else {
                        log::info!("Main window hidden to tray on close request");
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            start_recording,
            stop_recording,
            is_recording,
            get_transcription_status,
            read_audio_file,
            save_transcript,
            doodle::doodle_sync,
            whisper_engine::commands::whisper_init,
            whisper_engine::commands::whisper_get_available_models,
            whisper_engine::commands::whisper_load_model,
            whisper_engine::commands::whisper_get_current_model,
            whisper_engine::commands::whisper_is_model_loaded,
            whisper_engine::commands::whisper_has_available_models,
            whisper_engine::commands::whisper_validate_model_ready,
            whisper_engine::commands::whisper_transcribe_audio,
            whisper_engine::commands::whisper_get_models_directory,
            whisper_engine::commands::whisper_download_model,
            whisper_engine::commands::whisper_cancel_download,
            whisper_engine::commands::whisper_delete_corrupted_model,
            // Parakeet engine commands
            parakeet_engine::commands::parakeet_init,
            parakeet_engine::commands::parakeet_get_available_models,
            parakeet_engine::commands::parakeet_load_model,
            parakeet_engine::commands::parakeet_get_current_model,
            parakeet_engine::commands::parakeet_is_model_loaded,
            parakeet_engine::commands::parakeet_has_available_models,
            parakeet_engine::commands::parakeet_validate_model_ready,
            parakeet_engine::commands::parakeet_transcribe_audio,
            parakeet_engine::commands::parakeet_get_models_directory,
            parakeet_engine::commands::parakeet_download_model,
            parakeet_engine::commands::parakeet_retry_download,
            parakeet_engine::commands::parakeet_cancel_download,
            parakeet_engine::commands::parakeet_delete_corrupted_model,
            parakeet_engine::commands::open_parakeet_models_folder,
            // Nemotron local runtime commands
            nemotron::nemotron_download_model,
            nemotron::nemotron_cancel_download,
            nemotron::nemotron_delete_model,
            nemotron::nemotron_init,
            nemotron::nemotron_get_available_models,
            nemotron::nemotron_has_available_models,
            // Cohere Transcribe 2 local runtime commands
            cohere::cohere_download_model,
            cohere::cohere_cancel_download,
            cohere::cohere_delete_model,
            cohere::cohere_init,
            cohere::cohere_get_available_models,
            cohere::cohere_has_available_models,
            // FUN-ASR engine commands
            funasr_engine::commands::funasr_init,
            funasr_engine::commands::funasr_get_available_models,
            funasr_engine::commands::funasr_get_current_model,
            funasr_engine::commands::funasr_is_model_loaded,
            funasr_engine::commands::funasr_has_available_models,
            funasr_engine::commands::funasr_load_model,
            funasr_engine::commands::funasr_unload_model,
            funasr_engine::commands::funasr_validate_model_ready,
            funasr_engine::commands::funasr_get_models_directory,
            funasr_engine::commands::funasr_download_model,
            funasr_engine::commands::funasr_cancel_download,
            funasr_engine::commands::funasr_delete_model,
            funasr_engine::commands::funasr_transcribe_audio,
            // Parallel processing commands
            whisper_engine::parallel_commands::initialize_parallel_processor,
            whisper_engine::parallel_commands::start_parallel_processing,
            whisper_engine::parallel_commands::pause_parallel_processing,
            whisper_engine::parallel_commands::resume_parallel_processing,
            whisper_engine::parallel_commands::stop_parallel_processing,
            whisper_engine::parallel_commands::get_parallel_processing_status,
            whisper_engine::parallel_commands::get_system_resources,
            whisper_engine::parallel_commands::check_resource_constraints,
            whisper_engine::parallel_commands::calculate_optimal_workers,
            whisper_engine::parallel_commands::prepare_audio_chunks,
            whisper_engine::parallel_commands::test_parallel_processing_setup,
            get_audio_devices,
            trigger_microphone_permission,
            start_recording_with_devices,
            start_recording_with_devices_and_meeting,
            start_audio_level_monitoring,
            stop_audio_level_monitoring,
            is_audio_level_monitoring,
            // Recording pause/resume commands
            audio::recording_commands::pause_recording,
            audio::recording_commands::resume_recording,
            audio::recording_commands::is_recording_paused,
            audio::recording_commands::complete_recording_save,
            audio::recording_commands::get_recording_state,
            audio::recording_commands::get_meeting_folder_path,
            // Reload sync commands (retrieve transcript history and meeting name)
            audio::recording_commands::get_transcript_history,
            audio::recording_commands::get_recording_meeting_name,
            // Playback device detection (Bluetooth warning)
            audio::recording_commands::get_active_audio_output,
            // Audio recovery commands (for transcript recovery feature)
            audio::incremental_saver::recover_audio_from_checkpoints,
            audio::incremental_saver::cleanup_checkpoints,
            audio::incremental_saver::has_audio_checkpoints,
            console_utils::show_console,
            console_utils::hide_console,
            console_utils::toggle_console,
            ollama::get_ollama_models,
            ollama::get_ollama_download_status,
            ollama::pull_ollama_model,
            ollama::delete_ollama_model,
            ollama::get_ollama_model_context,
            openai::openai::get_openai_models,
            anthropic::anthropic::get_anthropic_models,
            groq::groq::get_groq_models,
            api::api_get_meetings,
            api::api_search_transcripts,
            api::api_get_profile,
            api::api_save_profile,
            api::api_update_profile,
            api::api_get_model_config,
            api::api_save_model_config,
            api::api_get_api_key,
            api::api_delete_api_key,
            // api::api_get_auto_generate_setting,
            // api::api_save_auto_generate_setting,
            api::api_get_transcript_config,
            api::api_save_transcript_config,
            api::api_get_transcript_api_key,
            // Diarization settings commands
            diarization::commands::get_diarization_settings,
            diarization::commands::save_diarization_settings,
            diarization::commands::get_diarization_model_status,
            diarization::commands::download_diarization_model,
            diarization::commands::delete_diarization_model,
            diarization::commands::start_final_diarization,
            diarization::commands::retry_final_diarization,
            diarization::commands::cancel_final_diarization,
            diarization::commands::get_meeting_diarization_status,
            diarization::commands::get_meeting_speakers,
            diarization::commands::get_transcript_speaker_metadata,
            diarization::commands::rename_speaker,
            diarization::commands::set_speaker_color,
            diarization::commands::merge_speakers,
            diarization::commands::reassign_transcripts,
            diarization::commands::attribute_speaker,
            diarization::commands::list_speaker_profile_samples,
            diarization::commands::remove_speaker_profile_sample,
            diarization::commands::list_speaker_profiles,
            diarization::commands::update_speaker_profile,
            diarization::commands::delete_speaker_profile,
            diarization::commands::apply_diarization_segments,
            api::api_delete_meeting,
            api::api_get_meeting,
            api::api_get_meeting_metadata,
            api::api_get_meeting_transcripts,
            api::api_save_meeting_title,
            api::api_save_transcript,
            api::open_meeting_folder,
            api::test_backend_connection,
            api::debug_backend_connection,
            api::open_external_url,
            // Custom OpenAI commands
            api::api_save_custom_openai_config,
            api::api_get_custom_openai_config,
            custom_openai::get_custom_openai_models,
            api::api_test_custom_openai_connection,
            // Summary commands
            summary::commands::api_process_transcript,
            summary::commands::api_get_summary,
            summary::commands::api_save_meeting_summary,
            summary::commands::api_get_meeting_summary_language,
            summary::commands::api_save_meeting_summary_language,
            summary::commands::api_get_meeting_detected_summary_language,
            summary::commands::api_save_meeting_detected_summary_language,
            summary::commands::api_detect_transcript_summary_language,
            summary::commands::api_cancel_summary,
            // Template commands
            summary::template_commands::api_list_templates,
            summary::template_commands::api_get_template_details,
            summary::template_commands::api_validate_template,
            // Built-in AI commands
            summary::summary_engine::commands::builtin_ai_list_models,
            summary::summary_engine::commands::builtin_ai_get_model_info,
            summary::summary_engine::commands::builtin_ai_download_model,
            summary::summary_engine::commands::builtin_ai_cancel_download,
            summary::summary_engine::commands::builtin_ai_delete_model,
            summary::summary_engine::commands::builtin_ai_is_model_ready,
            summary::summary_engine::commands::builtin_ai_get_available_summary_model,
            summary::summary_engine::commands::builtin_ai_get_recommended_model,
            openrouter::get_openrouter_models,
            audio::recording_preferences::get_recording_preferences,
            audio::recording_preferences::set_recording_preferences,
            audio::recording_preferences::get_default_recordings_folder_path,
            audio::recording_preferences::open_recordings_folder,
            audio::recording_preferences::select_recording_folder,
            audio::recording_preferences::get_available_audio_backends,
            audio::recording_preferences::get_current_audio_backend,
            audio::recording_preferences::set_audio_backend,
            audio::recording_preferences::get_audio_backend_info,
            // Language preference commands
            set_language_preference,
            // Notification system commands
            notifications::commands::get_notification_settings,
            notifications::commands::set_notification_settings,
            notifications::commands::request_notification_permission,
            notifications::commands::show_notification,
            notifications::commands::show_test_notification,
            notifications::commands::is_dnd_active,
            notifications::commands::get_system_dnd_status,
            notifications::commands::set_manual_dnd,
            notifications::commands::set_notification_consent,
            notifications::commands::clear_notifications,
            notifications::commands::is_notification_system_ready,
            notifications::commands::initialize_notification_manager_manual,
            notifications::commands::test_notification_with_auto_consent,
            notifications::commands::get_notification_stats,
            // System audio capture commands
            audio::system_audio_commands::start_system_audio_capture_command,
            audio::system_audio_commands::list_system_audio_devices_command,
            audio::system_audio_commands::check_system_audio_permissions_command,
            audio::system_audio_commands::start_system_audio_monitoring,
            audio::system_audio_commands::stop_system_audio_monitoring,
            audio::system_audio_commands::get_system_audio_monitoring_status,
            // Screen Recording permission commands
            audio::permissions::check_screen_recording_permission_command,
            audio::permissions::request_screen_recording_permission_command,
            audio::permissions::trigger_system_audio_permission_command,
            // Database import commands
            database::commands::check_first_launch,
            database::commands::select_legacy_database_path,
            database::commands::detect_legacy_database,
            database::commands::check_default_legacy_database,
            database::commands::check_homebrew_database,
            database::commands::import_and_initialize_database,
            database::commands::initialize_fresh_database,
            // Database and Models path commands
            database::commands::get_database_directory,
            database::commands::open_database_folder,
            whisper_engine::commands::open_models_folder,
            // Onboarding commands
            onboarding::get_onboarding_status,
            onboarding::save_onboarding_status_cmd,
            onboarding::reset_onboarding_status_cmd,
            onboarding::complete_onboarding,
            // System settings commands
            #[cfg(target_os = "macos")]
            utils::open_system_settings,
            // Retranscription commands
            audio::retranscription::start_retranscription_command,
            audio::retranscription::cancel_retranscription_command,
            audio::retranscription::get_enhancement_review,
            audio::retranscription::apply_enhancement_review,
            audio::retranscription::undo_enhancement,
            audio::retranscription::discard_enhancement_review,
            audio::retranscription::is_retranscription_in_progress_command,
            audio::retranscription::get_retranscription_outcome,
            // Import audio commands
            audio::import::select_and_validate_audio_command,
            audio::import::validate_audio_file_command,
            audio::import::start_import_audio_command,
            audio::import::cancel_import_command,
            audio::import::is_import_in_progress_command,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app_handle, event| {
            match event {
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Ready => {
                    macos_quit_guard::install(_app_handle.clone());
                }
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen { .. } => {
                    tray::focus_main_window(_app_handle);
                }
                tauri::RunEvent::ExitRequested { api, .. } => {
                    if block_exit_if_recording(_app_handle) {
                        // Tray Quit passes through ExitRequested; macOS Cmd+Q, menu bar Quit,
                        // and Dock Quit are intercepted by macos_quit_guard.
                        api.prevent_exit();
                    }
                }
                tauri::RunEvent::Exit => {
                    log::info!("Application exiting, cleaning up resources...");
                    tauri::async_runtime::block_on(async {
                        // Clean up database connection and checkpoint WAL
                        if let Some(app_state) = _app_handle.try_state::<state::AppState>() {
                            log::info!("Starting database cleanup...");
                            if let Err(e) = app_state.db_manager.cleanup().await {
                                log::error!("Failed to cleanup database: {}", e);
                            } else {
                                log::info!("Database cleanup completed successfully");
                            }
                        } else {
                            log::warn!(
                                "AppState not available for database cleanup (likely first launch)"
                            );
                        }

                        // Stop the FUN-ASR helper process, if one is running. A load or
                        // transcription in progress can hold the engine for up to its
                        // 120 s request timeout, so don't let that delay exit. If this
                        // times out, the helper exits by itself once its stdin closes.
                        if tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            funasr_engine::commands::shutdown(),
                        )
                        .await
                        .is_err()
                        {
                            log::warn!("FUN-ASR helper shutdown timed out; it will exit when the app closes");
                        }

                        // Clean up sidecar
                        log::info!("Cleaning up sidecar...");
                        if let Err(e) = summary::summary_engine::force_shutdown_sidecar().await {
                            log::error!("Failed to force shutdown sidecar: {}", e);
                        }
                    });
                    log::info!("Application cleanup complete");
                }
                _ => {}
            }
        });
}

/// Handle app exit requests while a recording is active, stopping, or saving.
/// Returns `true` when exit was deferred so recording or saving can finish safely.
fn block_exit_if_recording<R: tauri::Runtime>(app_handle: &tauri::AppHandle<R>) -> bool {
    use audio::recording_commands::{
        active_recording_session, exit_block_state, resolve_quit_after_not_active, ExitBlockState,
        StaleQuitOutcome, StopOutcome,
    };
    match exit_block_state() {
        ExitBlockState::Ready => false,
        ExitBlockState::Saving => {
            // Finish the in-progress save, then exit automatically if saving succeeds.
            audio::recording_commands::request_quit_after_save();
            true
        }
        ExitBlockState::Recording => {
            tray::focus_main_window(app_handle);
            static WARNING_VISIBLE: AtomicBool = AtomicBool::new(false);
            if !WARNING_VISIBLE.swap(true, Ordering::SeqCst) {
                let Some(expected_session) = active_recording_session() else {
                    WARNING_VISIBLE.store(false, Ordering::SeqCst);
                    if exit_block_state() == ExitBlockState::Saving {
                        audio::recording_commands::request_quit_after_save();
                        return true;
                    }
                    return false;
                };
                use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
                const STOP_AND_QUIT_LABEL: &str = "Stop, Save & Quit";
                let handle = app_handle.clone();
                app_handle
                    .dialog()
                    .message("Stop and save this recording before quitting?")
                    .title("Recording in progress")
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        STOP_AND_QUIT_LABEL.to_string(),
                        "Cancel".to_string(),
                    ))
                    .show(move |should_stop_and_quit| {
                        WARNING_VISIBLE.store(false, Ordering::SeqCst);
                        if !should_stop_and_quit {
                            audio::recording_commands::cancel_pending_quit();
                            return;
                        }

                        audio::recording_commands::request_quit_after_save();
                        tauri::async_runtime::spawn(async move {
                            let data_dir = match handle.path().app_data_dir() {
                                Ok(dir) => dir,
                                Err(error) => {
                                    log::error!("Failed to get app data dir before quit: {error}");
                                    audio::recording_commands::cancel_pending_quit();
                                    return;
                                }
                            };
                            let timestamp =
                                chrono::Local::now().format("%Y-%m-%dT%H-%M-%S").to_string();
                            let save_path = data_dir.join(format!("recording-{}.wav", timestamp));
                            match audio::recording_commands::stop_recording_session_from_tray(
                                handle.clone(),
                                audio::recording_commands::RecordingArgs {
                                    save_path: save_path.to_string_lossy().to_string(),
                                },
                                expected_session,
                            )
                            .await
                            {
                                Ok(StopOutcome::Stopped | StopOutcome::AlreadyStopping) => {}
                                Ok(StopOutcome::NotActive) => {
                                    if resolve_quit_after_not_active() == StaleQuitOutcome::ExitNow
                                    {
                                        handle.exit(0);
                                    }
                                }
                                Err(error) => {
                                    log::error!("Failed to stop recording before quit: {error}");
                                    audio::recording_commands::cancel_pending_quit();
                                }
                            }
                        });
                    });
            }
            true
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_quit_guard {
    use objc::runtime::{
        class_addMethod, class_getInstanceMethod, object_getClass, Imp, Method, Object, Sel, NO,
    };
    use objc::{class, msg_send, sel, sel_impl};
    use std::ffi::CStr;
    use std::sync::OnceLock;
    use tauri::AppHandle;

    const NS_TERMINATE_CANCEL: usize = 0;
    const NS_TERMINATE_NOW: usize = 1;

    static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

    extern "C" fn application_should_terminate(
        _this: &Object,
        _sel: Sel,
        _sender: *mut Object,
    ) -> usize {
        if let Some(app_handle) = APP_HANDLE.get() {
            if super::block_exit_if_recording(app_handle) {
                return NS_TERMINATE_CANCEL;
            }
        }
        NS_TERMINATE_NOW
    }

    /// Install `applicationShouldTerminate:` on Tao's NSApplication delegate.
    /// On macOS, Cmd+Q, menu bar Quit, and Dock Quit call `NSApplication.terminate:`
    /// and bypass Tauri's `RunEvent::ExitRequested`.
    #[allow(unexpected_cfgs)]
    pub(super) fn install(app_handle: AppHandle) {
        if APP_HANDLE.set(app_handle).is_err() {
            return;
        }
        unsafe {
            let ns_app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
            if ns_app.is_null() {
                log::warn!("Could not install macOS quit guard: NSApplication is null");
                return;
            }
            let delegate: *mut Object = msg_send![ns_app, delegate];
            if delegate.is_null() {
                log::warn!("Could not install macOS quit guard: NSApplication delegate is null");
                return;
            }
            let cls = object_getClass(delegate);
            if cls.is_null() {
                log::warn!("Could not install macOS quit guard: delegate class is null");
                return;
            }
            let selector = sel!(applicationShouldTerminate:);
            let existing: *const Method = class_getInstanceMethod(cls, selector);
            if !existing.is_null() {
                log::warn!(
                    "Could not install macOS quit guard: applicationShouldTerminate: already exists"
                );
                return;
            }
            let imp: extern "C" fn(&Object, Sel, *mut Object) -> usize =
                application_should_terminate;
            let types = CStr::from_bytes_with_nul(b"Q@:@\0").unwrap();
            let added = class_addMethod(
                cls as *mut _,
                selector,
                std::mem::transmute::<_, Imp>(imp),
                types.as_ptr(),
            );
            if added == NO {
                log::warn!("Could not install macOS quit guard: class_addMethod returned NO");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{acquire_startup_logger, startup_log_directory, StartupLogDestination};
    use std::cell::RefCell;

    #[test]
    fn logging_startup_falls_back_when_log_path_is_a_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let app_data_dir = temp_dir.path().join("app-data");
        std::fs::write(&app_data_dir, "").unwrap();
        let attempts = RefCell::new(Vec::new());

        let logger = acquire_startup_logger(Some(app_data_dir), |destination| match destination {
            StartupLogDestination::Persistent(path) => {
                attempts.borrow_mut().push("persistent");
                std::fs::create_dir_all(path).map(|_| "persistent")
            }
            StartupLogDestination::Stream => {
                attempts.borrow_mut().push("stream");
                Ok("stream")
            }
        })
        .unwrap();

        assert_eq!(logger, ("stream", false));
        assert_eq!(*attempts.borrow(), ["persistent", "stream"]);
    }

    #[test]
    fn logging_startup_uses_persistent_sink_when_writable() {
        let temp_dir = tempfile::tempdir().unwrap();
        let app_data_dir = temp_dir.path().join("app-data");
        let expected_log_dir = startup_log_directory(&app_data_dir);

        let logger = acquire_startup_logger(Some(app_data_dir), |destination| match destination {
            StartupLogDestination::Persistent(path) => {
                std::fs::create_dir_all(&path)?;
                Ok::<_, std::io::Error>(path)
            }
            StartupLogDestination::Stream => unreachable!("stream fallback was not needed"),
        })
        .unwrap();

        assert!(logger.1);
        assert_eq!(logger.0, expected_log_dir);
        assert!(logger.0.is_dir());
    }

    #[test]
    fn logging_startup_handles_missing_data_dir() {
        let logger = acquire_startup_logger(None, |destination| match destination {
            StartupLogDestination::Persistent(_) => unreachable!("no persistent path was provided"),
            StartupLogDestination::Stream => Ok::<_, std::io::Error>("stream"),
        })
        .unwrap();

        assert_eq!(logger, ("stream", false));
    }
}
