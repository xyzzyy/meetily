'use client';

import React, { createContext, useContext, useState, useEffect, useCallback, useMemo, ReactNode, useRef } from 'react';
import { TranscriptModelProps } from '@/components/TranscriptSettings';
import { SelectedDevices } from '@/components/DeviceSelection';
import { configService, ModelConfig } from '@/services/configService';
import { invoke } from '@tauri-apps/api/core';
import { NEMOTRON_SUPPORTED_LANGUAGES, COHERE_SUPPORTED_LANGUAGES, FUNASR_SUPPORTED_LANGUAGES } from '@/lib/funasr';
import { toast } from 'sonner';
import { BetaFeatures, BetaFeatureKey, loadBetaFeatures, saveBetaFeatures } from '@/types/betaFeatures';
import { DEFAULT_DIARIZATION_SETTINGS, type DiarizationSettings } from '@/types/diarization';
import { useTauriEvent } from '@/hooks/useTauriEvent';

export interface OllamaModel {
  name: string;
  id: string;
  size: string;
  modified: string;
}

export interface StorageLocations {
  database: string;
  models: string;
  recordings: string;
}

export interface NotificationSettings {
  recording_notifications: boolean;
  time_based_reminders: boolean;
  meeting_reminders: boolean;
  respect_do_not_disturb: boolean;
  notification_sound: boolean;
  system_permission_granted: boolean;
  consent_given: boolean;
  manual_dnd_mode: boolean;
  notification_preferences: {
    show_recording_started: boolean;
    show_recording_stopped: boolean;
    show_recording_paused: boolean;
    show_recording_resumed: boolean;
    show_transcription_complete: boolean;
    show_meeting_reminders: boolean;
    show_system_errors: boolean;
    meeting_reminder_minutes: number[];
  };
}

interface ConfigContextType {
  modelConfig: ModelConfig;
  setModelConfig: (config: ModelConfig | ((prev: ModelConfig) => ModelConfig)) => void;
  isModelConfigLoading: boolean;
  isModelSettingsBusy: boolean;
  runModelSettingsOperation: (operation: () => Promise<void>) => Promise<boolean>;

  transcriptModelConfig: TranscriptModelProps;
  setTranscriptModelConfig: (config: TranscriptModelProps | ((prev: TranscriptModelProps) => TranscriptModelProps)) => void;

  selectedDevices: SelectedDevices;
  setSelectedDevices: (devices: SelectedDevices) => void;

  selectedLanguage: string;
  setSelectedLanguage: (lang: string) => void;

  showConfidenceIndicator: boolean;
  toggleConfidenceIndicator: (checked: boolean) => void;

  betaFeatures: BetaFeatures;
  toggleBetaFeature: (featureKey: BetaFeatureKey, enabled: boolean) => void;

  diarizationSettings: DiarizationSettings;
  isLoadingDiarizationSettings: boolean;
  updateDiarizationSettings: (settings: DiarizationSettings) => Promise<void>;

  /** @deprecated Unused; kept until SettingsModal drops the dead modelSettings block. */
  models: OllamaModel[];
  /** @deprecated Unused; kept until SettingsModal drops the dead modelSettings block. */
  modelOptions: Record<ModelConfig['provider'], string[]>;
  /** @deprecated Unused; kept until SettingsModal drops the dead modelSettings block. */
  error: string;

  isAutoSummary: boolean;
  toggleIsAutoSummary: (checked: boolean) => void;

  providerApiKeys: {
    claude: string | null;
    groq: string | null;
    openai: string | null;
    openrouter: string | null;
  };
  updateProviderApiKey: (provider: string, apiKey: string | null) => void;
  getProviderApiKeyChange: (provider: string) => { version: number; value: string | null };

  // Preference settings (lazy loaded)
  notificationSettings: NotificationSettings | null;
  storageLocations: StorageLocations | null;
  isLoadingPreferences: boolean;
  loadPreferences: () => Promise<void>;
  updateNotificationSettings: (settings: NotificationSettings) => Promise<void>;
}

