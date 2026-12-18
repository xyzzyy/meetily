use anyhow::Result;
use cpal::traits::{DeviceTrait, HostTrait};
use log::{info, warn};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use crate::audio::capture::pulse_enumerator::PulseListError;
use crate::audio::capture::{
    default_pulse_sink_name, default_pulse_source_name, list_pulse_sinks, list_pulse_sources,
    PulseSink, PulseSource,
};
use crate::audio::devices::configuration::{AudioDevice, DeviceType};

/// Global lock serializing every interaction with alsa-lib on Linux.
///
/// alsa-lib's config/cache functions (`snd_device_name_hint`,
/// `snd_config_update_r`) and PCM open functions (`snd_pcm_open`, called
/// internally by `default_input_config`/`default_output_config`/
/// `build_input_stream`) all mutate a process-global config cache and are not
/// safe to call concurrently from multiple threads. `list_audio_devices()` is
/// polled every few seconds by the device disconnect/reconnect monitor
/// (device_monitor.rs) while a recording is active, and PCM setup happens on
/// another Tokio worker thread whenever a cpal fallback stream starts
/// (degraded mode, stale saved preference, permission trigger, etc.). Without
/// serialization, an overlapping call corrupts alsa-lib's heap state, which
/// glibc eventually detects and aborts the process on — this is what produced
/// the SIGABRT crashes after ~30 minutes of recording.
pub(crate) static ALSA_GLOBAL_LOCK: Mutex<()> = Mutex::new(());

/// Degraded-mode filter: which raw cpal/ALSA PCM names are worth showing
/// when the PulseAudio/PipeWire server can't be reached.
///
/// A whitelist is deliberately used instead of a blacklist: ALSA exposes many
/// plugins, rate converters, and user-defined aliases (~/.asoundrc) that all
/// look like plausible devices. Blacklisting them is endless and still leaves
/// the list confusing. The whitelist gives a bounded, predictable fallback.
pub(crate) fn is_useful_alsa_endpoint(name: &str) -> bool {
    matches!(name.to_lowercase().as_str(), "default" | "pipewire" | "pulse")
}

/// Last seen display label per device ID, so events about a device that has
/// just disappeared can still show its readable name.
static LABEL_CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn remember_labels(devices: &[AudioDevice]) {
    let mut cache = LABEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = cache.get_or_insert_with(HashMap::new);
    for device in devices {
        if let Some(label) = &device.label {
            map.insert(device.name.clone(), label.clone());
        }
    }
}

/// Display label for a device ID; the ID itself when no label was seen yet.
pub fn cached_label(id: &str) -> String {
    let cache = LABEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .as_ref()
        .and_then(|map| map.get(id).cloned())
        .unwrap_or_else(|| id.to_string())
}

const GENERIC_INPUT_LABEL: &str = "Microphone";
const GENERIC_OUTPUT_LABEL: &str = "System Audio";

/// Display labels for one role (inputs or outputs), aligned with `entries`
/// (`(id, description)`). Empty descriptions become the generic role label,
/// never the raw ID. Devices sharing a label get a number, assigned by the
/// rank of their exact ID so it does not depend on enumeration order. A
/// generated caption never equals another device's literal description. The
/// numbering is display-only and never part of an identity.
fn role_labels(entries: &[(&str, &str)], generic: &str) -> Vec<String> {
    let base: Vec<String> = entries
        .iter()
        .map(|(_, description)| {
            let trimmed = description.trim();
            if trimmed.is_empty() {
                generic.to_string()
            } else {
                trimmed.to_string()
            }
        })
        .collect();

    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, label) in base.iter().enumerate() {
        groups.entry(label.as_str()).or_default().push(index);
    }

    let mut taken: HashSet<String> = base.iter().cloned().collect();
    let mut labels = base.clone();
    for (label, mut members) in groups {
        if members.len() < 2 {
            continue;
        }
        members.sort_by(|a, b| entries[*a].0.cmp(entries[*b].0).then(a.cmp(b)));
        let mut number = 1usize;
        for index in members {
            let candidate = loop {
                let candidate = format!("{} {}", label, number);
                number += 1;
                if !taken.contains(&candidate) {
                    break candidate;
                }
            };
            taken.insert(candidate.clone());
            labels[index] = candidate;
        }
    }
    labels
}

