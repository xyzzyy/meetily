import { invoke } from '@tauri-apps/api/core';
import { TranscriptModelProps } from '@/components/TranscriptSettings';
import type { DiarizationSettings } from '@/types/diarization';

export interface ModelConfig {
  provider: 'ollama' | 'groq' | 'claude' | 'openrouter' | 'openai' | 'builtin-ai' | 'custom-openai';
  model: string;
  whisperModel: string;
  apiKey?: string | null;
  ollamaEndpoint?: string | null;
  customOpenAIEndpoint?: string | null;
  customOpenAIModel?: string | null;
  customOpenAIApiKey?: string | null;
  maxTokens?: number | null;
  temperature?: number | null;
  topP?: number | null;
}

export interface CustomOpenAIConfig {
  endpoint: string;
  apiKey: string | null;
  model: string;
  maxTokens: number | null;
  temperature: number | null;
  topP: number | null;
}

export interface RecordingPreferences {
  device_selection_version: [number, number];
  preferred_mic_device: string | null;
  preferred_system_device: string | null;
}

export class ConfigService {
  getTranscriptConfig = () => invoke<TranscriptModelProps | null>('api_get_transcript_config');
  getModelConfig = () => invoke<ModelConfig>('api_get_model_config');
  getRecordingPreferences = () => invoke<RecordingPreferences>('get_recording_preferences');
  getDiarizationSettings = () => invoke<DiarizationSettings>('get_diarization_settings');
  saveDiarizationSettings = (settings: DiarizationSettings) => invoke<void>('save_diarization_settings', { settings });
  getCustomOpenAIConfig = () => invoke<CustomOpenAIConfig | null>('api_get_custom_openai_config');
  saveCustomOpenAIConfig = (config: CustomOpenAIConfig) =>
    invoke<{ status: string; message: string }>('api_save_custom_openai_config', { ...config });
  testCustomOpenAIConnection = (endpoint: string, apiKey: string | null, model: string) =>
    invoke<{ status: string; message: string; http_status?: number }>('api_test_custom_openai_connection', { endpoint, apiKey, model });
}

export const configService = new ConfigService();
