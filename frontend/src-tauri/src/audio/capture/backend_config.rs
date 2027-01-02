// Each platform has one capture backend. Keep the legacy settings IDs.
#[cfg(target_os = "macos")]
pub const BACKEND_ID: &str = "coreaudio";
#[cfg(not(target_os = "macos"))]
pub const BACKEND_ID: &str = "screencapturekit";

pub fn validate_backend(backend: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    match backend.to_lowercase().as_str() {
        BACKEND_ID | "core_audio" | "screencapturekit" => Ok(()),
        _ => Err(format!("Invalid backend: {backend}")),
    }

    #[cfg(not(target_os = "macos"))]
    if backend == BACKEND_ID {
        Ok(())
    } else {
        Err(format!("Backend {backend} not available on this platform"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_current_and_legacy_backend_ids() {
        assert!(validate_backend(BACKEND_ID).is_ok());
        assert!(validate_backend("screencapturekit").is_ok());
        assert!(validate_backend("unknown").is_err());
        #[cfg(target_os = "macos")]
        assert!(validate_backend("Core_Audio").is_ok());
    }
}
