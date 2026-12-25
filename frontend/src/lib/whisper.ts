import { invoke } from '@tauri-apps/api/core';

export interface ModelInfo {
  name: string;
  path: string;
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
  switch (accuracy) {
    case 'High': return '🔥';
    case 'Good': return '⚡';
    case 'Decent': return '🚀';
    default: return '📊';
  }
}

export function formatFileSize(sizeMb: number, spaced = false): string {
  const sep = spaced ? ' ' : '';
  if (sizeMb >= 1000) {
    return `${(sizeMb / 1000).toFixed(1)}${sep}GB`;
  }
  return `${sizeMb}${sep}MB`;
}

export function getModelType(modelName: string): 'f16' | 'q5_1' | 'q5_0' {
  if (modelName.includes('-q5_1')) return 'q5_1';
  if (modelName.includes('-q5_0')) return 'q5_0';
  return 'f16';
}

export function getModelBaseName(modelName: string): string {
  return modelName.replace(/-q5_[01]$/, '');
}

export function isQuantizedModel(modelName: string): boolean {
  return modelName.includes('-q');
}

export function getModelPerformanceBadge(modelName: string): { label: string; color: string } {
  const type = getModelType(modelName);
  switch (type) {
    case 'f16':
      return { label: 'Full Precision', color: 'blue' };
    case 'q5_1':
      return { label: 'Balanced+', color: 'green' };
    case 'q5_0':
      return { label: 'Balanced', color: 'green' };
  }
}

export function getModelTagline(modelName: string, speed: ProcessingSpeed, accuracy: ModelAccuracy): string {
  const isQuantized = isQuantizedModel(modelName);
  const baseName = getModelBaseName(modelName);

  let speedText = '';
  switch (speed) {
    case 'Very Fast':
      speedText = 'Real time';
      break;
    case 'Fast':
      speedText = 'Fast processing';
      break;
    case 'Medium':
      speedText = 'Moderate speed';
      break;
    case 'Slow':
      speedText = 'Slower processing';
      break;
  }

  let featureText = '';
  if (baseName === 'large-v3') {
    featureText = 'Most accurate';
  } else if (baseName === 'large-v3-turbo') {
    featureText = 'Best accuracy with speed';
  } else if (baseName === 'medium') {
    featureText = accuracy === 'High' ? 'Professional quality' : 'Balanced quality';
  } else if (baseName === 'small') {
    featureText = 'Good accuracy';
  } else if (baseName === 'base') {
    featureText = 'Balanced quality';
  } else if (baseName === 'tiny') {
    featureText = 'Fastest option';
  }

  if (isQuantized && getModelType(modelName) === 'q5_0') {
    featureText += ', optimized';
  }

  return `${speedText} • ${featureText}`;
}

export class WhisperAPI {
  static async init(): Promise<void> {
    await invoke('whisper_init');
  }

  static async getAvailableModels(): Promise<ModelInfo[]> {
    return await invoke('whisper_get_available_models');
  }

  static async downloadModel(modelName: string): Promise<void> {
    await invoke('whisper_download_model', { modelName });
  }

  static async cancelDownload(modelName: string): Promise<CancelDownloadOutcome> {
    return await invoke<CancelDownloadOutcome>('whisper_cancel_download', { modelName });
  }

  static async deleteCorruptedModel(modelName: string): Promise<string> {
    return await invoke('whisper_delete_corrupted_model', { modelName });
  }
}