fn pulse_source_devices(sources: &[PulseSource], default_name: Option<&str>) -> Vec<AudioDevice> {
    let entries: Vec<(&str, &str)> = sources
        .iter()
        .map(|s| (s.source_name.as_str(), s.description.as_str()))
        .collect();
    let labels = role_labels(&entries, GENERIC_INPUT_LABEL);
    sources
        .iter()
        .zip(labels)
        .map(|(source, label)| {
            AudioDevice::new(source.source_name.clone(), DeviceType::Input)
                .with_label(label)
                .with_default(Some(source.source_name.as_str()) == default_name)
        })
        .collect()
}

fn pulse_sink_devices(sinks: &[PulseSink], default_name: Option<&str>) -> Vec<AudioDevice> {
    let entries: Vec<(&str, &str)> = sinks
        .iter()
        .map(|s| (s.name.as_str(), s.description.as_str()))
        .collect();
    let labels = role_labels(&entries, GENERIC_OUTPUT_LABEL);
    sinks
        .iter()
        .zip(labels)
        .map(|(sink, label)| {
            AudioDevice::new(sink.name.clone(), DeviceType::Output)
                .with_label(label)
                .with_default(Some(sink.name.as_str()) == default_name)
        })
        .collect()
}

/// Configure Linux audio devices.
///
/// In the nominal case (PulseAudio/PipeWire server reachable) both the
/// microphone list and the system-audio list come from the server's own
/// introspection: real human-readable descriptions, no ~/.asoundrc monitor-hint
/// scanning, and no cpal/ALSA enumeration at all. This is the only way to show
/// the same labels as the desktop's native audio settings (KDE, GNOME…).
///
/// If the server is unreachable, fall back to a short whitelist of ALSA
/// endpoints (`default`, `pipewire`, `pulse`) so the list is never empty.
///
/// See audio/capture/pulse_linux.rs for the actual capture implementation.
pub fn configure_linux_audio(host: &cpal::Host) -> Result<Vec<AudioDevice>> {
    let mut devices = Vec::new();

    // ------------------------------------------------------------------
    // Microphones — nominal path: real PulseAudio/PipeWire input sources.
    // ------------------------------------------------------------------
    match list_pulse_sources() {
        Ok(sources) => {
            info!(
                "🎙️ configure_linux_audio: PulseAudio/PipeWire gave {} input source(s)",
                sources.len()
            );
            let default_source = default_pulse_source_name().unwrap_or_else(|e| {
                warn!("configure_linux_audio: default source query failed: {}", e);
                None
            });
            devices.extend(pulse_source_devices(&sources, default_source.as_deref()));
        }
        Err(e) if e.is::<PulseListError>() => return Err(e),
        Err(e) => {
            warn!(
                "🎙️ configure_linux_audio: failed to list PulseAudio/PipeWire sources ({}); falling back to filtered ALSA endpoints",
                e
            );

            // Serialize every alsa-lib call: see ALSA_GLOBAL_LOCK doc comment above.
            let input_devices: Vec<_> = {
                let _guard = ALSA_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                host.input_devices()?.collect()
            };

            let mut kept_any = false;
            for device in input_devices {
                if let Ok(name) = device.name() {
                    if is_useful_alsa_endpoint(&name) {
                        devices.push(AudioDevice::new(name, DeviceType::Input));
                        kept_any = true;
                    }
                }
            }

            if !kept_any {
                warn!("🎙️ configure_linux_audio: no useful ALSA endpoint found; adding 'default' so the list is never empty");
                devices.push(AudioDevice::new("default".to_string(), DeviceType::Input));
            }
        }
    }

    // ------------------------------------------------------------------
    // System Audio — unchanged from US-01: PulseAudio/PipeWire sinks.
    // ------------------------------------------------------------------
    match list_pulse_sinks() {
        Ok(sinks) => {
            info!(
                "🎙️ configure_linux_audio: list_pulse_sinks returned {} sink(s)",
                sinks.len()
            );
            let default_sink = default_pulse_sink_name().unwrap_or_else(|e| {
                warn!("configure_linux_audio: default sink query failed: {}", e);
                None
            });
            devices.extend(pulse_sink_devices(&sinks, default_sink.as_deref()));
        }
        Err(e) if e.is::<PulseListError>() => return Err(e),
        Err(e) => {
            warn!("Failed to list PulseAudio/PipeWire sinks for System Audio: {}", e);
        }
    }

    remember_labels(&devices);
    Ok(devices)
}
