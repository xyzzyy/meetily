// src/audio/mod.rs
pub mod audio_processing;
pub mod decoder;
pub mod encode;
pub mod ffmpeg;
pub mod vad;

// Modularized device management
pub mod capture;
pub mod devices;
pub mod permissions;

// Device detection for adaptive buffering
pub mod device_detection;
pub mod ffmpeg_mixer; // NEW: FFmpeg-style adaptive audio mixer

// New simplified audio system
pub mod device_monitor; // NEW: Device disconnect/reconnect monitoring
pub mod diarization_stems;
pub mod hardware_detector;
pub mod incremental_saver; // NEW: Incremental audio saving with checkpoints
pub(crate) mod lifecycle;
mod capture_resampler;
pub mod pipeline;
pub mod recording_commands;
pub mod recording_manager;
pub mod recording_preferences;
pub mod recording_saver;
pub mod recording_state;
pub(crate) mod source_gate;
pub mod stream;

// Transcription module (provider abstraction, engine management, worker pool)
pub mod transcription;

// Shared utilities for import and retranscription
pub(crate) mod common;

// Shared constants
pub mod constants;

// Retranscription module (re-process stored audio with different settings)
pub(crate) mod enhancement;
pub(crate) mod enhancement_review;
pub mod retranscription;

// Import module (import external audio files as new meetings)
pub mod import;

pub use devices::{
    default_input_device, default_output_device, device_from_id,
    list_audio_devices, parse_audio_device, trigger_audio_permission, AudioDevice,
    AudioTranscriptionEngine, DeviceControl, DeviceType, LAST_AUDIO_CAPTURE,
};

// Export new simplified components
pub use hardware_detector::{GpuType, HardwareProfile, PerformanceTier};
pub use recording_manager::RecordingManager;
pub use recording_state::{
    AudioChunk, ProcessedAudioChunk, RecordingState,
};

// Microphone processing configuration
pub use ffmpeg_mixer::RNNOISE_APPLY_ENABLED;
