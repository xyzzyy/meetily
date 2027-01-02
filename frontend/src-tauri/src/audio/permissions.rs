// macOS audio permissions handling
use anyhow::Result;
use log::info;

#[cfg(target_os = "macos")]
use std::process::Command;

/// macOS prompts for Audio Capture when Core Audio creates the tap.
/// Other platforms do not require this permission.
pub fn check_screen_recording_permission() -> bool {
    true
}

/// Request Audio Capture permission from the user
/// This will open System Settings to the Privacy & Security page
#[cfg(target_os = "macos")]
pub fn request_screen_recording_permission() -> Result<()> {
    info!("🔐 Opening System Settings for Audio Capture permission...");

    // Open System Settings to Privacy & Security page
    // Note: There's no direct URL for Audio Capture, so we open the main Privacy page
    Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security")
        .spawn()
        .map_err(|e| anyhow::anyhow!("Failed to open System Settings: {}", e))?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn request_screen_recording_permission() -> Result<()> {
    Ok(()) // Not required on other platforms
}

#[tauri::command]
pub async fn check_screen_recording_permission_command() -> bool {
    check_screen_recording_permission()
}

/// Tauri command to request Screen Recording permission
#[tauri::command]
pub async fn request_screen_recording_permission_command() -> Result<(), String> {
    request_screen_recording_permission()
        .map_err(|e| e.to_string())
}

/// Start system audio capture and check for signal. A silent stream is inconclusive.
#[cfg(target_os = "macos")]
pub fn trigger_system_audio_permission() -> Result<bool> {
    use futures_util::StreamExt;
    use std::{future::ready, time::Duration};

    // Starting the aggregate device requests permission. A tap can be created
    // even if permission was denied. Discard the samples as soon as we check them.
    let stream = crate::audio::capture::CoreAudioCapture::new()?.stream()?;
    let verified = tokio::runtime::Handle::current().block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            stream.any(|sample| ready(sample.is_finite() && sample.abs() > 0.00001)),
        )
        .await
        .unwrap_or(false)
    });
    Ok(verified)
}

#[cfg(not(target_os = "macos"))]
pub fn trigger_system_audio_permission() -> Result<bool> {
    // System audio permissions not required on other platforms
    info!("System audio permissions not required on this platform");
    Ok(true)
}

/// Check whether the app receives system audio.
#[tauri::command]
pub async fn trigger_system_audio_permission_command() -> Result<bool, String> {
    // Run in blocking task to avoid blocking the async runtime
    tokio::task::spawn_blocking(|| {
        trigger_system_audio_permission()
    })
    .await
    .map_err(|e| format!("Task join error: {}", e))?
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_check_permission() {
        let has_permission = check_screen_recording_permission();
        println!("Has Screen Recording permission: {}", has_permission);
    }
}
