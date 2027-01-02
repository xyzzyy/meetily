/// Supported audio file extensions for import and retranscription.
///
/// WAV, MP3, FLAC and OGG are decoded by Symphonia, the rest through FFmpeg.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp4", "m4a", "wav", "mp3", "flac", "ogg", "aac", "mkv", "webm", "wma"
];

/// Capture mixing windows also define the live resampler frame boundaries.
pub(crate) const MIXING_WINDOW_MS: usize = 600;
