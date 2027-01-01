use crate::audio::recording_commands::StopOutcome;
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Manager, Runtime,
};

#[derive(Debug, Clone)]
pub enum RecordingState {
    Stopped,
    Starting,
    Recording,
    Pausing,
    Paused,
    Resuming,
    Stopping,
}

pub fn create_tray<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    // Start with default menu, will update with actual state after initialization
    // Pass can_record=true initially, will be updated by update_tray_menu immediately
    let menu = build_menu(app, RecordingState::Stopped, true)?;

    TrayIconBuilder::with_id("main-tray")
        .menu(&menu)
        .tooltip("Meetily")
        .icon(app.default_window_icon().unwrap().clone())
        .on_menu_event(|app, event| handle_menu_event(app, event.id.as_ref()))
        .build(app)?;

    // Update tray menu with actual recording state after creation
    update_tray_menu(app);

    Ok(())
}

fn handle_menu_event<R: Runtime>(app: &AppHandle<R>, item_id: &str) {
    match item_id {
        "toggle_recording" => toggle_recording_handler(app),
        "pause_recording" => set_paused(app, true),
        "resume_recording" => set_paused(app, false),
        "stop_recording" => stop_recording_handler(app),
        "open_window" => focus_main_window(app),
        "settings" => {
            focus_main_window(app);
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.eval("window.dispatchEvent(new CustomEvent('open-settings-from-tray'))");
            }
        }
        "check_updates" => check_updates_handler(app),
        "quit" => app.exit(0),
        _ => {}
    }
}
fn toggle_recording_handler<R: Runtime>(app: &AppHandle<R>) {
    focus_main_window(app);
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        if crate::is_recording().await {
            set_tray_state(&app_clone, RecordingState::Stopping);
            stop_from_tray(&app_clone).await;
        } else {
            // Immediately show starting state
            set_tray_state(&app_clone, RecordingState::Starting);

            log::info!("Emitting start recording event from tray");
            if let Some(window) = app_clone.get_webview_window("main") {
                let _ = window.eval("window.dispatchEvent(new CustomEvent('start-recording-from-tray'))");
            }
        }
    });
}

fn set_paused<R: Runtime>(app: &AppHandle<R>, pause: bool) {
    use crate::audio::recording_commands::{pause_recording, resume_recording};

    let state = if pause {
        RecordingState::Pausing
    } else {
        RecordingState::Resuming
    };
    set_tray_state(app, state);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = if pause {
            pause_recording(app.clone()).await
        } else {
            resume_recording(app.clone()).await
        };
        // Successful commands refresh the menu themselves.
        if let Err(e) = result {
            log::error!("Failed to change pause state from tray: {e}");
            update_tray_menu_async(&app).await;
        }
    });
}

fn stop_recording_handler<R: Runtime>(app: &AppHandle<R>) {
    set_tray_state(app, RecordingState::Stopping);
    focus_main_window(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        stop_from_tray(&app).await;
    });
}

async fn stop_from_tray<R: Runtime>(app: &AppHandle<R>) {
    use crate::audio::recording_commands::{stop_recording, RecordingArgs};

    let dir = match app.path().app_data_dir() {
        Ok(dir) => dir,
        Err(e) => {
            log::error!("Failed to get app data dir: {e}");
            return update_tray_menu_async(app).await;
        }
    };
    let timestamp = chrono::Local::now().format("%Y-%m-%dT%H-%M-%S").to_string();
    let path = dir.join(format!("recording-{timestamp}.wav"));
    let args = RecordingArgs {
        save_path: path.to_string_lossy().into_owned(),
    };
    match stop_recording(app.clone(), args).await {
        Ok(StopOutcome::Stopped) => {
            log::info!("Tray: Recording stopped successfully");
            let manager = app.state::<crate::notifications::commands::NotificationManagerState<R>>();
            if let Err(e) =
                crate::notifications::commands::show_recording_stopped_notification(app, &manager).await
            {
                log::error!("Failed to show recording stopped notification: {e}");
            }
        }
        Ok(StopOutcome::AlreadyStopping) => {}
        Ok(StopOutcome::NotActive) => update_tray_menu_async(app).await,
        Err(e) => {
            log::error!("Tray: Failed to stop recording: {e}");
            // Revert tray state on error
            update_tray_menu_async(app).await;
        }
    }
}

