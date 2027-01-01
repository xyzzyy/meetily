use anyhow::Result;
use cpal::traits::{DeviceTrait, HostTrait};

use crate::audio::devices::configuration::{AudioDevice, DeviceType};

/// Build the output device list from the names the host reports.
fn output_devices_from_names(names: impl IntoIterator<Item = String>) -> Vec<AudioDevice> {
    names
        .into_iter()
        .map(|name| AudioDevice::new(name, DeviceType::Output))
        .collect()
}

/// List the macOS audio devices that report a usable format
pub fn configure_macos_audio(host: &cpal::Host) -> Result<Vec<AudioDevice>> {
    let mut devices: Vec<AudioDevice> = Vec::new();

    for device in host.input_devices()? {
        if let Ok(name) = device.name() {
            devices.push(AudioDevice::new(name, DeviceType::Input));
        }
    }

    // Use default host for all macOS output devices
    // Core Audio backend uses direct cidre API for system capture, not cpal
    let output_names = host
        .output_devices()?
        .filter_map(|device| device.name().ok());
    devices.extend(output_devices_from_names(output_names));

    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_devices_include_names_with_speakers() {
        let devices = output_devices_from_names(["MacBook Pro Speakers".to_string()]);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "MacBook Pro Speakers");
        assert_eq!(devices[0].device_type, DeviceType::Output);
    }
}
