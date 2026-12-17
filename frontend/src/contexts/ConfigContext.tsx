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
  // Ollama models
  models: OllamaModel[];
  modelOptions: Record<ModelConfig['provider'], string[]>;
  error: string;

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
  isAutoSummary: boolean;
  toggleIsAutoSummary: (checked: boolean) => void;
  providerApiKeys: { claude: string | null; groq: string | null; openai: string | null; openrouter: string | null };
  updateProviderApiKey: (provider: string, apiKey: string | null) => void;
  getProviderApiKeyChange: (provider: string) => { version: number; value: string | null };
  notificationSettings: NotificationSettings | null;
  storageLocations: StorageLocations | null;
  isLoadingPreferences: boolean;
  loadPreferences: () => Promise<void>;
  updateNotificationSettings: (settings: NotificationSettings) => Promise<void>;
}

const ConfigContext = createContext<ConfigContextType | undefined>(undefined);

const readStoredBool = (key: string, fallback: boolean) => {
  if (typeof window === 'undefined') return fallback;
  const saved = localStorage.getItem(key);
  return saved !== null ? saved === 'true' : fallback;
};

const cacheProviderModel = (provider: string, model: string) => {
  if (!model) return;
  const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
  map[provider] = model;
  localStorage.setItem('providerModelMap', JSON.stringify(map));
};

