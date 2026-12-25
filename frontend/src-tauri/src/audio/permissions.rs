use anyhow::Result;

/// Start system audio capture and check for signal. A silent stream is inconclusive.
///
/// Core Audio taps need NSAudioCaptureUsageDescription in Info.plist. macOS shows the
/// permission dialog by itself when the app first uses a tap.
#[cfg(target_os = "macos")]
pub fn trigger_system_audio_permission() -> Result<bool> {
    use futures_util::StreamExt;
    use std::{future::ready, time::Duration};

    // Starting the aggregate device requests permission. A tap can be created
    // even if permission was denied. Discard the samples as soon as we check them.
    let mut stream = crate::audio::capture::CoreAudioCapture::new()?.stream()?;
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
