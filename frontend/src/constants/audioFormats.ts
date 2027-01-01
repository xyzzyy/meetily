// Keep the extension list in sync with src-tauri/src/audio/constants.rs.
const audioFormats = ['MP4', 'M4A', 'WAV', 'MP3', 'FLAC', 'OGG', 'AAC', 'MKV', 'WebM', 'WMA'];
const audioExtensions = new Set(audioFormats.map(format => format.toLowerCase()));

export function isAudioExtension(extension: string): boolean {
  return audioExtensions.has(extension);
}

export function getAudioFormatsDisplayList(): string {
  return audioFormats.join(', ');
}
