import { useState, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { confirm } from '@tauri-apps/plugin-dialog';
import { Button } from '@/components/ui/button';
import { useOllamaDownload } from '@/contexts/OllamaDownloadContext';
import { BuiltInModelManager } from '@/components/BuiltInModelManager';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { useConfig } from '@/contexts/ConfigContext';
import type { ModelConfig } from '@/services/configService';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { ScrollArea } from '@/components/ui/scroll-area';
import { Lock, Unlock, Eye, EyeOff, RefreshCw, CheckCircle2, XCircle, ChevronDown, ChevronUp, Download, ExternalLink, Check, ChevronsUpDown } from 'lucide-react';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from '@/components/ui/command';
import { cn, isOllamaNotInstalledError } from '@/lib/utils';
import { toast } from 'sonner';

export type { ModelConfig };

interface OllamaModel {
  name: string;
  id: string;
  size: string;
  modified: string;
}

interface OpenRouterModel {
  id: string;
  name: string;
  context_length?: number;
  prompt_price?: string;
  completion_price?: string;
}

type CloudProvider = 'openai' | 'claude' | 'groq';

const CLOUD_MODEL_COMMANDS: Record<CloudProvider, string> = {
  openai: 'get_openai_models',
  claude: 'get_anthropic_models',
  groq: 'get_groq_models',
};

function isCloudProvider(provider: ModelConfig['provider']): provider is CloudProvider {
  return provider in CLOUD_MODEL_COMMANDS;
}

function getErrorMessage(err: unknown, fallback: string): string {
  if (typeof err === 'string' && err.trim()) return err;
  if (err instanceof Error && err.message) return err.message;
  return fallback;
}

const OPENAI_FALLBACK_MODELS = [
  'gpt-4o',
  'gpt-4o-mini',
  'o1',
  'o3',
  'o3-mini',
];

const CLAUDE_FALLBACK_MODELS = [
  'claude-sonnet-4-5-20250929',
  'claude-haiku-4-5-20251001',
  'claude-opus-4-5-20251101',
];

const GROQ_FALLBACK_MODELS = [
  'llama-3.3-70b-versatile',
];

interface ModelSettingsModalProps {
  modelConfig: ModelConfig;
  setModelConfig: (config: ModelConfig | ((prev: ModelConfig) => ModelConfig)) => void;
  onSave: (config: ModelConfig) => Promise<void> | void;
  skipInitialFetch?: boolean;
  layout?: 'inline' | 'dialog';
}

function OllamaDownloadProgress({ label, progress }: { label: string; progress: number }) {
  return (
    <>
      <div className="flex items-center justify-between mb-2">
        <span className="text-sm font-medium text-blue-600 dark:text-blue-400">{label}</span>
        <span className="text-sm font-semibold text-blue-600 dark:text-blue-400">
          {Math.round(progress)}%
        </span>
      </div>
      <div className="w-full h-2 bg-gray-200 dark:bg-ink-800 rounded-full overflow-hidden">
        <div
          className="h-full bg-gradient-to-r from-blue-500 to-blue-600 rounded-full transition-all duration-300"
          style={{ width: `${progress}%` }}
        />
      </div>
    </>
  );
}

async function openOllamaDownload() {
  try {
    await invoke('open_external_url', { url: 'https://ollama.com/download' });
  } catch (error) {
    console.error('Failed to open Ollama download page:', error);
    toast.error('Could not open this link. Please check your default browser and try again.');
  }
}

export function ModelSettingsModal({
  modelConfig: propsModelConfig,
  setModelConfig: propsSetModelConfig,
  onSave,
  layout = 'inline',
}: ModelSettingsModalProps) {
  const configContext = useConfig();
  const modelConfig = configContext?.modelConfig || propsModelConfig;
  const setModelConfig = configContext?.setModelConfig || propsSetModelConfig;
  const providerApiKeys = configContext?.providerApiKeys;
  const updateProviderApiKey = configContext?.updateProviderApiKey;

  // Keep provider/model edits local until the user saves so closing the dialog discards unsaved changes.
  const [draftProvider, setDraftProvider] = useState<ModelConfig['provider']>(modelConfig.provider);
  const [draftModel, setDraftModel] = useState<string>(modelConfig.model ?? '');
  const draftModelsRef = useRef<Partial<Record<ModelConfig['provider'], string>>>({});

  const [models, setModels] = useState<OllamaModel[]>([]);
  const [error, setError] = useState<string>('');
  // Tag the API key draft with its owning provider so switching providers never sends a stale key.
  const [apiKeyEntry, setApiKeyEntry] = useState<{
    provider: ModelConfig['provider'];
    value: string | null;
  }>({
    provider: modelConfig.provider,
    value: modelConfig.apiKey || null,
  });
  const apiKey = apiKeyEntry.provider === draftProvider
    ? apiKeyEntry.value
    : (providerApiKeys?.[draftProvider as keyof typeof providerApiKeys] ?? null);
  const setApiKey = (value: string | null) => {
    setApiKeyEntry({ provider: draftProvider, value });
  };

  const [showApiKey, setShowApiKey] = useState<boolean>(false);
  const [isApiKeyLocked, setIsApiKeyLocked] = useState<boolean>(!!apiKey?.trim());
  const [isRemovingApiKey, setIsRemovingApiKey] = useState(false);
  const [isSavingSettings, setIsSavingSettings] = useState(false);
  const [isLockButtonVibrating, setIsLockButtonVibrating] = useState<boolean>(false);
  const [openRouterModels, setOpenRouterModels] = useState<OpenRouterModel[]>([]);
  const [openRouterError, setOpenRouterError] = useState<string>('');
  const [isLoadingOpenRouter, setIsLoadingOpenRouter] = useState<boolean>(false);
  const [ollamaEndpoint, setOllamaEndpoint] = useState<string>(modelConfig.ollamaEndpoint || '');
  const [isLoadingOllama, setIsLoadingOllama] = useState<boolean>(false);
  const [lastFetchedEndpoint, setLastFetchedEndpoint] = useState<string>(modelConfig.ollamaEndpoint || '');
  const [endpointValidationState, setEndpointValidationState] = useState<'valid' | 'invalid' | 'none'>('none');
  const [searchQuery, setSearchQuery] = useState<string>('');
  const [isEndpointSectionCollapsed, setIsEndpointSectionCollapsed] = useState<boolean>(true);
  const [ollamaNotInstalled, setOllamaNotInstalled] = useState<boolean>(false);

  const [customOpenAIEndpoint, setCustomOpenAIEndpoint] = useState<string>(modelConfig.customOpenAIEndpoint || '');
  const [customOpenAIModel, setCustomOpenAIModel] = useState<string>(modelConfig.customOpenAIModel || '');
  const [customOpenAIApiKey, setCustomOpenAIApiKey] = useState<string>(modelConfig.customOpenAIApiKey || '');
  const [customMaxTokens, setCustomMaxTokens] = useState<string>(modelConfig.maxTokens?.toString() || '');
  const [customTemperature, setCustomTemperature] = useState<string>(modelConfig.temperature?.toString() || '');
  const [customTopP, setCustomTopP] = useState<string>(modelConfig.topP?.toString() || '');
  const [isCustomOpenAIAdvancedOpen, setIsCustomOpenAIAdvancedOpen] = useState<boolean>(false);
  const [isTestingConnection, setIsTestingConnection] = useState<boolean>(false);

  const [customModels, setCustomModels] = useState<string[]>([]);
  const [customModelsError, setCustomModelsError] = useState('');
  const [isLoadingCustomModels, setIsLoadingCustomModels] = useState(false);
  const customModelsRequest = useRef(0);

  // Invalidate results when the server or credentials change.
  useEffect(() => {
    customModelsRequest.current += 1;
    setCustomModels([]);
    setCustomModelsError('');
    setIsLoadingCustomModels(false);
  }, [customOpenAIEndpoint, customOpenAIApiKey, draftProvider]);

  const fetchCustomModels = async () => {
    const request = ++customModelsRequest.current;
    setIsLoadingCustomModels(true);
    setCustomModels([]);
    setCustomModelsError('');
    try {
      const models = await invoke<string[]>('get_custom_openai_models', {
        endpoint: customOpenAIEndpoint.trim(),
        apiKey: customOpenAIApiKey.trim() || null,
      });
      if (request !== customModelsRequest.current) return;
      setCustomModels(models);
      if (models.length === 0) setCustomModelsError('No models found. Load a model in your server, then fetch models again.');
    } catch (error) {
      if (request !== customModelsRequest.current) return;
      setCustomModelsError(`Cannot fetch models. Start your server and check the endpoint. ${String(error)}`);
    } finally {
      if (request === customModelsRequest.current) setIsLoadingCustomModels(false);
    }
  };

  const [modelComboboxOpen, setModelComboboxOpen] = useState<boolean>(false);

  const [cloudModels, setCloudModels] = useState<Record<CloudProvider, string[]>>({
    openai: [],
    claude: [],
    groq: [],
  });
  const [loadingCloudProvider, setLoadingCloudProvider] = useState<Record<CloudProvider, boolean>>({
    openai: false,
    claude: false,
    groq: false,
  });
  const cloudRequestId = useRef(0);

  const { isDownloading, getProgress, downloadingModels } = useOllamaDownload();
  const [builtinAiModels, setBuiltinAiModels] = useState<any[]>([]);
  const modelsCache = useRef<Map<string, OllamaModel[]>>(new Map());

  const validateOllamaEndpoint = (url: string): boolean => {
    if (!url.trim()) return true;
    try {
      const parsed = new URL(url);
      return parsed.protocol === 'http:' || parsed.protocol === 'https:';
    } catch {
      return false;
    }
  };

  useEffect(() => {
    const timer = setTimeout(() => {
      const trimmed = ollamaEndpoint.trim();

      if (!trimmed) {
        setEndpointValidationState('none');
      } else if (validateOllamaEndpoint(trimmed)) {
        setEndpointValidationState('valid');
      } else {
        setEndpointValidationState('invalid');
      }
    }, 500);

    return () => clearTimeout(timer);
  }, [ollamaEndpoint]);

  // Sync local draft when ConfigContext/parent modelConfig changes externally.
  useEffect(() => {
    setDraftProvider(modelConfig.provider);
    setDraftModel(modelConfig.model ?? '');
  }, [modelConfig.provider, modelConfig.model]);

  useEffect(() => {
    if (!apiKey?.trim()) {
      setIsApiKeyLocked(false);
    }
  }, [apiKey]);

  const modelOptions: Record<ModelConfig['provider'], string[]> = {
    ollama: models.map((model) => model.name),
    claude: cloudModels.claude.length > 0 ? cloudModels.claude : CLAUDE_FALLBACK_MODELS,
    groq: cloudModels.groq.length > 0 ? cloudModels.groq : GROQ_FALLBACK_MODELS,
    openai: cloudModels.openai.length > 0 ? cloudModels.openai : OPENAI_FALLBACK_MODELS,
    openrouter: openRouterModels.map((m) => m.id),
    'builtin-ai': builtinAiModels.map((m) => m.name),
    'custom-openai': customOpenAIModel ? [customOpenAIModel] : [],
  };

  const requiresApiKey =
    draftProvider === 'claude' ||
    draftProvider === 'groq' ||
    draftProvider === 'openai' ||
    draftProvider === 'openrouter';
  const storedApiKey = requiresApiKey
    ? providerApiKeys?.[draftProvider as keyof typeof providerApiKeys]
    : null;

  const ollamaEndpointChanged = draftProvider === 'ollama' &&
    ollamaEndpoint.trim() !== lastFetchedEndpoint.trim();

  const isCustomOpenAIInvalid = draftProvider === 'custom-openai' && (
    !customOpenAIEndpoint.trim() ||
    !customOpenAIModel.trim()
  );

  const isSettingsBusy = configContext.isModelSettingsBusy;
  const selectedModel = (draftProvider === 'custom-openai'
    ? customOpenAIModel
    : draftModel).trim();

  const isDoneDisabled =
    isSettingsBusy ||
    !selectedModel ||
    (requiresApiKey && (!apiKey || !apiKey.trim())) ||
    (draftProvider === 'ollama' && ollamaEndpointChanged) ||
    isCustomOpenAIInvalid;

  useEffect(() => {
    const endpoint = modelConfig.ollamaEndpoint || '';
    if (endpoint !== ollamaEndpoint) {
      setOllamaEndpoint(endpoint);
    }
  }, [modelConfig.ollamaEndpoint]);

  useEffect(() => {
    if (draftProvider === 'custom-openai') {
      setCustomOpenAIEndpoint(modelConfig.customOpenAIEndpoint || '');
      setCustomOpenAIModel(modelConfig.customOpenAIModel || '');
      setCustomOpenAIApiKey(modelConfig.customOpenAIApiKey || '');
      setCustomMaxTokens(modelConfig.maxTokens?.toString() || '');
      setCustomTemperature(modelConfig.temperature?.toString() || '');
      setCustomTopP(modelConfig.topP?.toString() || '');
    }
  }, [
    draftProvider,
    modelConfig.customOpenAIEndpoint,
    modelConfig.customOpenAIModel,
    modelConfig.customOpenAIApiKey,
    modelConfig.maxTokens,
    modelConfig.temperature,
    modelConfig.topP,
  ]);

  useEffect(() => {
    if (draftProvider !== 'ollama') {
      setModels([]);
      setError('');
      setOllamaNotInstalled(false);
    }
  }, [draftProvider]);

  useEffect(() => {
    if (draftProvider === 'ollama' &&
      ollamaEndpoint.trim() !== lastFetchedEndpoint.trim()) {
      const cachedModels = modelsCache.current.get(ollamaEndpoint.trim());

      if (cachedModels && cachedModels.length > 0) {
        setModels(cachedModels);
        setLastFetchedEndpoint(ollamaEndpoint.trim());
        setError('');
      } else {
        setModels([]);
        setError('');
      }
    }
  }, [ollamaEndpoint, lastFetchedEndpoint, draftProvider]);

  useEffect(() => {
    if (providerApiKeys && requiresApiKey) {
      const correctKey = providerApiKeys[draftProvider as keyof typeof providerApiKeys];
      setApiKeyEntry({ provider: draftProvider, value: correctKey || '' });
      setIsApiKeyLocked(!!correctKey?.trim());
    }
  }, [draftProvider, modelConfig.provider, providerApiKeys, requiresApiKey]);

  const fetchOllamaModels = async (silent = false) => {
    const trimmedEndpoint = ollamaEndpoint.trim();

    if (trimmedEndpoint && !validateOllamaEndpoint(trimmedEndpoint)) {
      const errorMsg = 'Invalid Ollama endpoint URL. Must start with http:// or https://';
      setError(errorMsg);
      if (!silent) {
        toast.error(errorMsg);
      }
      return;
    }

    setIsLoadingOllama(true);
    setError('');

    try {
      const endpoint = trimmedEndpoint || null;
      const modelList = (await invoke('get_ollama_models', { endpoint })) as OllamaModel[];
      setModels(modelList);
      setLastFetchedEndpoint(trimmedEndpoint);
      modelsCache.current.set(trimmedEndpoint, modelList);

      // Successfully fetched models, Ollama is installed
      setOllamaNotInstalled(false);
    } catch (err) {
      const errorMsg = getErrorMessage(err, 'Failed to load Ollama models');
      setError(errorMsg);
      setOllamaNotInstalled(isOllamaNotInstalledError(errorMsg));

      if (!silent) {
        toast.error(errorMsg);
      }
      console.error('Error loading models:', err);
    } finally {
      setIsLoadingOllama(false);
    }
  };

  useEffect(() => {
    if (draftProvider === 'ollama') {
      fetchOllamaModels(true);
    }
  }, [draftProvider]);

  const loadOpenRouterModels = async (force = false) => {
    if (!force && openRouterModels.length > 0) return;

    try {
      setIsLoadingOpenRouter(true);
      setOpenRouterError('');
      const data = (await invoke('get_openrouter_models')) as OpenRouterModel[];
      setOpenRouterModels(data);
    } catch (err) {
      console.error('Error loading OpenRouter models:', err);
      setOpenRouterError(getErrorMessage(err, 'Failed to load OpenRouter models'));
    } finally {
      setIsLoadingOpenRouter(false);
    }
  };

  const loadBuiltinAiModels = async () => {
    if (builtinAiModels.length > 0) return;

    try {
      const data = (await invoke('builtin_ai_list_models')) as any[];
      setBuiltinAiModels(data);

      if (data.length > 0 && !draftModel) {
        const firstAvailable = data.find((m: any) => m.status?.type === 'available');
        if (firstAvailable) {
          setDraftModel(firstAvailable.name);
        }
      }
    } catch (err) {
      console.error('Error loading Built-in AI models:', err);
      toast.error('Failed to load Built-in AI models');
    }
  };

  useEffect(() => {
    if (!isCloudProvider(draftProvider)) return;
    const trimmedKey = apiKey?.trim();
    if (!trimmedKey) return;

    const provider = draftProvider;
    const requestId = ++cloudRequestId.current;
    let cancelled = false;
    const timer = setTimeout(async () => {
      setLoadingCloudProvider((prev) => ({ ...prev, [provider]: true }));
      try {
        const data = (await invoke(CLOUD_MODEL_COMMANDS[provider], {
          apiKey: trimmedKey,
        })) as { id: string }[];
        if (!cancelled && requestId === cloudRequestId.current) {
          setCloudModels((prev) => ({ ...prev, [provider]: data.map((m) => m.id) }));
        }
      } catch (err) {
        console.error(`Error loading ${provider} models:`, err);
        if (!cancelled && requestId === cloudRequestId.current) {
          setCloudModels((prev) => ({ ...prev, [provider]: [] }));
        }
      } finally {
        if (!cancelled && requestId === cloudRequestId.current) {
          setLoadingCloudProvider((prev) => ({ ...prev, [provider]: false }));
        }
      }
    }, 400);

    return () => {
      cancelled = true;
      clearTimeout(timer);
      setLoadingCloudProvider((prev) => (prev[provider] ? { ...prev, [provider]: false } : prev));
    };
  }, [draftProvider, apiKey]);

  // Load OpenRouter models whenever OpenRouter is the active provider, including
  // when it was already configured on open (not only when it is selected here)
  useEffect(() => {
    if (draftProvider === 'openrouter') {
      loadOpenRouterModels();
    }
  }, [draftProvider]);

  useEffect(() => {
    const providerModels = modelOptions[draftProvider];
    if (!providerModels || providerModels.length === 0) return;

    if (draftModel && providerModels.includes(draftModel)) return;

    const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
    const cachedModel = draftModelsRef.current[draftProvider] || map[draftProvider];
    if (cachedModel && providerModels.includes(cachedModel)) {
      setDraftModel(cachedModel);
    }
  }, [models, openRouterModels, builtinAiModels, cloudModels, draftProvider]);

  const handleRemoveApiKey = async () => {
    if (!requiresApiKey || !storedApiKey?.trim()) return;

    const provider = draftProvider;
    await configContext.runModelSettingsOperation(async () => {
      setIsRemovingApiKey(true);
      try {
        const accepted = await confirm(
          'Removing this key stops this provider from generating summaries until you add another key. Transcription keys are separate.',
          { title: 'Remove saved summary API key?', kind: 'warning', okLabel: 'Remove key' },
        );
        if (!accepted) return;

        await invoke('api_delete_api_key', { provider });
        updateProviderApiKey?.(provider, null);
        const clearKey = (current: ModelConfig): ModelConfig =>
          current.provider === provider ? { ...current, apiKey: null } : current;
        setModelConfig(clearKey);
        if (propsSetModelConfig !== setModelConfig) propsSetModelConfig(clearKey);
        toast.success('Saved summary API key removed');
      } catch (error) {
        console.error('Failed to remove summary API key:', error);
        toast.error('Could not remove the saved API key');
      } finally {
        setIsRemovingApiKey(false);
      }
    });
  };

  const handleSave = async () => {
    if (isDoneDisabled) return;

    if (draftProvider === 'custom-openai') {
      try {
        await invoke('api_save_custom_openai_config', {
          endpoint: customOpenAIEndpoint.trim(),
          apiKey: customOpenAIApiKey.trim() || null,
          model: customOpenAIModel.trim(),
          maxTokens: customMaxTokens ? parseInt(customMaxTokens, 10) : null,
          temperature: customTemperature ? parseFloat(customTemperature) : null,
          topP: customTopP ? parseFloat(customTopP) : null,
        });
      } catch (err) {
        console.error('Failed to save custom OpenAI config:', err);
        toast.error('Failed to save custom OpenAI configuration');
        return;
      }
    }

    const updatedConfig: ModelConfig = {
      ...modelConfig,
      provider: draftProvider,
      apiKey: requiresApiKey && typeof apiKey === 'string' ? apiKey.trim() || null : null,
      ollamaEndpoint: draftProvider === 'ollama'
        ? (ollamaEndpoint.trim() || null)
        : (modelConfig.ollamaEndpoint || null),
      customOpenAIEndpoint: draftProvider === 'custom-openai' ? customOpenAIEndpoint.trim() : null,
      customOpenAIModel: draftProvider === 'custom-openai' ? customOpenAIModel.trim() : null,
      customOpenAIApiKey: draftProvider === 'custom-openai' && customOpenAIApiKey.trim() ? customOpenAIApiKey.trim() : null,
      maxTokens: draftProvider === 'custom-openai' && customMaxTokens ? parseInt(customMaxTokens, 10) : null,
      temperature: draftProvider === 'custom-openai' && customTemperature ? parseFloat(customTemperature) : null,
      topP: draftProvider === 'custom-openai' && customTopP ? parseFloat(customTopP) : null,
      model: selectedModel,
    };

    await onSave(updatedConfig);
    setModelConfig(updatedConfig);

    if (updatedConfig.model) {
      const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
      map[updatedConfig.provider] = updatedConfig.model;
      localStorage.setItem('providerModelMap', JSON.stringify(map));
    }

    if (updateProviderApiKey && updatedConfig.apiKey && updatedConfig.provider !== 'custom-openai') {
      updateProviderApiKey(updatedConfig.provider, updatedConfig.apiKey);
    }
  };

  // A pending save can otherwise write the old key after it is removed.
  const saveSettings = async () => {
    if (isDoneDisabled) return;
    await configContext.runModelSettingsOperation(async () => {
      setIsSavingSettings(true);
      try {
        await handleSave();
      } catch (error) {
        console.error('Failed to save model settings:', error);
        toast.error('Failed to save model settings');
      } finally {
        setIsSavingSettings(false);
      }
    });
  };

  const testCustomOpenAIConnection = async () => {
    if (!customOpenAIEndpoint.trim() || !customOpenAIModel.trim()) {
      toast.error('Please enter endpoint URL and model name first');
      return;
    }

    setIsTestingConnection(true);
    try {
      const result = await invoke<{ status: string; message: string }>('api_test_custom_openai_connection', {
        endpoint: customOpenAIEndpoint.trim(),
        apiKey: customOpenAIApiKey.trim() || null,
        model: customOpenAIModel.trim(),
      });
      toast.success(result.message || 'Connection successful!');
    } catch (err) {
      toast.error(getErrorMessage(err, 'Connection test failed'));
    } finally {
      setIsTestingConnection(false);
    }
  };

  const handleInputClick = () => {
    if (isApiKeyLocked) {
      setIsLockButtonVibrating(true);
      setTimeout(() => setIsLockButtonVibrating(false), 500);
    }
  };

  const downloadRecommendedModel = async () => {
    const recommendedModel = 'gemma3:1b';

    if (isDownloading(recommendedModel)) {
      toast.info(`${recommendedModel} is already downloading`, {
        description: `Progress: ${Math.round(getProgress(recommendedModel) || 0)}%`
      });
      return;
    }

    try {
      const endpoint = ollamaEndpoint.trim() || null;

      await invoke('pull_ollama_model', {
        modelName: recommendedModel,
        endpoint
      });

      await fetchOllamaModels(true);
    } catch (err) {
      const errorMsg = getErrorMessage(err, 'Failed to download model');
      console.error('Error downloading model:', err);

      if (isOllamaNotInstalledError(errorMsg)) {
        toast.error('Ollama is not installed', {
          description: 'Please download and install Ollama before downloading models.',
          duration: 7000,
          action: {
            label: 'Download',
            onClick: openOllamaDownload
          }
        });
        setOllamaNotInstalled(true);
      }
    }
  };

  const previousDownloadingRef = useRef<Set<string>>(new Set());

  useEffect(() => {
    const current = downloadingModels;
    const previous = previousDownloadingRef.current;

    for (const modelName of previous) {
      if (!current.has(modelName)) {
        fetchOllamaModels(true);
        break;
      }
    }

    previousDownloadingRef.current = new Set(current);
  }, [downloadingModels]);

  const filteredModels = models.filter((model) => {
    if (!searchQuery.trim()) return true;

    const query = searchQuery.toLowerCase();
    const isLoaded = draftModel === model.name;
    const loadedText = isLoaded ? 'loaded' : '';

    return (
      model.name.toLowerCase().includes(query) ||
      model.size.toLowerCase().includes(query) ||
      loadedText.includes(query)
    );
  });

  const isLoadingSelectedProviderModels =
    (draftProvider === 'openrouter' && isLoadingOpenRouter) ||
    (isCloudProvider(draftProvider) && loadingCloudProvider[draftProvider]);

  return (
    <div>
      <div className="flex justify-between items-center mb-4">
        <h3 className="text-lg font-semibold">Model Settings</h3>
      </div>

      <div className="space-y-4">
        <div>
          <Label>Summarization Model</Label>
          <div className="flex space-x-2 mt-1">
            <Select
              value={draftProvider}
              disabled={isSettingsBusy}
              onValueChange={(value) => {
                const provider = value as ModelConfig['provider'];

                setError('');

                if (draftModel) {
                  draftModelsRef.current[draftProvider] = draftModel;
                }

                const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
                const savedModel = draftModelsRef.current[provider] || map[provider];
                const providerModels = modelOptions[provider];
                const defaultModel = providerModels && providerModels.length > 0
                  ? providerModels[0]
                  : '';
                const model = (savedModel && providerModels?.includes(savedModel))
                  ? savedModel
                  : defaultModel;

                setDraftProvider(provider);
                setDraftModel(model);
                setApiKeyEntry({
                  provider,
                  value: providerApiKeys?.[provider as keyof typeof providerApiKeys] ?? null,
                });

                // OpenRouter models load from the effect watching draftProvider.
                if (provider === 'builtin-ai') {
                  loadBuiltinAiModels();
                }

                if (provider === 'custom-openai') {
                  invoke<any>('api_get_custom_openai_config').then((config) => {
                    if (config) {
                      setCustomOpenAIEndpoint(config.endpoint || '');
                      setCustomOpenAIModel(config.model || '');
                      setCustomOpenAIApiKey(config.apiKey || '');
                      setCustomMaxTokens(config.maxTokens?.toString() || '');
                      setCustomTemperature(config.temperature?.toString() || '');
                      setCustomTopP(config.topP?.toString() || '');
                    }
                  }).catch((err) => {
                    console.error('Failed to load custom OpenAI config:', err);
                  });
                }
              }}
            >
              <SelectTrigger>
                <SelectValue placeholder="Select provider" />
              </SelectTrigger>
              <SelectContent className="max-h-64 overflow-y-auto">
                <SelectItem value="builtin-ai">Built-in AI (Offline, No API needed)</SelectItem>
                <SelectItem value="claude">Claude</SelectItem>
                <SelectItem value="custom-openai">Custom Server (OpenAI / LM Studio)</SelectItem>
                <SelectItem value="groq">Groq</SelectItem>
                <SelectItem value="ollama">Ollama</SelectItem>
                <SelectItem value="openai">OpenAI</SelectItem>
                <SelectItem value="openrouter">OpenRouter</SelectItem>
              </SelectContent>
            </Select>

            {draftProvider !== 'builtin-ai' && draftProvider !== 'custom-openai' && (
              <Popover open={modelComboboxOpen} onOpenChange={setModelComboboxOpen} modal={true}>
                <PopoverTrigger asChild>
                  <Button
                    variant="outline"
                    role="combobox"
                    aria-expanded={modelComboboxOpen}
                    className="flex-1 max-w-[200px] justify-between font-normal"
                  >
                    <span className="truncate">
                      {draftModel || "Select model..."}
                    </span>
                    <ChevronsUpDown className="ml-2 h-4 w-4 shrink-0 opacity-50" />
                  </Button>
                </PopoverTrigger>
                <PopoverContent className="w-[250px] p-0" align="start">
                  <Command>
                    <CommandInput placeholder="Search models..." />
                    <CommandList className="max-h-[300px]">
                      {isLoadingSelectedProviderModels ? (
                        <div className="py-6 text-center text-sm text-muted-foreground">
                          <RefreshCw className="mx-auto h-4 w-4 animate-spin mb-2" />
                          Loading models...
                        </div>
                      ) : draftProvider === 'openrouter' && openRouterError ? (
                        <div className="p-3 text-center text-sm text-muted-foreground space-y-2">
                          <p className="text-red-600 dark:text-red-400">{openRouterError}</p>
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() => loadOpenRouterModels(true)}
                          >
                            Retry
                          </Button>
                        </div>
                      ) : (
                        <>
                          <CommandEmpty>No models found.</CommandEmpty>
                          <CommandGroup>
                            {modelOptions[draftProvider]?.map((model) => (
                              <CommandItem
                                key={model}
                                value={model}
                                onSelect={(currentValue) => {
                                  setDraftModel(currentValue);
                                  setModelComboboxOpen(false);
                                }}
                              >
                                <Check
                                  className={cn(
                                    "mr-2 h-4 w-4",
                                    draftModel === model ? "opacity-100" : "opacity-0"
                                  )}
                                />
                                <span className="truncate">{model}</span>
                              </CommandItem>
                            ))}
                          </CommandGroup>
                        </>
                      )}
                    </CommandList>
                  </Command>
                </PopoverContent>
              </Popover>
            )}
          </div>
        </div>

        {draftProvider === 'custom-openai' && (
          <div className="space-y-4 border-t pt-4">
            <div>
              <Button type="button" variant="outline" size="sm" onClick={() => {
                setCustomOpenAIEndpoint('http://localhost:1234/v1');
                setCustomOpenAIModel('');
                setCustomOpenAIApiKey('');
              }}>Use LM Studio</Button>
              <p className="text-xs text-muted-foreground mt-1">
                Start the local server in LM Studio. Then fetch models and select a model for summaries.
              </p>
            </div>
            <div>
              <Label htmlFor="custom-endpoint">Endpoint URL *</Label>
              <Input
                id="custom-endpoint"
                value={customOpenAIEndpoint}
                onChange={(e) => setCustomOpenAIEndpoint(e.target.value)}
                placeholder="http://localhost:8000/v1"
                className="mt-1"
              />
              <p className="text-xs text-muted-foreground mt-1">
                Base URL of the OpenAI-compatible API
              </p>
            </div>

            <Button type="button" variant="outline" size="sm"
              onClick={fetchCustomModels}
              disabled={isLoadingCustomModels || !customOpenAIEndpoint.trim()}>
              {isLoadingCustomModels ? 'Fetching Models...' : 'Fetch Models'}
            </Button>
            {customModelsError && <p role="status" className="text-sm text-muted-foreground">{customModelsError}</p>}
            {customModels.length > 0 && (
              <div>
                <Label htmlFor="custom-model-list">Server Models</Label>
                <select id="custom-model-list" className="w-full rounded-md border bg-background p-2 mt-1"
                  value={customModels.includes(customOpenAIModel) ? customOpenAIModel : ''}
                  onChange={(event) => setCustomOpenAIModel(event.target.value)}>
                  <option value="" disabled>Select a model</option>
                  {customModels.map(model => <option key={model} value={model}>{model}</option>)}
                </select>
              </div>
            )}
            <div>
              <Label htmlFor="custom-model">Model Name *</Label>
              <Input
                id="custom-model"
                value={customOpenAIModel}
                onChange={(e) => setCustomOpenAIModel(e.target.value)}
                placeholder="gpt-4, llama-3-70b, etc."
                className="mt-1"
              />
              <p className="text-xs text-muted-foreground mt-1">
                Model identifier to use for requests
              </p>
            </div>

            <div>
              <Label htmlFor="custom-api-key">API Key (optional)</Label>
              <Input
                id="custom-api-key"
                type="password"
                value={customOpenAIApiKey}
                onChange={(e) => setCustomOpenAIApiKey(e.target.value)}
                placeholder="Leave empty if not required"
                className="mt-1"
              />
            </div>

            <div>
              <div
                className="flex items-center justify-between cursor-pointer py-2"
                onClick={() => setIsCustomOpenAIAdvancedOpen(!isCustomOpenAIAdvancedOpen)}
              >
                <Label className="cursor-pointer">Advanced Options</Label>
                {isCustomOpenAIAdvancedOpen ? (
                  <ChevronUp className="h-4 w-4 text-muted-foreground" />
                ) : (
                  <ChevronDown className="h-4 w-4 text-muted-foreground" />
                )}
              </div>

              {isCustomOpenAIAdvancedOpen && (
                <div className="space-y-3 pl-2 border-l-2 border-muted mt-2">
                  <div>
                    <Label htmlFor="custom-max-tokens">Max Tokens</Label>
                    <Input
                      id="custom-max-tokens"
                      type="number"
                      value={customMaxTokens}
                      onChange={(e) => setCustomMaxTokens(e.target.value)}
                      placeholder="e.g., 4096"
                      className="mt-1"
                    />
                  </div>
                  <div>
                    <Label htmlFor="custom-temperature">Temperature (0.0-2.0)</Label>
                    <Input
                      id="custom-temperature"
                      type="number"
                      step="0.1"
                      min="0"
                      max="2"
                      value={customTemperature}
                      onChange={(e) => setCustomTemperature(e.target.value)}
                      placeholder="e.g., 0.7"
                      className="mt-1"
                    />
                  </div>
                  <div>
                    <Label htmlFor="custom-top-p">Top P (0.0-1.0)</Label>
                    <Input
                      id="custom-top-p"
                      type="number"
                      step="0.1"
                      min="0"
                      max="1"
                      value={customTopP}
                      onChange={(e) => setCustomTopP(e.target.value)}
                      placeholder="e.g., 0.9"
                      className="mt-1"
                    />
                  </div>
                </div>
              )}
            </div>

            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={testCustomOpenAIConnection}
              disabled={isTestingConnection || !customOpenAIEndpoint.trim() || !customOpenAIModel.trim()}
              className="w-full"
            >
              {isTestingConnection ? (
                <>
                  <RefreshCw className="mr-2 h-4 w-4 animate-spin" />
                  Testing Connection...
                </>
              ) : (
                <>
                  <CheckCircle2 className="mr-2 h-4 w-4" />
                  Test Connection
                </>
              )}
            </Button>
          </div>
        )}

        {requiresApiKey && (
          <div>
            <Label>API Key</Label>
            <div className="relative mt-1">
              <Input
                type={showApiKey ? 'text' : 'password'}
                value={apiKey || ''}
                onChange={(e) => setApiKey(e.target.value)}
                disabled={isApiKeyLocked || isSettingsBusy}
                placeholder="Enter your API key"
                className="pr-24"
              />
              {isApiKeyLocked && apiKey?.trim() && (
                <div
                  onClick={handleInputClick}
                  className="absolute inset-0 flex items-center justify-center bg-muted/50 rounded-md cursor-not-allowed"
                />
              )}
              <div className="absolute inset-y-0 right-0 pr-1 flex items-center space-x-1">
                {apiKey?.trim() && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    disabled={isSettingsBusy}
                    onClick={() => setIsApiKeyLocked(!isApiKeyLocked)}
                    className={isLockButtonVibrating ? 'animate-vibrate text-red-500 dark:text-red-400' : ''}
                    title={isApiKeyLocked ? 'Unlock to edit' : 'Lock to prevent editing'}
                  >
                    {isApiKeyLocked ? <Lock /> : <Unlock />}
                  </Button>
                )}
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  disabled={isSettingsBusy}
                  onClick={() => setShowApiKey(!showApiKey)}
                >
                  {showApiKey ? <EyeOff /> : <Eye />}
                </Button>
              </div>
            </div>
            {storedApiKey?.trim() && (
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="mt-2"
                disabled={isSettingsBusy}
                onClick={handleRemoveApiKey}
              >
                {isRemovingApiKey ? 'Removing key...' : 'Remove saved API key'}
              </Button>
            )}
          </div>
        )}

        {draftProvider === 'ollama' && (
          <div>
            <div
              className="flex items-center justify-between cursor-pointer py-2"
              onClick={() => setIsEndpointSectionCollapsed(!isEndpointSectionCollapsed)}
            >
              <Label className="cursor-pointer">Custom Endpoint (optional)</Label>
              {isEndpointSectionCollapsed ? (
                <ChevronDown className="h-4 w-4 text-muted-foreground" />
              ) : (
                <ChevronUp className="h-4 w-4 text-muted-foreground" />
              )}
            </div>

            {!isEndpointSectionCollapsed && (
              <>
                <p className="text-sm text-muted-foreground mt-1 mb-2">
                  Leave empty or enter a custom endpoint (e.g., http://x.yy.zz:11434)
                </p>
                <div className="flex gap-2 mt-1">
                  <div className="relative flex-1">
                    <Input
                      type="url"
                      value={ollamaEndpoint}
                      onChange={(e) => {
                        setOllamaEndpoint(e.target.value);
                        if (e.target.value.trim() !== lastFetchedEndpoint.trim()) {
                          setModels([]);
                          setError('');
                        }
                      }}
                      placeholder="http://localhost:11434"
                      className={cn(
                        "pr-10",
                        endpointValidationState === 'invalid' && "border-red-500"
                      )}
                    />
                    {endpointValidationState === 'valid' && (
                      <CheckCircle2 className="absolute right-3 top-1/2 -translate-y-1/2 h-5 w-5 text-green-500 dark:text-green-400" />
                    )}
                    {endpointValidationState === 'invalid' && (
                      <XCircle className="absolute right-3 top-1/2 -translate-y-1/2 h-5 w-5 text-red-500 dark:text-red-400" />
                    )}
                  </div>
                  <Button
                    type="button"
                    size={'sm'}
                    onClick={() => fetchOllamaModels()}
                    disabled={isLoadingOllama}
                    variant="outline"
                    className="whitespace-nowrap"
                  >
                    {isLoadingOllama ? (
                      <>
                        <RefreshCw className="mr-2 h-4 w-4 animate-spin" />
                        Fetching...
                      </>
                    ) : (
                      <>
                        <RefreshCw className="mr-2 h-4 w-4" />
                        Fetch Models
                      </>
                    )}
                  </Button>
                </div>
                {ollamaEndpointChanged && !error && (
                  <Alert className="mt-3 border-yellow-500 bg-yellow-50 dark:bg-yellow-500/10">
                    <AlertDescription className="text-yellow-800 dark:text-yellow-200">
                      Endpoint changed. Please click "Fetch Models" to load models from the new endpoint before saving.
                    </AlertDescription>
                  </Alert>
                )}
              </>
            )}
          </div>
        )}

        {draftProvider === 'ollama' && (
          <div>
            <div className="flex items-center justify-between mb-4">
              <h4 className="text-sm font-bold">Available Ollama Models</h4>
              {lastFetchedEndpoint && models.length > 0 && (
                <div className="flex items-center gap-2 text-sm">
                  <span className="text-muted-foreground">Using:</span>
                  <code className="px-2 py-1 bg-muted rounded text-xs">
                    {lastFetchedEndpoint || 'http://localhost:11434'}
                  </code>
                </div>
              )}
            </div>
            {models.length > 0 && (
              <div className="mb-4">
                <Input
                  placeholder="Search models..."
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  className="w-full"
                />
              </div>
            )}
            {isLoadingOllama ? (
              <div className="text-center py-8 text-muted-foreground">
                <RefreshCw className="mx-auto h-8 w-8 animate-spin mb-2" />
                Loading models...
              </div>
            ) : models.length === 0 ? (
              <div className="space-y-3">
                {ollamaNotInstalled ? (
                  <div className="space-y-4">
                    <Alert className="border-orange-500 bg-orange-50 dark:bg-orange-500/10">
                      <AlertDescription className="text-orange-800 dark:text-orange-200">
                        Ollama is not installed or not running. Please download and install Ollama to use local models.
                      </AlertDescription>
                    </Alert>
                    <Button
                      variant="default"
                      size="sm"
                      onClick={openOllamaDownload}
                      className="w-full bg-blue-600 hover:bg-blue-700"
                    >
                      <ExternalLink className="mr-2 h-4 w-4" />
                      Download Ollama
                    </Button>
                    <div className="text-sm text-muted-foreground text-center">
                      After installing Ollama, restart this application and click "Fetch Models" to continue.
                    </div>
                  </div>
                ) : (
                  <>
                    <Alert className="mb-4">
                      <AlertDescription>
                        {ollamaEndpointChanged
                          ? 'Endpoint changed. Click "Fetch Models" to load models from the new endpoint.'
                          : 'No models found. Download a recommended model or click "Fetch Models" to load available Ollama models.'}
                      </AlertDescription>
                    </Alert>
                    {!ollamaEndpointChanged && (
                      <div className="space-y-3">
                        <Button
                          variant="outline"
                          size="sm"
                          onClick={downloadRecommendedModel}
                          disabled={isDownloading('gemma3:1b')}
                          className="w-full"
                        >
                          {isDownloading('gemma3:1b') ? (
                            <>
                              <RefreshCw className="mr-2 h-4 w-4 animate-spin" />
                              Downloading gemma3:1b...
                            </>
                          ) : (
                            <>
                              <Download className="mr-2 h-4 w-4" />
                              Download gemma3:1b (Recommended, ~800MB)
                            </>
                          )}
                        </Button>

                        {isDownloading('gemma3:1b') && getProgress('gemma3:1b') !== undefined && (
                          <div className="bg-white dark:bg-ink-900 rounded-md border p-3">
                            <OllamaDownloadProgress
                              label="Downloading gemma3:1b"
                              progress={getProgress('gemma3:1b')!}
                            />
                          </div>
                        )}
                      </div>
                    )}
                  </>
                )}
              </div>
            ) : !ollamaEndpointChanged && (
              <ScrollArea className="max-h-[calc(100vh-450px)] overflow-y-auto pr-4">
                {filteredModels.length === 0 ? (
                  <Alert>
                    <AlertDescription>
                      No models found matching "{searchQuery}". Try a different search term.
                    </AlertDescription>
                  </Alert>
                ) : (
                  <div className="grid gap-4">
                    {filteredModels.map((model) => {
                      const progress = getProgress(model.name);
                      const modelIsDownloading = isDownloading(model.name);

                      return (
                        <div
                          key={model.id}
                          className={cn(
                            'bg-card p-2 m-0 rounded-md border transition-colors',
                            draftModel === model.name
                              ? 'ring-1 ring-blue-500 border-blue-500 background-blue-100'
                              : 'hover:bg-muted/50',
                            !modelIsDownloading && 'cursor-pointer'
                          )}
                          onClick={() => {
                            if (!modelIsDownloading) {
                              setDraftModel(model.name);
                            }
                          }}
                        >
                          <div>
                            <b className="font-bold">{model.name}&nbsp;</b>
                            <span className="text-muted-foreground">with a size of </span>
                            <span className="font-mono font-bold text-sm">{model.size}</span>
                          </div>

                          {modelIsDownloading && progress !== undefined && (
                            <div className="mt-3 pt-3 border-t border-gray-200 dark:border-ink-800">
                              <OllamaDownloadProgress
                                label="Downloading..."
                                progress={progress}
                              />
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </ScrollArea>
            )}
          </div>
        )}

        {draftProvider === 'builtin-ai' && (
          <div className="mt-6">
            <BuiltInModelManager
              selectedModel={draftModel}
              layout={layout}
              onModelSelect={(model) => setDraftModel(model)}
            />
          </div>
        )}
      </div>

      <div className="mt-6 flex justify-end">
        <Button
          className={cn(
            'px-4 text-sm font-medium text-white rounded-md focus:outline-none focus:ring-2 focus:ring-offset-2 focus:ring-blue-500',
            isDoneDisabled ? 'bg-gray-400 dark:bg-ink-600 cursor-not-allowed' : 'bg-blue-600 hover:bg-blue-700'
          )}
          onClick={saveSettings}
          disabled={isDoneDisabled}
        >
          {isSavingSettings ? 'Saving...' : 'Save'}
        </Button>
      </div>
    </div>
  );
}
