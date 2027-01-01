use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;

use anyhow::Result;

use super::devices::DeviceType;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RecordingPreferences {
    /// Shown in Settings. Computed on load, because recordings always use the default
    /// folder and a stored path can be out of date.
    #[serde(skip_deserializing, default = "get_default_recordings_folder")]
    pub save_folder: PathBuf,
    pub auto_save: bool,
    pub file_format: String,
    /// Microphone, then system audio: 0 is legacy, 1 is an exact ID.
    #[serde(default)]
    pub device_selection_version: [u8; 2],
    #[serde(skip)]
    unresolved_devices: [bool; 2],
    #[serde(default)]
    pub preferred_mic_device: Option<String>,
    #[serde(default)]
    pub preferred_system_device: Option<String>,
}

impl Default for RecordingPreferences {
    fn default() -> Self {
        Self {
            save_folder: get_default_recordings_folder(),
            auto_save: true,
            file_format: "mp4".to_string(),
            device_selection_version: [1; 2],
            unresolved_devices: [false; 2],
            preferred_mic_device: None,
            preferred_system_device: None,
        }
    }
}

fn legacy_role_suffix(role: &DeviceType) -> &'static str {
    match role {
        DeviceType::Input => " (input)",
        DeviceType::Output => " (output)",
    }
}

// Legacy selections appended a role suffix; current IDs must remain literal.
fn normalize_device_preferences(
    prefs: &mut RecordingPreferences,
    devices: &[super::devices::AudioDevice],
) {
    for (index, (selection, role)) in [
        (&mut prefs.preferred_mic_device, DeviceType::Input),
        (&mut prefs.preferred_system_device, DeviceType::Output),
    ]
    .into_iter()
    .enumerate()
    {
        prefs.unresolved_devices[index] = false;
        if prefs.device_selection_version[index] != 0 {
            continue;
        }
        if let Some(id) = selection {
            let exists = |name: &str| {
                devices
                    .iter()
                    .any(|d| d.device_type == role && d.name == name)
            };
            if exists(id) {
                prefs.device_selection_version[index] = 1;
                continue;
            }
            if let Some(raw) = id.strip_suffix(legacy_role_suffix(&role)).filter(|raw| exists(raw)) {
                *id = raw.to_string();
            } else {
                prefs.unresolved_devices[index] = true;
            }
        }
        if !prefs.unresolved_devices[index] {
            prefs.device_selection_version[index] = 1;
        }
    }
}

/// Start-time handling of a legacy selection that can't be resolved now. Linux rejects it
/// (legacy IDs never map to Pulse names). Elsewhere the mic keeps its ID so
/// `resolve_mic_or_default` falls back to the default mic with the switched toast, and system
/// audio records the default output. The saved preference is untouched, so it still migrates
/// once the device is back.
fn unresolved_start_device(index: usize, id: String, linux: bool) -> Result<Option<String>, String> {
    let role = if index == 0 { "microphone" } else { "system-audio" };
    if linux {
        return Err(format!(
            "Your saved {} selection needs updating. Choose a device in Recording Settings.",
            role
        ));
    }
    if index == 0 {
        return Ok(Some(id));
    }
    warn!("Saved system-audio device is unavailable; recording the default output instead");
    Ok(None)
}

impl RecordingPreferences {
    pub(super) fn start_device_selection(
        &self,
        mic: Option<String>,
        system: Option<String>,
        linux: bool,
    ) -> Result<(Option<String>, Option<String>), String> {
        let mut requested = [mic, system];
        let saved = [
            self.preferred_mic_device.as_deref(),
            self.preferred_system_device.as_deref(),
        ];
        for index in 0..2 {
            if self.unresolved_devices[index]
                && requested[index].is_some()
                && requested[index].as_deref() == saved[index]
            {
                let id = requested[index].take().unwrap();
                requested[index] = unresolved_start_device(index, id, linux)?;
            }
        }
        let [mic, system] = requested;
        Ok((mic, system))
    }
}

fn resolve_cached_legacy_id<'a>(
    id: &'a str,
    saved: Option<&str>,
    version: u8,
    role: DeviceType,
    devices: &[super::devices::AudioDevice],
) -> Option<&'a str> {
    let exists = |name: &str| {
        devices
            .iter()
            .any(|device| device.device_type == role && device.name == name)
    };
    if exists(id) {
        return Some(id);
    }
    id.strip_suffix(legacy_role_suffix(&role))
        .filter(|stripped| version == 1 && saved == Some(*stripped) && exists(stripped))
}

