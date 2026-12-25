import { invoke } from '@tauri-apps/api/core';
import { emit } from '@tauri-apps/api/event';
import { TranscriptModelProps } from '@/components/TranscriptSettings';
import type { DiarizationSettings } from '@/types/diarization';

export interface ModelConfig {
  provider: 'ollama' | 'groq' | 'claude' | 'openrouter' | 'openai' | 'builtin-ai' | 'custom-openai';
  model: string;
  whisperModel: string;
  /**
   * @deprecated Use providerApiKeys from ConfigContext instead.
   * This field may contain stale data when provider changes without saving.
   */
  apiKey?: string | null;
  ollamaEndpoint?: string | null;
  // Custom OpenAI fields (only populated when provider is 'custom-openai')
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
  async getTranscriptConfig(): Promise<TranscriptModelProps | null> {
    return invoke<TranscriptModelProps | null>('api_get_transcript_config');
  }

  async getModelConfig(): Promise<ModelConfig> {
    return invoke<ModelConfig>('api_get_model_config');
  }

  async saveModelConfig(config: ModelConfig): Promise<void> {
    await invoke('api_save_model_config', {
      provider: config.provider,
      model: config.model,
      whisperModel: config.whisperModel,
      apiKey: config.apiKey ?? null,
      ollamaEndpoint: config.ollamaEndpoint ?? null,
    });
    await emit('model-config-updated', config);
  }

  async getRecordingPreferences(): Promise<RecordingPreferences> {
    return invoke<RecordingPreferences>('get_recording_preferences');
  }

  async getDiarizationSettings(): Promise<DiarizationSettings> {
    return invoke<DiarizationSettings>('get_diarization_settings');
  }

  async saveDiarizationSettings(settings: DiarizationSettings): Promise<void> {
    return invoke<void>('save_diarization_settings', { settings });
  }

  async getCustomOpenAIConfig(): Promise<CustomOpenAIConfig | null> {
    return invoke<CustomOpenAIConfig | null>('api_get_custom_openai_config');
  }
}

export const configService = new ConfigService();