export function ConfigProvider({ children }: { children: ReactNode }) {
  const [modelConfig, setModelConfig] = useState<ModelConfig>({
    provider: 'ollama', model: 'llama3.2:latest', whisperModel: 'large-v3', ollamaEndpoint: null,
  });
  const [isModelConfigLoading, setIsModelConfigLoading] = useState(true);
  const [isModelSettingsBusy, setIsModelSettingsBusy] = useState(false);
  const modelSettingsBusyRef = useRef(false);

  const [transcriptModelConfig, setTranscriptModelConfig] = useState<TranscriptModelProps>({
    provider: '', model: '', apiKey: null,
  });
  const [providerApiKeys, setProviderApiKeys] = useState<{
    claude: string | null; groq: string | null; openai: string | null; openrouter: string | null;
  }>({ claude: null, groq: null, openai: null, openrouter: null });
  const providerApiKeyChangesRef = useRef<Record<string, { version: number; value: string | null }>>({});

  // Ollama models list and error state
  const [models, setModels] = useState<OllamaModel[]>([]);
  const [error, setError] = useState<string>('');

  const [selectedDevices, setSelectedDevices] = useState<SelectedDevices>({ micDevice: null, systemDevice: null });
  const [selectedLanguage, setSelectedLanguage] = useState(() =>
    (typeof window !== 'undefined' ? localStorage.getItem('primaryLanguage') : null) || 'auto'
  );
  const [showConfidenceIndicator, setShowConfidenceIndicator] = useState(() => readStoredBool('showConfidenceIndicator', true));
  const [isAutoSummary, setisAutoSummary] = useState(() => readStoredBool('isAutoSummary', false));
  const [betaFeatures, setBetaFeatures] = useState<BetaFeatures>(loadBetaFeatures);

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

  // Load Ollama models (uses saved endpoint, re-runs when endpoint changes after config load)
  useEffect(() => {
    if (isModelConfigLoading || modelConfig.provider !== 'ollama') return;
    let active = true;
    const loadModels = async () => {
      try {
        const endpoint = modelConfig.ollamaEndpoint || null;
        const modelList = await invoke<OllamaModel[]>('get_ollama_models', { endpoint });
        if (!active) return;
        setModels(modelList);
        setError('');
      } catch (err) {
        if (!active) return;
        setError(err instanceof Error ? err.message : 'Failed to load Ollama models');
        console.error('Error loading models:', err);
      }
    };
    loadModels();
    return () => { active = false; };
  }, [isModelConfigLoading, modelConfig.provider, modelConfig.ollamaEndpoint]);

  useEffect(() => {
    if (selectedLanguage) {
      invoke('set_language_preference', { language: selectedLanguage }).catch(err =>
        console.error('Failed to sync language preference to Rust on startup:', err)
      );
    }

    configService.getTranscriptConfig()
      .then(cfg => {
        if (cfg) setTranscriptModelConfig({ provider: cfg.provider || '', model: cfg.model || '', apiKey: cfg.apiKey || null });
      })
      .catch(err => toast.error('Could not load transcription settings', { description: String(err) }));

    (async () => {
      try {
        const data = await configService.getModelConfig();
        if (data?.provider) {
          if (data.provider === 'custom-openai') {
            const custom = await configService.getCustomOpenAIConfig().catch(err => {
              console.error('[ConfigContext] Failed to fetch custom OpenAI config:', err);
              return null;
            });
            if (custom) {
              const resolvedModel = custom.model || data.model || '';
              setModelConfig(prev => ({
                ...prev, provider: data.provider, model: resolvedModel || prev.model,
                whisperModel: data.whisperModel || prev.whisperModel,
                customOpenAIEndpoint: custom.endpoint, customOpenAIModel: custom.model,
                customOpenAIApiKey: custom.apiKey, maxTokens: custom.maxTokens,
                temperature: custom.temperature, topP: custom.topP,
              }));
              cacheProviderModel(data.provider, resolvedModel);
              return;
            }
          }
          setModelConfig(prev => ({
            ...prev, provider: data.provider, model: data.model || prev.model,
            whisperModel: data.whisperModel || prev.whisperModel, ollamaEndpoint: data.ollamaEndpoint,
          }));
          cacheProviderModel(data.provider, data.model);
        }
      } catch (err) {
        console.error('Failed to fetch saved model config in ConfigContext:', err);
      } finally {
        setIsModelConfigLoading(false);
      }
    })();

    (async () => {
      const providers = ['claude', 'groq', 'openai', 'openrouter'] as const;
      const changes = { ...providerApiKeyChangesRef.current };
      const keys = await Promise.all(providers.map(p => invoke<string>('api_get_api_key', { provider: p }).catch(() => null)));
      setProviderApiKeys(prev => {
        const next = { ...prev };
        providers.forEach((p, i) => {
          // Do not restore a key changed while this startup request was pending.
          if (changes[p] === providerApiKeyChangesRef.current[p]) next[p] = keys[i] || null;
        });
        return next;
      });
    })();

    configService.getRecordingPreferences()
      .then(prefs => {
        if (prefs && (prefs.preferred_mic_device || prefs.preferred_system_device)) {
          setSelectedDevices({ micDevice: prefs.preferred_mic_device, systemDevice: prefs.preferred_system_device });
        }
      })
      .catch(err => toast.error('Could not load saved recording devices', { description: String(err) }));

    setIsLoadingDiarizationSettings(true);
    configService.getDiarizationSettings()
      .then(settings => { savedDiarizationSettingsRef.current = settings; setDiarizationSettings(settings); })
      .catch(err => {
        console.error('[ConfigContext] Failed to load diarization settings:', err);
        savedDiarizationSettingsRef.current = DEFAULT_DIARIZATION_SETTINGS; setDiarizationSettings(DEFAULT_DIARIZATION_SETTINGS);
      })
      .finally(() => setIsLoadingDiarizationSettings(false));
  }, []);

  const updateProviderApiKey = useCallback((provider: string, apiKey: string | null) => {
    providerApiKeyChangesRef.current[provider] = {
      version: (providerApiKeyChangesRef.current[provider]?.version ?? 0) + 1, value: apiKey,
    };
    setProviderApiKeys(prev => ({ ...prev, [provider]: apiKey }));
  }, []);

  useTauriEvent<ModelConfig>('model-config-updated', ({ payload }) => {
    setModelConfig(payload);
    if (payload.apiKey && payload.provider !== 'custom-openai') updateProviderApiKey(payload.provider, payload.apiKey);
  });

  const toggleConfidenceIndicator = useCallback((checked: boolean) => {
    setShowConfidenceIndicator(checked);
    if (typeof window !== 'undefined') localStorage.setItem('showConfidenceIndicator', checked.toString());
    window.dispatchEvent(new CustomEvent('confidenceIndicatorChanged', { detail: checked }));
  }, []);

  const toggleIsAutoSummary = useCallback((checked: boolean) => {
    setisAutoSummary(checked);
    if (typeof window !== 'undefined') localStorage.setItem('isAutoSummary', checked.toString());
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
    } catch (err) {
      // An older failure must not replace a newer edit that is still pending.
      if (version === diarizationSaveVersionRef.current) setDiarizationSettings(savedDiarizationSettingsRef.current);
      throw err;
    }
  }, []);

  const getProviderApiKeyChange = useCallback(
    (provider: string) => providerApiKeyChangesRef.current[provider] ?? { version: 0, value: null },
    []
  );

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
    if (preferencesLoadedRef.current || isLoadingRef.current) return;
    isLoadingRef.current = true;
    setIsLoadingPreferences(true);
    try {
      const [, dbDir, modelsDir, recordingsDir] = await Promise.all([
        invoke<NotificationSettings>('get_notification_settings')
          .catch(err => {
            console.error('[ConfigContext] Failed to load notification settings:', err);
            return null;
          })
          .then(setNotificationSettings),
        invoke<string>('get_database_directory'),
        invoke<string>('whisper_get_models_directory'),
        invoke<string>('get_default_recordings_folder_path'),
      ]);
      setStorageLocations({ database: dbDir, models: modelsDir, recordings: recordingsDir });
      preferencesLoadedRef.current = true;
    } catch (err) {
      console.error('[ConfigContext] Failed to load preferences:', err);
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
    if (typeof window !== 'undefined') localStorage.setItem('primaryLanguage', lang);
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
    if (transcriptModelConfig.provider === 'funasr' && !FUNASR_SUPPORTED_LANGUAGES.has(selectedLanguage)) {
      handleSetSelectedLanguage('auto');
      toast.info('Transcription language set to Auto Detect', {
        description: 'FUN-ASR Nano supports auto-detect, English, Chinese and Japanese.',
      });
    }
  }, [transcriptModelConfig.provider, selectedLanguage, handleSetSelectedLanguage]);

  // Calculate model options based on available models (memoized so context value stays stable)
  const modelOptions: Record<ModelConfig['provider'], string[]> = useMemo(() => ({
    ollama: models.map(model => model.name),
    claude: ['claude-3-5-sonnet-latest'],
    groq: ['llama-3.3-70b-versatile'],
    openrouter: [],
    openai: ['gpt-4', 'gpt-4-turbo', 'gpt-3.5-turbo'],
    'builtin-ai': [],
    'custom-openai': [],
  }), [models]);

  const value: ConfigContextType = useMemo(() => ({
    models, modelOptions, error, modelConfig, setModelConfig, isModelConfigLoading, isModelSettingsBusy, runModelSettingsOperation,
    isAutoSummary, toggleIsAutoSummary, providerApiKeys, updateProviderApiKey, getProviderApiKeyChange,
    transcriptModelConfig, setTranscriptModelConfig, selectedDevices, setSelectedDevices,
    selectedLanguage, setSelectedLanguage: handleSetSelectedLanguage,
    showConfidenceIndicator, toggleConfidenceIndicator, betaFeatures, toggleBetaFeature,
    diarizationSettings, isLoadingDiarizationSettings, updateDiarizationSettings,
    notificationSettings, storageLocations,
    isLoadingPreferences, loadPreferences, updateNotificationSettings,
  }), [
    models, modelOptions, error, modelConfig, isModelConfigLoading, isModelSettingsBusy, runModelSettingsOperation,
    isAutoSummary, toggleIsAutoSummary, providerApiKeys, updateProviderApiKey, getProviderApiKeyChange,
    transcriptModelConfig, selectedDevices, selectedLanguage, handleSetSelectedLanguage,
    showConfidenceIndicator, toggleConfidenceIndicator, betaFeatures, toggleBetaFeature,
    diarizationSettings, isLoadingDiarizationSettings, updateDiarizationSettings,
    notificationSettings, storageLocations,
    isLoadingPreferences, loadPreferences, updateNotificationSettings,
  ]);

  return <ConfigContext.Provider value={value}>{children}</ConfigContext.Provider>;
}

export function useConfig() {
  const context = useContext(ConfigContext);
  if (context === undefined) throw new Error('useConfig must be used within a ConfigProvider');
  return context;
}
