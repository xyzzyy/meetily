use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait};
use log::{debug, warn};

use crate::audio::devices::configuration::{AudioDevice, DeviceType};

/// List the Windows audio devices. The default cpal host is WASAPI.
pub fn configure_windows_audio(host: &cpal::Host) -> Result<Vec<AudioDevice>> {
    let mut devices = Vec::new();

    // Output devices are captured in loopback mode.
    match host.output_devices() {
        Ok(output_devices) => devices.extend(
            output_devices
                .filter_map(|device| device.name().ok())
                .map(|name| AudioDevice::new(name, DeviceType::Output)),
        ),
        Err(e) => warn!("Failed to enumerate WASAPI output devices: {}", e),
    }

    match host.input_devices() {
        Ok(input_devices) => devices.extend(
            input_devices
                .filter_map(|device| device.name().ok())
                .map(|name| AudioDevice::new(name, DeviceType::Input)),
        ),
        Err(e) => warn!("Failed to enumerate WASAPI input devices: {}", e),
    }

    debug!("Found {} Windows audio devices", devices.len());
    Ok(devices)
}

/// Find a device by its exact name and get its WASAPI mix format.
///
/// A missing device is replaced by the current default, so a recording can start.
/// The device monitor then reports the missing name, and the recovery for a
/// disconnected device tells the user and corrects the name.
pub fn get_windows_device(audio_device: &AudioDevice) -> Result<(cpal::Device, cpal::SupportedStreamConfig)> {
    let host = cpal::default_host();
    let is_requested =
        |device: &cpal::Device| device.name().is_ok_and(|name| name == audio_device.name);

    match audio_device.device_type {
        DeviceType::Input => {
            let device = match host.input_devices()?.find(is_requested) {
                Some(device) => device,
                None => {
                    warn!("Input device '{}' not found, using the default input device", audio_device.name);
                    host.default_input_device()
                        .ok_or_else(|| anyhow!("Device not found: {}", audio_device.name))?
                }
            };
            let config = device
                .default_input_config()
                .map_err(|e| anyhow!("Failed to get default input config: {}", e))?;
            Ok((device, config))
        }
        DeviceType::Output => {
            let device = match host.output_devices()?.find(is_requested) {
                Some(device) => device,
                None => {
                    warn!("Output device '{}' not found, using the default output device", audio_device.name);
                    host.default_output_device()
                        .ok_or_else(|| anyhow!("Device not found: {}", audio_device.name))?
                }
            };
            let config = device
                .default_output_config()
                .map_err(|e| anyhow!("Failed to get default output config: {}", e))?;
            Ok((device, config))
        }
    }
}