pub(super) async fn resolve_start_devices(
    prefs: &RecordingPreferences,
    mic: Option<String>,
    system: Option<String>,
) -> Result<(Option<String>, Option<String>), String> {
    let linux = cfg!(target_os = "linux");
    let mut requested = [mic, system];
    for (index, role) in [DeviceType::Input, DeviceType::Output]
        .into_iter()
        .enumerate()
    {
        let saved = if index == 0 {
            prefs.preferred_mic_device.as_deref()
        } else {
            prefs.preferred_system_device.as_deref()
        };
        // An unresolved saved choice is judged by start_device_selection, not re-resolved.
        if prefs.unresolved_devices[index] && requested[index].as_deref() == saved {
            continue;
        }
        // A cached legacy argument may outlive migration by another preferences reader.
        if let Some(id) = requested[index].clone().filter(|id| id.ends_with(legacy_role_suffix(&role))) {
            let devices = super::devices::list_audio_devices().await;
            let resolved = devices.as_ref().ok().and_then(|devices| {
                resolve_cached_legacy_id(&id, saved, prefs.device_selection_version[index], role, devices)
                    .map(str::to_owned)
            });
            requested[index] = match (resolved, devices) {
                (Some(resolved), _) => Some(resolved),
                (None, Err(e)) if linux => return Err(e.to_string()),
                (None, _) => unresolved_start_device(index, id, linux)?,
            };
        }
    }
    let [mic, system] = requested;
    prefs.start_device_selection(mic, system, linux)
}

async fn normalize_legacy_preferences(prefs: &mut RecordingPreferences) {
    if prefs.device_selection_version.contains(&0) {
        match super::devices::list_audio_devices().await {
            Ok(devices) => normalize_device_preferences(prefs, &devices),
            Err(e) => {
                warn!("Cannot resolve legacy device preferences: {}", e);
                prefs.unresolved_devices = [
                    prefs.device_selection_version[0] == 0 && prefs.preferred_mic_device.is_some(),
                    prefs.device_selection_version[1] == 0
                        && prefs.preferred_system_device.is_some(),
                ];
            }
        }
    }
}

/// Default recordings folder name. It differs from official Meetily's
/// `meetily-recordings` so the branch build never writes into, re-processes, or
/// cleans up recordings owned by the official installation.
pub const DEFAULT_RECORDINGS_FOLDER_NAME: &str = "meetily-branch-recordings";

