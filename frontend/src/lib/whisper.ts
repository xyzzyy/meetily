import { invoke } from '@tauri-apps/api/core';

export interface ModelInfo {
  name: string;
  path: string;
  is_shared?: boolean;
  size_mb: number;
  accuracy: ModelAccuracy;
  speed: ProcessingSpeed;
  status: ModelStatus;
  description?: string;
}

export type ModelAccuracy = 'High' | 'Good' | 'Decent';
export type ProcessingSpeed = 'Slow' | 'Medium' | 'Fast' | 'Very Fast';

export type ModelStatus =
  | 'Available'
  | 'Missing'
  | { Downloading: { progress: number } }
  | { Error: string }
  | { Corrupted: { file_size: number; expected_min_size: number } };

export type CancelDownloadOutcome = 'cancelled' | 'pending';

export function getModelIcon(accuracy: ModelAccuracy): string {
  if (accuracy === 'High') return '🔥';
  if (accuracy === 'Good') return '⚡';
  if (accuracy === 'Decent') return '🚀';
  return '📊';
}

export function formatFileSize(sizeMb: number): string {
  return sizeMb >= 1000 ? `${(sizeMb / 1000).toFixed(1)}GB` : `${sizeMb}MB`;
}

export function isQuantizedModel(modelName: string): boolean {
  return modelName.includes('-q');
}

function getModelType(modelName: string): 'f16' | 'q5_1' | 'q5_0' | 'q4_0' {
  if (modelName.includes('-q5_1')) return 'q5_1';
  if (modelName.includes('-q5_0')) return 'q5_0';
  if (modelName.includes('-q4_0')) return 'q4_0';
  return 'f16';
}

export function getModelPerformanceBadge(modelName: string): { label: string; color: string } {
  const badges = {
    f16: { label: 'Full Precision', color: 'blue' },
    q5_1: { label: 'Balanced+', color: 'green' },
    q5_0: { label: 'Balanced', color: 'green' },
    q4_0: { label: 'Fast', color: 'orange' },
  };
  return badges[getModelType(modelName)] ?? { label: 'Standard', color: 'gray' };
}

export function getModelTagline(modelName: string, speed: ProcessingSpeed, accuracy: ModelAccuracy): string {
  const speedText: Record<ProcessingSpeed, string> = {
    'Very Fast': 'Real time',
    Fast: 'Fast processing',
    Medium: 'Moderate speed',
    Slow: 'Slower processing',
  };
  const baseName = modelName.replace(/-q[45]_[01]$/, '');
  const features: Record<string, string> = {
    'large-v3': 'Most accurate',
    'large-v3-turbo': 'Best accuracy with speed',
    medium: accuracy === 'High' ? 'Professional quality' : 'Balanced quality',
    small: 'Good accuracy',
    base: 'Balanced quality',
    tiny: 'Fastest option',
  };
  let featureText = features[baseName] || '';
  if (isQuantizedModel(modelName)) {
    const quant = getModelType(modelName);
    if (quant === 'q5_0') featureText += ', optimized';
    else if (quant === 'q4_0') featureText += ', ultra fast';
  }
  return `${speedText[speed]} • ${featureText}`;
}

export class WhisperAPI {
  static init = (): Promise<void> => invoke('whisper_init');
  static getAvailableModels = (): Promise<ModelInfo[]> => invoke('whisper_get_available_models');
  static loadModel = (modelName: string): Promise<void> => invoke('whisper_load_model', { modelName });
  static getCurrentModel = (): Promise<string | null> => invoke('whisper_get_current_model');
  static isModelLoaded = (): Promise<boolean> => invoke('whisper_is_model_loaded');
  static transcribeAudio = (audioData: number[]): Promise<string> => invoke('whisper_transcribe_audio', { audioData });
  static getModelsDirectory = (): Promise<string> => invoke('whisper_get_models_directory');
  static downloadModel = (modelName: string): Promise<void> => invoke('whisper_download_model', { modelName });
  static cancelDownload = (modelName: string): Promise<CancelDownloadOutcome> => invoke('whisper_cancel_download', { modelName });
  static deleteCorruptedModel = (modelName: string): Promise<string> => invoke('whisper_delete_corrupted_model', { modelName });
  static hasAvailableModels = (): Promise<boolean> => invoke('whisper_has_available_models');
  static validateModelReady = (): Promise<string> => invoke('whisper_validate_model_ready');
  static openModelsFolder = (): Promise<void> => invoke('open_models_folder');
}