fn check_updates_handler<R: Runtime>(app: &AppHandle<R>) {
    focus_main_window(app);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.eval("window.dispatchEvent(new CustomEvent('check-updates-from-tray'))");
    }
}

pub fn update_tray_menu<R: Runtime>(app: &AppHandle<R>) {
    // For sync update, spawn async task to get current state
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        // Small delay to ensure recording state has been updated
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        update_tray_menu_async(&app_clone).await;
    });
}

pub fn set_tray_state<R: Runtime>(app: &AppHandle<R>, state: RecordingState) {
    // A transition is already in progress, so keep the recording controls available.
    replace_menu(app, state, true);
}

fn replace_menu<R: Runtime>(app: &AppHandle<R>, state: RecordingState, can_record: bool) {
    let Some(tray) = app.tray_by_id("main-tray") else {
        log::warn!("Tray: Could not find tray with id 'main-tray'");
        return;
    };
    if let Err(e) = build_menu(app, state, can_record).and_then(|menu| tray.set_menu(Some(menu))) {
        log::error!("Tray: Failed to update menu: {e}");
    }
}

async fn get_current_recording_state() -> RecordingState {
    use crate::audio::recording_commands::{is_recording, is_recording_paused};

    if !is_recording().await {
        RecordingState::Stopped
    } else if is_recording_paused().await {
        RecordingState::Paused
    } else {
        RecordingState::Recording
    }
}

async fn check_can_record<R: Runtime>(app: &AppHandle<R>) -> bool {
    match crate::onboarding::load_onboarding_status(app).await {
        Ok(status) if !status.completed => {
            crate::parakeet_engine::commands::parakeet_has_available_models()
                .await
                .inspect_err(|e| log::warn!("Tray: Failed to check Parakeet models: {e}"))
                .unwrap_or(false)
        }
        Ok(_) => true,
        Err(e) => {
            log::warn!("Tray: Failed to load onboarding status: {e}, assuming complete");
            true
        }
    }
}

pub async fn update_tray_menu_async<R: Runtime>(app: &AppHandle<R>) {
    let state = get_current_recording_state().await;
    replace_menu(app, state, check_can_record(app).await);
}

fn build_menu<R: Runtime>(
    app: &AppHandle<R>,
    state: RecordingState,
    can_record: bool, // True if recording is allowed (onboarding complete OR transcription model ready)
) -> tauri::Result<tauri::menu::Menu<R>> {
    let disabled = |label: &str| MenuItemBuilder::new(label).enabled(false).build(app);
    let action = |id: &str, label: &str| MenuItemBuilder::with_id(id, label).build(app);
    let primary = if !can_record {
        disabled("⏳ Downloading transcription model...")?
    } else {
        match state {
            RecordingState::Stopped => action("toggle_recording", "Start Recording")?,
            RecordingState::Starting => disabled("🔄 Starting Recording...")?,
            RecordingState::Recording => action("pause_recording", "⏸ Pause Recording")?,
            RecordingState::Pausing => disabled("⏸ Pausing...")?,
            RecordingState::Paused => action("resume_recording", "▶ Resume Recording")?,
            RecordingState::Resuming => disabled("▶ Resuming...")?,
            RecordingState::Stopping => disabled("⏹ Stopping...")?,
        }
    };
    let mut builder = MenuBuilder::new(app).item(&primary);
    if can_record
        && matches!(
            state,
            RecordingState::Recording
                | RecordingState::Pausing
                | RecordingState::Paused
                | RecordingState::Resuming
        )
    {
        builder = builder.item(&action("stop_recording", "⏹ Stop Recording")?);
    }

    builder
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&MenuItemBuilder::with_id("open_window", "Open Main Window").build(app)?)
        .item(&MenuItemBuilder::with_id("settings", "Settings").build(app)?)
        .item(&MenuItemBuilder::with_id("check_updates", "Check for Updates").build(app)?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&MenuItemBuilder::with_id("quit", "Quit").build(app)?)
        .build()
}

pub(crate) fn focus_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        if let Err(e) = window.unminimize() {
            log::error!("Failed to unminimize main window: {}", e);
        }

        if let Err(e) = window.show() {
            log::error!("Failed to show main window: {}", e);
        }

        if let Err(e) = window.set_focus() {
            log::error!("Failed to focus main window: {}", e);
        }

        if let Err(e) = window.eval("window.focus()") {
            log::error!("Failed to focus main webview: {}", e);
        }
    } else {
        log::warn!("Could not find main window");
    }
}