/// Platform directory that holds the recordings folder.
fn recordings_parent_folder() -> PathBuf {
    // Windows: %USERPROFILE%\Music, macOS: ~/Movies, Linux/Others: ~/Documents.
    // Falls back to Documents when the platform media folder is not available.
    #[cfg(target_os = "windows")]
    let media_dir = dirs::audio_dir();
    #[cfg(target_os = "macos")]
    let media_dir = dirs::video_dir();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let media_dir: Option<PathBuf> = None;

    media_dir
        .or_else(dirs::document_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Get the default recordings folder based on platform
pub fn get_default_recordings_folder() -> PathBuf {
    recordings_parent_folder().join(DEFAULT_RECORDINGS_FOLDER_NAME)
}

/// Ensure the recordings directory exists
pub fn ensure_recordings_directory(path: &PathBuf) -> Result<()> {
    if !path.exists() {
        std::fs::create_dir_all(path)?;
        info!("Created recordings directory: {:?}", path);
    }
    Ok(())
}

pub async fn load_recording_preferences<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<RecordingPreferences> {
    let store = match app.store("recording_preferences.json") {
        Ok(store) => store,
        Err(e) => {
            return Err(anyhow::anyhow!(
                "Failed to access recording preferences: {}",
                e
            ));
        }
    };

    let mut prefs = if let Some(value) = store.get("preferences") {
        match serde_json::from_value::<RecordingPreferences>(value.clone()) {
            Ok(p) => p,
            Err(e) => {
                warn!("Failed to deserialize preferences: {}, using defaults", e);
                RecordingPreferences::default()
            }
        }
    } else {
        info!("No stored preferences found, using defaults");
        RecordingPreferences::default()
    };

    if prefs.device_selection_version.contains(&0) {
        let previous = serde_json::to_value(&prefs)?;
        normalize_legacy_preferences(&mut prefs).await;
        let migrated = serde_json::to_value(&prefs)?;
        if previous != migrated {
            store.set("preferences", migrated);
            if let Err(e) = store.save() {
                // Keep the cached store equal to disk so the next load retries the migration.
                store.set("preferences", previous);
                warn!("Could not save migrated device preferences; using them for this session: {}", e);
            }
        }
    }

    info!("Loaded recording preferences: save_folder={:?}, auto_save={}, format={}, mic={:?}, system={:?}",
          prefs.save_folder, prefs.auto_save, prefs.file_format,
          prefs.preferred_mic_device, prefs.preferred_system_device);
    Ok(prefs)
}

pub async fn save_recording_preferences<R: Runtime>(
    app: &AppHandle<R>,
    preferences: &RecordingPreferences,
) -> Result<()> {
    info!("Saving recording preferences: save_folder={:?}, auto_save={}, format={}, mic={:?}, system={:?}",
          preferences.save_folder, preferences.auto_save, preferences.file_format,
          preferences.preferred_mic_device, preferences.preferred_system_device);

    let store = app
        .store("recording_preferences.json")
        .map_err(|e| anyhow::anyhow!("Failed to access store: {}", e))?;

    let mut normalized = preferences.clone();
    if let Some(value) = store.get("preferences") {
        if let Ok(saved) = serde_json::from_value::<RecordingPreferences>(value) {
            for (index, unchanged) in [
                saved.preferred_mic_device == normalized.preferred_mic_device,
                saved.preferred_system_device == normalized.preferred_system_device,
            ]
            .into_iter()
            .enumerate()
            {
                if unchanged && saved.device_selection_version[index] == 1 {
                    normalized.device_selection_version[index] = 1;
                }
            }
        }
    }
    normalize_legacy_preferences(&mut normalized).await;
    let preferences = &normalized;

    let prefs_value = serde_json::to_value(preferences)
        .map_err(|e| anyhow::anyhow!("Failed to serialize preferences: {}", e))?;

    let previous = store.get("preferences");
    store.set("preferences", prefs_value);

    if let Err(e) = store.save() {
        if let Some(previous) = previous {
            store.set("preferences", previous);
        } else {
            store.delete("preferences");
        }
        return Err(anyhow::anyhow!("Failed to save store to disk: {}", e));
    }

    ensure_recordings_directory(&preferences.save_folder)?;

    Ok(())
}

#[tauri::command]
pub async fn get_recording_preferences<R: Runtime>(
    app: AppHandle<R>,
) -> Result<RecordingPreferences, String> {
    load_recording_preferences(&app)
        .await
        .map_err(|e| format!("Failed to load recording preferences: {}", e))
}

#[tauri::command]
pub async fn set_recording_preferences<R: Runtime>(
    app: AppHandle<R>,
    preferences: RecordingPreferences,
) -> Result<(), String> {
    save_recording_preferences(&app, &preferences)
        .await
        .map_err(|e| format!("Failed to save recording preferences: {}", e))
}

#[tauri::command]
pub async fn get_default_recordings_folder_path() -> Result<String, String> {
    let path = get_default_recordings_folder();
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn open_recordings_folder<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let preferences = load_recording_preferences(&app)
        .await
        .map_err(|e| format!("Failed to load preferences: {}", e))?;

    ensure_recordings_directory(&preferences.save_folder)
        .map_err(|e| format!("Failed to create directory: {}", e))?;

    crate::utils::open_folder_in_file_manager(&preferences.save_folder, false)?;
    info!("Opened recordings folder: {}", preferences.save_folder.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `start_recording` passes its device arguments here, including two
    /// missing ones. Saved devices must not replace the system defaults.
    #[tokio::test]
    async fn missing_start_devices_ignore_saved_preferences() {
        for unresolved in [false, true] {
            let prefs = RecordingPreferences {
                preferred_mic_device: Some("Synthetic microphone".into()),
                preferred_system_device: Some("Synthetic system".into()),
                unresolved_devices: [unresolved; 2],
                ..RecordingPreferences::default()
            };
            assert_eq!(
                resolve_start_devices(&prefs, None, None).await,
                Ok((None, None))
            );
        }
    }

    #[test]
    fn default_recordings_folder_is_branch_owned() {
        let folder = get_default_recordings_folder();
        assert_eq!(
            folder.file_name().and_then(|name| name.to_str()),
            Some(DEFAULT_RECORDINGS_FOLDER_NAME)
        );
        assert_ne!(DEFAULT_RECORDINGS_FOLDER_NAME, "meetily-recordings");
    }

    #[test]
    fn a_stored_save_folder_is_replaced_by_the_current_default() {
        for stored in ["/Users/someone/Documents/meetily-recordings", "/Volumes/Old drive/meetings"] {
            let mut value = serde_json::to_value(RecordingPreferences::default()).unwrap();
            value["save_folder"] = serde_json::json!(stored);
            // Older macOS builds also stored a capture backend.
            value["system_audio_backend"] = serde_json::json!("coreaudio");
            let loaded: RecordingPreferences = serde_json::from_value(value).unwrap();
            assert_eq!(loaded.save_folder, get_default_recordings_folder());
        }
    }
}

#[cfg(test)]
mod device_preference_tests {
    use super::*;
    use crate::audio::devices::AudioDevice;

    fn mic(id: &str) -> AudioDevice {
        AudioDevice::new(id.into(), DeviceType::Input)
    }

    #[tokio::test]
    async fn cached_arguments_resolve_after_migration_roundtrip_and_default_stays_default() {
        let mut prefs = RecordingPreferences::default();
        prefs.device_selection_version = [0; 2];
        prefs.preferred_mic_device = Some("USB Mic (input)".into());
        prefs.preferred_system_device = Some("USB Speaker (output)".into());
        let devices = [
            mic("USB Mic"),
            AudioDevice::new("USB Speaker".into(), DeviceType::Output),
        ];
        normalize_device_preferences(&mut prefs, &devices);
        let reloaded: RecordingPreferences =
            serde_json::from_value(serde_json::to_value(prefs).unwrap()).unwrap();
        assert_eq!(reloaded.device_selection_version, [1; 2]);
        for (index, (id, saved, role, expected)) in [
            (
                "USB Mic (input)",
                reloaded.preferred_mic_device.as_deref(),
                DeviceType::Input,
                "USB Mic",
            ),
            (
                "USB Speaker (output)",
                reloaded.preferred_system_device.as_deref(),
                DeviceType::Output,
                "USB Speaker",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                resolve_cached_legacy_id(
                    id,
                    saved,
                    reloaded.device_selection_version[index],
                    role,
                    &devices,
                ),
                Some(expected),
            );
        }
        assert_eq!(
            resolve_start_devices(&reloaded, None, None).await.unwrap(),
            (None, None),
        );
    }

    #[test]
    fn cached_argument_prefers_exact_literal_id_for_the_same_role() {
        for (role, id) in [
            (DeviceType::Input, "USB (input)"),
            (DeviceType::Output, "USB (output)"),
        ] {
            let devices = [
                AudioDevice::new("USB".into(), role.clone()),
                AudioDevice::new(id.into(), role.clone()),
            ];
            for version in [0, 1] {
                assert_eq!(
                    resolve_cached_legacy_id(id, Some("USB"), version, role.clone(), &devices),
                    Some(id),
                );
            }
        }
    }

    #[test]
    fn cached_argument_rejects_unproven_or_unresolved_aliases() {
        for (role, other_role, id) in [
            (DeviceType::Input, DeviceType::Output, "USB (input)"),
            (DeviceType::Output, DeviceType::Input, "USB (output)"),
        ] {
            let canonical = [AudioDevice::new("USB".into(), role.clone())];
            let wrong_role = [
                AudioDevice::new("USB".into(), other_role.clone()),
                AudioDevice::new(id.into(), other_role),
            ];
            for (saved, version, devices) in [
                (Some("USB"), 1, wrong_role.as_slice()),
                (Some("USB"), 1, &[][..]),
                (Some("unrelated"), 1, canonical.as_slice()),
                (None, 1, canonical.as_slice()),
                (Some("USB"), 0, canonical.as_slice()),
                (Some(id), 0, canonical.as_slice()),
            ] {
                assert_eq!(
                    resolve_cached_legacy_id(id, saved, version, role.clone(), devices),
                    None,
                );
            }
        }
    }

    #[test]
    fn cached_argument_strips_exactly_one_role_suffix() {
        for (role, id, saved) in [
            (DeviceType::Input, "USB (input) (input)", "USB (input)"),
            (DeviceType::Output, "USB (output) (output)", "USB (output)"),
        ] {
            let devices = [
                AudioDevice::new("USB".into(), role.clone()),
                AudioDevice::new(saved.into(), role.clone()),
            ];
            assert_eq!(
                resolve_cached_legacy_id(id, Some(saved), 1, role.clone(), &devices),
                Some(saved),
            );
            assert_eq!(
                resolve_cached_legacy_id(id, Some("USB"), 1, role, &devices),
                None,
            );
        }
    }

    #[test]
    fn resolved_role_is_not_reinterpreted_when_other_role_is_still_legacy() {
        let mut prefs = RecordingPreferences::default();
        prefs.device_selection_version = [0; 2];
        prefs.preferred_mic_device = Some("USB (input) (input)".into());
        prefs.preferred_system_device = Some("missing (output)".into());
        normalize_device_preferences(&mut prefs, &[mic("USB (input)")]);
        assert_eq!(prefs.device_selection_version, [1, 0]);
        let mut reloaded: RecordingPreferences =
            serde_json::from_value(serde_json::to_value(prefs).unwrap()).unwrap();
        normalize_device_preferences(&mut reloaded, &[mic("USB")]);
        assert_eq!(
            reloaded.preferred_mic_device.as_deref(),
            Some("USB (input)")
        );
    }

    #[test]
    fn absent_version_is_legacy_and_partial_resolution_survives_roundtrip() {
        let mut value = serde_json::to_value(RecordingPreferences::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("device_selection_version");
        value["preferred_mic_device"] = serde_json::json!("USB Mic (input)");
        value["preferred_system_device"] = serde_json::json!("missing (output)");
        let mut prefs: RecordingPreferences = serde_json::from_value(value).unwrap();
        assert_eq!(prefs.device_selection_version[0], 0);
        normalize_device_preferences(&mut prefs, &[mic("USB Mic")]);
        assert_eq!(prefs.preferred_mic_device.as_deref(), Some("USB Mic"));
        assert_eq!(prefs.device_selection_version, [1, 0]);
        let started =
            prefs.start_device_selection(Some("USB Mic".into()), Some("missing (output)".into()), cfg!(target_os = "linux"));
        if cfg!(target_os = "linux") {
            assert!(started.is_err());
        } else {
            assert_eq!(started.unwrap(), (Some("USB Mic".into()), None));
        }
        prefs.auto_save = false;
        let mut reloaded: RecordingPreferences =
            serde_json::from_value(serde_json::to_value(prefs).unwrap()).unwrap();
        normalize_device_preferences(&mut reloaded, &[mic("USB Mic")]);
        assert_eq!(
            reloaded.preferred_system_device.as_deref(),
            Some("missing (output)")
        );
        let started =
            reloaded.start_device_selection(None, Some("missing (output)".into()), cfg!(target_os = "linux"));
        if cfg!(target_os = "linux") {
            assert!(started.is_err());
        } else {
            assert_eq!(started.unwrap(), (None, None));
        }
    }

    #[test]
    fn wrong_role_or_empty_inventory_cannot_resolve_legacy_choice() {
        let mut prefs = RecordingPreferences::default();
        prefs.device_selection_version = [0; 2];
        prefs.preferred_mic_device = Some("USB (input)".into());
        normalize_device_preferences(
            &mut prefs,
            &[AudioDevice::new("USB".into(), DeviceType::Output)],
        );
        assert_eq!(prefs.device_selection_version[0], 0);
        normalize_device_preferences(&mut prefs, &[]);
        assert_eq!(
            prefs
                .start_device_selection(Some("USB (input)".into()), None, cfg!(target_os = "linux"))
                .is_err(),
            cfg!(target_os = "linux")
        );
    }

    #[test]
    fn exact_ids_win_and_current_ids_are_never_suffix_parsed() {
        for version in [0, 1] {
            let mut prefs = RecordingPreferences::default();
            prefs.device_selection_version = [version; 2];
            prefs.preferred_mic_device = Some("USB (input)".into());
            normalize_device_preferences(&mut prefs, &[mic("USB"), mic("USB (input)")]);
            assert_eq!(prefs.preferred_mic_device.as_deref(), Some("USB (input)"));
        }
        let mut prefs = RecordingPreferences::default();
        prefs.preferred_mic_device = Some("USB (input)".into());
        normalize_device_preferences(&mut prefs, &[mic("USB")]);
        assert_eq!(prefs.preferred_mic_device.as_deref(), Some("USB (input)"));
    }

    #[test]
    fn unresolved_legacy_choice_survives_and_blocks_only_that_choice() {
        let mut prefs = RecordingPreferences::default();
        prefs.device_selection_version = [0; 2];
        prefs.preferred_mic_device = Some("Old ALSA (input)".into());
        let devices = vec![mic("pulse-source")];
        normalize_device_preferences(&mut prefs, &devices);
        assert_eq!(prefs.device_selection_version[0], 0);
        assert_eq!(
            prefs.preferred_mic_device.as_deref(),
            Some("Old ALSA (input)")
        );
        assert_eq!(
            prefs
                .start_device_selection(Some("Old ALSA (input)".into()), None, cfg!(target_os = "linux"))
                .is_err(),
            cfg!(target_os = "linux")
        );
        assert!(prefs.start_device_selection(None, None, cfg!(target_os = "linux")).is_ok());
        assert!(prefs
            .start_device_selection(Some("pulse-source".into()), None, cfg!(target_os = "linux"))
            .is_ok());
        prefs.preferred_mic_device = None;
        normalize_device_preferences(&mut prefs, &devices);
        assert_eq!(prefs.device_selection_version, [1; 2]);
    }

    #[tokio::test]
    async fn unresolved_legacy_selection_falls_back_off_linux_and_keeps_saved_value() {
        let mut prefs = RecordingPreferences::default();
        prefs.device_selection_version = [0; 2];
        prefs.preferred_mic_device = Some("AirPods (input)".into());
        prefs.preferred_system_device = Some("BlackHole (output)".into());
        normalize_device_preferences(&mut prefs, &[]);
        let started = resolve_start_devices(&prefs, Some("AirPods (input)".into()), None).await;
        if cfg!(target_os = "linux") {
            assert!(started.is_err());
        } else {
            assert_eq!(started.unwrap(), (Some("AirPods (input)".into()), None));
        }
        let started = resolve_start_devices(&prefs, None, Some("BlackHole (output)".into())).await;
        if cfg!(target_os = "linux") {
            assert!(started.is_err());
        } else {
            assert_eq!(started.unwrap(), (None, None));
        }
        assert_eq!(prefs.preferred_mic_device.as_deref(), Some("AirPods (input)"));
        assert_eq!(prefs.device_selection_version, [0; 2]);
        assert_eq!(prefs.preferred_system_device.as_deref(), Some("BlackHole (output)"));
        normalize_device_preferences(&mut prefs, &[mic("AirPods")]);
        assert_eq!(prefs.preferred_mic_device.as_deref(), Some("AirPods"));
        assert_eq!(prefs.device_selection_version[0], 1);
    }

    #[test]
    fn unresolved_legacy_start_policy_per_platform() {
        let mut prefs = RecordingPreferences::default();
        prefs.device_selection_version = [0; 2];
        prefs.preferred_mic_device = Some("AirPods (input)".into());
        prefs.preferred_system_device = Some("BlackHole (output)".into());
        normalize_device_preferences(&mut prefs, &[]);
        let saved = || (Some("AirPods (input)".to_string()), Some("BlackHole (output)".to_string()));

        let (mic, system) = saved();
        assert!(prefs.start_device_selection(mic, system, true).unwrap_err().contains("microphone"));
        assert!(prefs.start_device_selection(None, saved().1, true).unwrap_err().contains("system-audio"));

        let (mic, system) = saved();
        assert_eq!(
            prefs.start_device_selection(mic, system, false).unwrap(),
            (Some("AirPods (input)".into()), None)
        );
        for linux in [true, false] {
            assert_eq!(
                prefs.start_device_selection(Some("New Mic".into()), Some("New Speaker".into()), linux).unwrap(),
                (Some("New Mic".into()), Some("New Speaker".into()))
            );
            assert_eq!(prefs.start_device_selection(None, None, linux).unwrap(), (None, None));
        }

        assert_eq!(prefs.device_selection_version, [0; 2]);
        normalize_device_preferences(&mut prefs, &[AudioDevice::new("BlackHole".into(), DeviceType::Output)]);
        assert_eq!(prefs.preferred_system_device.as_deref(), Some("BlackHole"));
        assert_eq!(prefs.device_selection_version[1], 1);
    }
}