const EMPTY_MODELS: OllamaModel[] = [];
const STATIC_MODEL_OPTIONS: Record<ModelConfig['provider'], string[]> = {
  ollama: [],
  claude: ['claude-3-5-sonnet-latest'],
  groq: ['llama-3.3-70b-versatile'],
  openrouter: [],
  openai: ['gpt-4', 'gpt-4-turbo', 'gpt-3.5-turbo'],
  'builtin-ai': [],
  'custom-openai': [],
};

const ConfigContext = createContext<ConfigContextType | undefined>(undefined);

export function ConfigProvider({ children }: { children: ReactNode }) {
  const [modelConfig, setModelConfig] = useState<ModelConfig>({
    provider: 'ollama',
    model: 'llama3.2:latest',
    whisperModel: 'large-v3',
    ollamaEndpoint: null
  });
  const [isModelConfigLoading, setIsModelConfigLoading] = useState(true);
  const [isModelSettingsBusy, setIsModelSettingsBusy] = useState(false);
  const modelSettingsBusyRef = useRef(false);

  const [transcriptModelConfig, setTranscriptModelConfig] = useState<TranscriptModelProps>({
    provider: '',
    model: '',
    apiKey: null
  });

  // Note: Gemini omitted for now - add when UI support is added
  const [providerApiKeys, setProviderApiKeys] = useState<ConfigContextType['providerApiKeys']>({
    claude: null,
    groq: null,
    openai: null,
    openrouter: null,
  });
  const providerApiKeyChangesRef = useRef<Record<string, { version: number; value: string | null }>>({});

  const [selectedDevices, setSelectedDevices] = useState<SelectedDevices>({
    micDevice: null,
    systemDevice: null
  });

  const [selectedLanguage, setSelectedLanguage] = useState<string>(() => {
    if (typeof window !== 'undefined') {
      const saved = localStorage.getItem('primaryLanguage');
      return saved || 'auto';
    }
    return 'auto';
  });

  const [showConfidenceIndicator, setShowConfidenceIndicator] = useState<boolean>(() => {
    if (typeof window !== 'undefined') {
      const saved = localStorage.getItem('showConfidenceIndicator');
      return saved !== null ? saved === 'true' : true;
    }
    return true;
  });

  const [isAutoSummary, setisAutoSummary] = useState<boolean>(() => {
    if (typeof window !== 'undefined') {
      const saved = localStorage.getItem('isAutoSummary');
      return saved !== null ? saved === 'true' : false
    }
    return false;
  });

  const [betaFeatures, setBetaFeatures] = useState<BetaFeatures>(() => {
    return loadBetaFeatures();
  });

  const [diarizationSettings, setDiarizationSettings] = useState<DiarizationSettings>(DEFAULT_DIARIZATION_SETTINGS);
  const savedDiarizationSettingsRef = useRef<DiarizationSettings>(DEFAULT_DIARIZATION_SETTINGS);
  const diarizationSaveQueueRef = useRef<Promise<void>>(Promise.resolve());
  const diarizationSaveVersionRef = useRef(0);
  const [isLoadingDiarizationSettings, setIsLoadingDiarizationSettings] = useState(false);

  const [notificationSettings, setNotificationSettings] = useState<NotificationSettings | null>(null);
  const [storageLocations, setStorageLocations] = useState<StorageLocations | null>(null);
  const [isLoadingPreferences, setIsLoadingPreferences] = useState(false);
  const preferencesLoadedRef = useRef(false);
  const isLoadingRef = useRef(false);

  useEffect(() => {
    const loadTranscriptConfig = async () => {
      try {
        const config = await configService.getTranscriptConfig();
        if (config) {
          setTranscriptModelConfig({
            provider: config.provider || '',
            model: config.model || '',
            apiKey: config.apiKey || null
          });
        }
      } catch (error) {
        console.error('[ConfigContext] Failed to load transcript config:', error);
        toast.error('Could not load transcription settings', { description: String(error) });
      }
    };
    loadTranscriptConfig();
  }, []);

  // Sync language preference to Rust on mount (fixes startup desync bug)
  useEffect(() => {
    if (selectedLanguage) {
      invoke('set_language_preference', { language: selectedLanguage })
        .catch(err => {
          console.error('[ConfigContext] Failed to sync language preference to Rust on startup:', err);
        });
    }
  }, []); 

  useEffect(() => {
    const fetchModelConfig = async () => {
      try {
        const data = await configService.getModelConfig();
        if (data && data.provider) {
          let customConfig = null;
          if (data.provider === 'custom-openai') {
            try {
              customConfig = await configService.getCustomOpenAIConfig();
            } catch (err) {
              console.error('[ConfigContext] Failed to fetch custom OpenAI config:', err);
            }
          }

          const resolvedModel = customConfig?.model || data.model || '';
          setModelConfig(prev => ({
            ...prev,
            provider: data.provider,
            model: resolvedModel || prev.model,
            whisperModel: data.whisperModel || prev.whisperModel,
            ...(customConfig
              ? {
                customOpenAIEndpoint: customConfig.endpoint,
                customOpenAIModel: customConfig.model,
                customOpenAIApiKey: customConfig.apiKey,
                maxTokens: customConfig.maxTokens,
                temperature: customConfig.temperature,
                topP: customConfig.topP,
              }
              : { ollamaEndpoint: data.ollamaEndpoint }),
          }));

          // Seed per-provider model cache from DB
          if (resolvedModel) {
            const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
            map[data.provider] = resolvedModel;
            localStorage.setItem('providerModelMap', JSON.stringify(map));
          }
        }
      } catch (error) {
        console.error('Failed to fetch saved model config in ConfigContext:', error);
      } finally {
        setIsModelConfigLoading(false);
      }
    };
    fetchModelConfig();
  }, []);

  useEffect(() => {
    const loadAllApiKeys = async () => {
      try {
        const providers = ['claude', 'groq', 'openai', 'openrouter'] as const;
        const changes = { ...providerApiKeyChangesRef.current };
        const keys = await Promise.all(
          providers.map(p =>
            invoke<string>('api_get_api_key', { provider: p })
              .catch(() => null) // Gracefully handle missing keys
          )
        );

        setProviderApiKeys(previous => {
          const next = { ...previous };
          providers.forEach((provider, index) => {
            // Do not restore a key changed while this startup request was pending.
            if (changes[provider] === providerApiKeyChangesRef.current[provider]) {
              next[provider] = keys[index] || null;
            }
          });
          return next;
        });
      } catch (error) {
        console.error('[ConfigContext] Failed to load provider API keys:', error);
      }
    };

    loadAllApiKeys();
  }, []);

  useEffect(() => {
    const loadDevicePreferences = async () => {
      try {
        const prefs = await configService.getRecordingPreferences();
        if (prefs && (prefs.preferred_mic_device || prefs.preferred_system_device)) {
          setSelectedDevices({
            micDevice: prefs.preferred_mic_device,
            systemDevice: prefs.preferred_system_device
          });
        }
      } catch (error) {
        console.error('Failed to load device preferences:', error);
        toast.error('Could not load saved recording devices', { description: String(error) });
      }
    };
    loadDevicePreferences();
  }, []);

  useEffect(() => {
    const loadDiarizationSettings = async () => {
      setIsLoadingDiarizationSettings(true);
      try {
        const settings = await configService.getDiarizationSettings();
        savedDiarizationSettingsRef.current = settings;
        setDiarizationSettings(settings);
      } catch (error) {
        console.error('[ConfigContext] Failed to load diarization settings:', error);
        savedDiarizationSettingsRef.current = DEFAULT_DIARIZATION_SETTINGS;
        setDiarizationSettings(DEFAULT_DIARIZATION_SETTINGS);
      } finally {
        setIsLoadingDiarizationSettings(false);
      }
    };

    loadDiarizationSettings();
  }, []);

  const toggleConfidenceIndicator = useCallback((checked: boolean) => {
    setShowConfidenceIndicator(checked);
    localStorage.setItem('showConfidenceIndicator', checked.toString());
  }, []);

  const toggleIsAutoSummary = useCallback((checked: boolean) => {
    setisAutoSummary(checked);
    localStorage.setItem('isAutoSummary', checked.toString());
  }, []);

  const toggleBetaFeature = useCallback((featureKey: BetaFeatureKey, enabled: boolean) => {
    setBetaFeatures(prev => {
      const updated = { ...prev, [featureKey]: enabled };
      saveBetaFeatures(updated);
      return updated;
    });
  }, []);

  const updateDiarizationSettings = useCallback(async (settings: DiarizationSettings) => {
    const version = ++diarizationSaveVersionRef.current;
    setDiarizationSettings(settings);
    // Save in order so an older request cannot overwrite a newer setting.
    const save = diarizationSaveQueueRef.current.then(async () => {
      await configService.saveDiarizationSettings(settings);
      savedDiarizationSettingsRef.current = settings;
    });
    diarizationSaveQueueRef.current = save.catch(() => {});
    try {
      await save;
    } catch (error) {
      // An older failure must not replace a newer edit that is still pending.
      if (version === diarizationSaveVersionRef.current) {
        setDiarizationSettings(savedDiarizationSettingsRef.current);
      }
      throw error;
    }
  }, []);

  const updateProviderApiKey = useCallback((provider: string, apiKey: string | null) => {
    providerApiKeyChangesRef.current[provider] = {
      version: (providerApiKeyChangesRef.current[provider]?.version ?? 0) + 1, value: apiKey,
    };
    setProviderApiKeys(prev => ({ ...prev, [provider]: apiKey }));
  }, []);

  useTauriEvent<ModelConfig>('model-config-updated', (event) => {
    setModelConfig(event.payload);
    if (event.payload.apiKey && event.payload.provider !== 'custom-openai') {
      updateProviderApiKey(event.payload.provider, event.payload.apiKey);
    }
  });

  const getProviderApiKeyChange = useCallback((provider: string) =>
    providerApiKeyChangesRef.current[provider] ?? { version: 0, value: null }, []);

  // Settings can be open in more than one place. Do not let a save started
  // in one view restore a key removed from another view.
  const runModelSettingsOperation = useCallback(async (operation: () => Promise<void>) => {
    if (modelSettingsBusyRef.current) return false;
    modelSettingsBusyRef.current = true;
    setIsModelSettingsBusy(true);
    try {
      await operation();
      return true;
    } finally {
      modelSettingsBusyRef.current = false;
      setIsModelSettingsBusy(false);
    }
  }, []);

  const loadPreferences = useCallback(async () => {
    if (preferencesLoadedRef.current || isLoadingRef.current) {
      return;
    }

    isLoadingRef.current = true;
    setIsLoadingPreferences(true);
    try {
      let settings: NotificationSettings | null = null;
      try {
        settings = await invoke<NotificationSettings>('get_notification_settings');
        setNotificationSettings(settings);
      } catch (notifError) {
        console.error('[ConfigContext] Failed to load notification settings:', notifError);
        setNotificationSettings(null);
      }

      const [dbDir, modelsDir, recordingsDir] = await Promise.all([
        invoke<string>('get_database_directory'),
        invoke<string>('whisper_get_models_directory'),
        invoke<string>('get_default_recordings_folder_path')
      ]);

      setStorageLocations({
        database: dbDir,
        models: modelsDir,
        recordings: recordingsDir
      });

      preferencesLoadedRef.current = true;
    } catch (error) {
      console.error('[ConfigContext] Failed to load preferences:', error);
    } finally {
      isLoadingRef.current = false;
      setIsLoadingPreferences(false);
    }
  }, []);

  const updateNotificationSettings = useCallback(async (settings: NotificationSettings) => {
    await invoke('set_notification_settings', { settings });
    setNotificationSettings(settings);
  }, []);

  const handleSetSelectedLanguage = useCallback((lang: string) => {
    setSelectedLanguage(lang);
    localStorage.setItem('primaryLanguage', lang);
    // Sync with Rust in-memory state for live recording
    invoke('set_language_preference', { language: lang }).catch(err =>
      console.error('Failed to sync language preference to Rust:', err)
    );
  }, []);

  // FUN-ASR rejects other languages, and recording would refuse to start, so
  // fall back to auto-detect when it is selected with an unsupported language.
  useEffect(() => {
    if (transcriptModelConfig.provider === 'nemotron' && !NEMOTRON_SUPPORTED_LANGUAGES.has(selectedLanguage)) {
      handleSetSelectedLanguage('auto');
    }
    if (transcriptModelConfig.provider === 'cohere' && !COHERE_SUPPORTED_LANGUAGES.has(selectedLanguage)) {
      handleSetSelectedLanguage('auto');
    }
    if (
      transcriptModelConfig.provider === 'funasr'
      && !FUNASR_SUPPORTED_LANGUAGES.has(selectedLanguage)
    ) {
      handleSetSelectedLanguage('auto');
      toast.info('Transcription language set to Auto Detect', {
        description: 'FUN-ASR Nano supports auto-detect, English, Chinese and Japanese.',
      });
    }
  }, [transcriptModelConfig.provider, selectedLanguage, handleSetSelectedLanguage]);

  const value: ConfigContextType = useMemo(() => ({
    modelConfig,
    setModelConfig,
    isModelConfigLoading,
    isModelSettingsBusy,
    runModelSettingsOperation,
    isAutoSummary,
    toggleIsAutoSummary,
    providerApiKeys,
    updateProviderApiKey,
    getProviderApiKeyChange,
    transcriptModelConfig,
    setTranscriptModelConfig,
    selectedDevices,
    setSelectedDevices,
    selectedLanguage,
    setSelectedLanguage: handleSetSelectedLanguage,
    showConfidenceIndicator,
    toggleConfidenceIndicator,
    betaFeatures,
    toggleBetaFeature,
    diarizationSettings,
    isLoadingDiarizationSettings,
    updateDiarizationSettings,
    models: EMPTY_MODELS,
    modelOptions: STATIC_MODEL_OPTIONS,
    error: '',
    notificationSettings,
    storageLocations,
    isLoadingPreferences,
    loadPreferences,
    updateNotificationSettings,
  }), [
    modelConfig,
    isModelConfigLoading,
    isModelSettingsBusy,
    runModelSettingsOperation,
    isAutoSummary,
    toggleIsAutoSummary,
    providerApiKeys,
    updateProviderApiKey,
    getProviderApiKeyChange,
    transcriptModelConfig,
    selectedDevices,
    selectedLanguage,
    handleSetSelectedLanguage,
    showConfidenceIndicator,
    toggleConfidenceIndicator,
    betaFeatures,
    toggleBetaFeature,
    diarizationSettings,
    isLoadingDiarizationSettings,
    updateDiarizationSettings,
    notificationSettings,
    storageLocations,
    isLoadingPreferences,
    loadPreferences,
    updateNotificationSettings,
  ]);

  return (
    <ConfigContext.Provider value={value}>
      {children}
    </ConfigContext.Provider>
  );
}

export function useConfig() {
  const context = useContext(ConfigContext);
  if (context === undefined) {
    throw new Error('useConfig must be used within a ConfigProvider');
  }
  return context;
}
