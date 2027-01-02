import { invoke } from '@tauri-apps/api/core';
export { formatFileSize, getModelIcon, type CancelDownloadOutcome, type ModelAccuracy, type ModelStatus } from './whisper';
import type { CancelDownloadOutcome, ModelAccuracy, ModelStatus } from './whisper';

export interface ParakeetModelInfo {
  name: string;
  path: string;
  is_shared?: boolean;
  size_mb: number;
  accuracy: ModelAccuracy;
  speed: ProcessingSpeed;
  status: ModelStatus;
  description?: string;
  quantization: QuantizationType;
}

export type QuantizationType = 'FP32' | 'Int8';
export type ProcessingSpeed = 'Slow' | 'Medium' | 'Fast' | 'Very Fast' | 'Ultra Fast';
export type ParakeetDownloadEventStatus = 'downloading' | 'completed' | 'cancelled';

export interface ParakeetDownloadProgressEvent {
  modelName: string;
  progress: number;
  downloaded_bytes?: number;
  total_bytes?: number;
  downloaded_mb?: number;
  total_mb?: number;
  speed_mbps?: number;
  status: ParakeetDownloadEventStatus;
}

export interface ModelDisplayInfo {
  friendlyName: string;
  icon: string;
  tagline: string;
  recommended?: boolean;
  tier: 'fastest' | 'balanced' | 'precise';
}

export const MODEL_DISPLAY_CONFIG: Record<string, ModelDisplayInfo> = {
  'parakeet-tdt-0.6b-v3-int8': {
    friendlyName: 'Lightning',
    icon: '⚡',
    tagline: 'Real time • Best for speed, great accuracy',
    recommended: true,
    tier: 'fastest',
  },
  'parakeet-tdt-0.6b-v2-int8': {
    friendlyName: 'Compact',
    icon: '📦',
    tagline: 'Real time • Smaller size',
    tier: 'balanced',
  },
  'parakeet-tdt-0.6b-v3-fp32': {
    friendlyName: 'Precise',
    icon: '🎯',
    tagline: '20x real-time • Higher accuracy',
    tier: 'precise',
  },
};

export const getModelDisplayName = (modelName: string): string =>
  MODEL_DISPLAY_CONFIG[modelName]?.friendlyName || modelName;

export const getModelDisplayInfo = (modelName: string): ModelDisplayInfo | null =>
  MODEL_DISPLAY_CONFIG[modelName] || null;

export class ParakeetAPI {
  static init = (): Promise<void> => invoke('parakeet_init');
  static getAvailableModels = (): Promise<ParakeetModelInfo[]> => invoke('parakeet_get_available_models');
  static loadModel = (modelName: string): Promise<void> => invoke('parakeet_load_model', { modelName });
  static getCurrentModel = (): Promise<string | null> => invoke('parakeet_get_current_model');
  static isModelLoaded = (): Promise<boolean> => invoke('parakeet_is_model_loaded');
  static transcribeAudio = (audioData: number[]): Promise<string> => invoke('parakeet_transcribe_audio', { audioData });
  static getModelsDirectory = (): Promise<string> => invoke('parakeet_get_models_directory');
  static downloadModel = (modelName: string): Promise<void> => invoke('parakeet_download_model', { modelName });
  static cancelDownload = (modelName: string): Promise<CancelDownloadOutcome> => invoke('parakeet_cancel_download', { modelName });
  static deleteCorruptedModel = (modelName: string): Promise<string> => invoke('parakeet_delete_corrupted_model', { modelName });
  static hasAvailableModels = (): Promise<boolean> => invoke('parakeet_has_available_models');
  static validateModelReady = (): Promise<string> => invoke('parakeet_validate_model_ready');
  static openModelsFolder = (): Promise<void> => invoke('open_parakeet_models_folder');
}
