import { useState, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { confirm } from '@tauri-apps/plugin-dialog';
import { Button } from '@/components/ui/button';
import { useOllamaDownload } from '@/contexts/OllamaDownloadContext';
import { BuiltInModelManager } from '@/components/BuiltInModelManager';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { useConfig } from '@/contexts/ConfigContext';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { ScrollArea } from '@/components/ui/scroll-area';
import {
  Lock, Unlock, Eye, EyeOff, RefreshCw, CheckCircle2, XCircle,
  ChevronDown, ChevronUp, Download, ExternalLink, Check, ChevronsUpDown,
} from 'lucide-react';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command';
import { cn, isOllamaNotInstalledError } from '@/lib/utils';
import { toast } from 'sonner';

export interface ModelConfig {
  provider: 'ollama' | 'groq' | 'claude' | 'openai' | 'openrouter' | 'builtin-ai' | 'custom-openai';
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

interface OllamaModel {
  name: string;
  id: string;
  size: string;
  modified: string;
}

interface CustomOpenAIForm {
  endpoint: string;
  model: string;
  apiKey: string;
  maxTokens: string;
  temperature: string;
  topP: string;
}

interface AccountModelListResponse {
  models: { id: string }[];
  is_fallback: boolean;
}

// Providers in this map list the models of one account. The list depends on the API key.
const modelCommands = new Map([
  ['openai', 'get_openai_models'],
  ['claude', 'get_anthropic_models'],
  ['groq', 'get_groq_models'],
]);

const FALLBACK_MODELS: Record<string, string[]> = {
  openai: ['gpt-4o', 'gpt-4o-mini', 'gpt-4-turbo', 'gpt-4', 'gpt-3.5-turbo', 'o1', 'o1-mini', 'o3', 'o3-mini'],
  claude: ['claude-sonnet-4-5-20250929', 'claude-haiku-4-5-20251001', 'claude-opus-4-5-20251101', 'claude-3-5-sonnet-latest'],
  groq: ['llama-3.3-70b-versatile', 'llama-3.1-70b-versatile', 'mixtral-8x7b-32768', 'gemma2-9b-it'],
};

const API_KEY_PROVIDERS = new Set(['claude', 'groq', 'openai', 'openrouter']);

const customForm = (
  cfg: { maxTokens?: number | null; temperature?: number | null; topP?: number | null },
  server: Pick<CustomOpenAIForm, 'endpoint' | 'model' | 'apiKey'>,
): CustomOpenAIForm => ({
  ...server,
  maxTokens: cfg.maxTokens?.toString() || '',
  temperature: cfg.temperature?.toString() || '',
  topP: cfg.topP?.toString() || '',
});

// The general model config has the selected provider's `apiKey` and `model`.
// Read only the custom fields, or another provider's key can go to the custom server.
const customFormFromModelConfig = (cfg: ModelConfig): CustomOpenAIForm => customForm(cfg, {
  endpoint: cfg.customOpenAIEndpoint ?? '',
  model: cfg.customOpenAIModel ?? '',
  apiKey: cfg.customOpenAIApiKey ?? '',
});

const customFormFromServerConfig = (cfg: any): CustomOpenAIForm => customForm(cfg, {
  endpoint: cfg.endpoint ?? '',
  model: cfg.model ?? '',
  apiKey: cfg.apiKey ?? '',
});

const validateOllamaEndpoint = (url: string): boolean => {
  if (!url.trim()) return true;
  try {
    const { protocol } = new URL(url);
    return protocol === 'http:' || protocol === 'https:';
  } catch {
    return false;
  }
};

interface ModelSettingsModalProps {
  modelConfig: ModelConfig;
  setModelConfig: (config: ModelConfig | ((prev: ModelConfig) => ModelConfig)) => void;
  onSave: (config: ModelConfig) => Promise<void> | void;
  skipInitialFetch?: boolean;
  layout?: 'inline' | 'dialog';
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
  skipInitialFetch = false,
  layout = 'inline',
}: ModelSettingsModalProps) {
  const configContext = useConfig();
  const modelConfig = configContext?.modelConfig || propsModelConfig;
  const setModelConfig = configContext?.setModelConfig || propsSetModelConfig;
  const providerApiKeys = configContext?.providerApiKeys;
  const updateProviderApiKey = configContext?.updateProviderApiKey;
  // The context keeps this when the dialog closes.
  const { removedKeyProviders, setRemovedKeyProviders } = configContext;
  const modelProviderRef = useRef(modelConfig.provider);
  modelProviderRef.current = modelConfig.provider;

  const [models, setModels] = useState<OllamaModel[]>([]);
  const [error, setError] = useState('');
  // The model settings can still hold the previous provider's key, so use the saved key.
  const [apiKey, setApiKey] = useState<string | null>(() => (
    providerApiKeys && modelConfig.provider in providerApiKeys
      ? providerApiKeys[modelConfig.provider as keyof typeof providerApiKeys]
      : modelConfig.apiKey
  ) || null);
  const [showApiKey, setShowApiKey] = useState(false);
  const [isApiKeyLocked, setIsApiKeyLocked] = useState(() => !!apiKey?.trim());
  const [isRemovingApiKey, setIsRemovingApiKey] = useState(false);
  const [isSavingSettings, setIsSavingSettings] = useState(false);
  const [isLoadingInitialModelConfig, setIsLoadingInitialModelConfig] = useState(!skipInitialFetch);
  const [isLockButtonVibrating, setIsLockButtonVibrating] = useState(false);

  const [openRouterModels, setOpenRouterModels] = useState<string[]>([]);
  const [isLoadingOpenRouter, setIsLoadingOpenRouter] = useState(false);
  const [builtinAiModels, setBuiltinAiModels] = useState<string[]>([]);
  // Completed OpenAI, Claude, and Groq lookups, each with its key and fallback status
  const [accountModels, setAccountModels] = useState<
    Record<string, { apiKey: string; ids: string[]; isFallback: boolean }>
  >({});
  const [loadingProvider, setLoadingProvider] = useState<string | null>(null);
  const [modelComboboxOpen, setModelComboboxOpen] = useState(false);

  const [ollamaEndpoint, setOllamaEndpoint] = useState(modelConfig.ollamaEndpoint || '');
  const [isLoadingOllama, setIsLoadingOllama] = useState(false);
  const [lastFetchedEndpoint, setLastFetchedEndpoint] = useState(modelConfig.ollamaEndpoint || '');
  const [endpointValidationState, setEndpointValidationState] = useState<'valid' | 'invalid' | 'none'>('none');
  const [hasAutoFetched, setHasAutoFetched] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [isEndpointSectionCollapsed, setIsEndpointSectionCollapsed] = useState(true);
  const [ollamaNotInstalled, setOllamaNotInstalled] = useState(false);

  const [custom, setCustom] = useState<CustomOpenAIForm>(() => customFormFromModelConfig(modelConfig));
  const [isCustomOpenAIAdvancedOpen, setIsCustomOpenAIAdvancedOpen] = useState(false);
  const [isTestingConnection, setIsTestingConnection] = useState(false);
  const [customModels, setCustomModels] = useState<string[]>([]);
  const [customModelsError, setCustomModelsError] = useState('');
  const [isLoadingCustomModels, setIsLoadingCustomModels] = useState(false);
  const customModelsRequest = useRef(0);

  // Replace the key during render, before any effect can send it to the new provider.
  const [apiKeyProvider, setApiKeyProvider] = useState(modelConfig.provider);
  if (apiKeyProvider !== modelConfig.provider) {
    const key = providerApiKeys?.[modelConfig.provider as keyof typeof providerApiKeys] ?? '';
    setApiKeyProvider(modelConfig.provider);
    setApiKey(key);
    setIsApiKeyLocked(!!key.trim());
  }

  const { isDownloading, getProgress, downloadingModels } = useOllamaDownload();
  const modelsCache = useRef<Map<string, OllamaModel[]>>(new Map());
  const previousDownloadingRef = useRef<Set<string>>(new Set());

  const patchCustom = (patch: Partial<CustomOpenAIForm>) => setCustom(prev => ({ ...prev, ...patch }));

  useEffect(() => {
    customModelsRequest.current += 1;
    setCustomModels([]);
    setCustomModelsError('');
    setIsLoadingCustomModels(false);
  }, [custom.endpoint, custom.apiKey, modelConfig.provider]);

  const fetchCustomModels = async () => {
    const request = ++customModelsRequest.current;
    setIsLoadingCustomModels(true);
    setCustomModels([]);
    setCustomModelsError('');
    try {
      const list = await invoke<string[]>('get_custom_openai_models', {
        endpoint: custom.endpoint.trim(),
        apiKey: custom.apiKey.trim() || null,
      });
      if (request !== customModelsRequest.current) return;
      setCustomModels(list);
      if (list.length === 0) setCustomModelsError('No models found. Load a model in your server, then fetch models again.');
    } catch (err) {
      if (request !== customModelsRequest.current) return;
      setCustomModelsError(`Cannot fetch models. Start your server and check the endpoint. ${String(err)}`);
    } finally {
      if (request === customModelsRequest.current) setIsLoadingCustomModels(false);
    }
  };

  useEffect(() => {
    const timer = setTimeout(() => {
      const trimmed = ollamaEndpoint.trim();
      setEndpointValidationState(!trimmed ? 'none' : validateOllamaEndpoint(trimmed) ? 'valid' : 'invalid');
    }, 500);
    return () => clearTimeout(timer);
  }, [ollamaEndpoint]);

  useEffect(() => {
    if (!apiKey?.trim()) setIsApiKeyLocked(false);
  }, [apiKey]);

  // Use a fetched list only for the key that returned it.
  const accountModelIds = (provider: 'openai' | 'claude' | 'groq') => {
    const key = provider === modelConfig.provider ? apiKey : providerApiKeys?.[provider];
    const list = accountModels[provider];
    return list && list.apiKey === key && list.ids.length > 0 ? list.ids : FALLBACK_MODELS[provider];
  };

  const modelOptions: Record<string, string[]> = {
    ollama: models.map(m => m.name),
    claude: accountModelIds('claude'),
    groq: accountModelIds('groq'),
    openai: accountModelIds('openai'),
    openrouter: openRouterModels,
    'builtin-ai': builtinAiModels,
    'custom-openai': custom.model ? [custom.model] : [],
  };

  const requiresApiKey = API_KEY_PROVIDERS.has(modelConfig.provider);
  const storedApiKey = providerApiKeys?.[modelConfig.provider as keyof typeof providerApiKeys];
  const ollamaEndpointChanged = modelConfig.provider === 'ollama' && ollamaEndpoint.trim() !== lastFetchedEndpoint.trim();
  const isCustomOpenAIInvalid = modelConfig.provider === 'custom-openai' && (!custom.endpoint.trim() || !custom.model.trim());
  const isSettingsBusy = configContext.isModelSettingsBusy;
  const selectedModel = (modelConfig.provider === 'custom-openai' ? custom.model : modelConfig.model ?? '').trim();

  // Wait for account discovery to finish before saving. When it returns a real list,
  // accept only models in that list; when it falls back or finishes without one, allow saving.
  const currentAccountList = modelCommands.has(modelConfig.provider) ? accountModels[modelConfig.provider] : undefined;
  const hasCurrentAccountList = !!currentAccountList && currentAccountList.apiKey === apiKey;
  const isAccountDiscoveryPending = modelCommands.has(modelConfig.provider)
    && !!apiKey?.trim()
    && (loadingProvider === modelConfig.provider || !hasCurrentAccountList);
  const liveAccountIds = hasCurrentAccountList
    && !currentAccountList.isFallback
    && currentAccountList.ids.length > 0
    ? currentAccountList.ids
    : null;
  const isModelUnlisted = !!liveAccountIds && !liveAccountIds.includes(selectedModel);
  const isMissingApiKey = requiresApiKey && (!apiKey || (typeof apiKey === 'string' && !apiKey.trim()));
  const hideRemovedKeyModel = removedKeyProviders.has(modelConfig.provider)
    && (isMissingApiKey || (modelCommands.has(modelConfig.provider) && !liveAccountIds?.includes(selectedModel)));
  const showSelectedModel =
    !isAccountDiscoveryPending &&
    !isModelUnlisted &&
    !hideRemovedKeyModel;

  const isDoneDisabled =
    isSettingsBusy ||
    !selectedModel ||
    !showSelectedModel ||
    isMissingApiKey ||
    (modelConfig.provider === 'ollama' && ollamaEndpointChanged) ||
    isCustomOpenAIInvalid;

  useEffect(() => {
    if (skipInitialFetch) return;
    const versions = Object.fromEntries(
      ['claude', 'groq', 'openai', 'openrouter'].map(p => [p, configContext.getProviderApiKeyChange(p).version])
    );
    const changedKey = (provider: string) => {
      const change = configContext.getProviderApiKeyChange(provider);
      return change.version !== (versions[provider] ?? 0) ? change : null;
    };

    (async () => {
      try {
        let data = (await invoke('api_get_model_config')) as any;
        if (data && data.provider !== null) {
          const latestChange = changedKey(data.provider);
          if (latestChange) data = { ...data, apiKey: latestChange.value };
          setModelConfig(data);

          if (data.provider !== 'ollama' && !data.apiKey && !latestChange) {
            try {
              const apiKeyData = (await invoke('api_get_api_key', { provider: data.provider })) as string;
              const change = changedKey(data.provider);
              const key = change ? change.value : apiKeyData;
              if (modelProviderRef.current === data.provider) setApiKey(key || '');
              setModelConfig((cur: ModelConfig) =>
                cur.provider === data.provider ? { ...cur, apiKey: key || null } : cur
              );
            } catch (err) {
              console.error('Failed to fetch API key:', err);
            }
          }
          if (data.ollamaEndpoint) setOllamaEndpoint(data.ollamaEndpoint);
          if (data.provider === 'custom-openai') {
            try {
              const customCfg = (await invoke('api_get_custom_openai_config')) as any;
              if (customCfg) setCustom(customFormFromServerConfig(customCfg));
            } catch (err) {
              console.error('Failed to fetch custom OpenAI config:', err);
            }
          }
        }
      } catch (err) {
        console.error('Failed to fetch model config:', err);
      } finally {
        setIsLoadingInitialModelConfig(false);
      }
    })();
  }, [skipInitialFetch]);

  useEffect(() => {
    const endpoint = modelConfig.ollamaEndpoint || '';
    if (endpoint !== ollamaEndpoint) setOllamaEndpoint(endpoint);
  }, [modelConfig.ollamaEndpoint, modelConfig.provider]);

  useEffect(() => {
    if (modelConfig.provider === 'custom-openai') setCustom(customFormFromModelConfig(modelConfig));
  }, [
    modelConfig.provider, modelConfig.customOpenAIEndpoint, modelConfig.customOpenAIModel,
    modelConfig.customOpenAIApiKey, modelConfig.maxTokens, modelConfig.temperature, modelConfig.topP,
  ]);

  useEffect(() => {
    if (modelConfig.provider !== 'ollama') {
      setHasAutoFetched(false);
      setModels([]);
      setError('');
      setOllamaNotInstalled(false);
    }
  }, [modelConfig.provider]);

  useEffect(() => {
    if (modelConfig.provider !== 'ollama' || ollamaEndpoint.trim() === lastFetchedEndpoint.trim()) return;
    const cached = modelsCache.current.get(ollamaEndpoint.trim());
    if (cached?.length) {
      setModels(cached);
      setLastFetchedEndpoint(ollamaEndpoint.trim());
      setError('');
    } else {
      setHasAutoFetched(false);
      setModels([]);
      setError('');
    }
  }, [ollamaEndpoint, lastFetchedEndpoint, modelConfig.provider]);

  useEffect(() => {
    if (providerApiKeys && requiresApiKey && modelConfig.provider !== 'custom-openai') {
      const correctKey = providerApiKeys[modelConfig.provider as keyof typeof providerApiKeys];
      if (correctKey !== apiKey) {
        setApiKey(correctKey || '');
        setIsApiKeyLocked(!!correctKey?.trim());
      }
    }
  }, [modelConfig.provider, providerApiKeys, requiresApiKey]);

  const fetchOllamaModels = async (silent = false) => {
    const trimmed = ollamaEndpoint.trim();
    if (trimmed && !validateOllamaEndpoint(trimmed)) {
      const msg = 'Invalid Ollama endpoint URL. Must start with http:// or https://';
      setError(msg);
      if (!silent) toast.error(msg);
      return;
    }
    setIsLoadingOllama(true);
    setError('');
    try {
      const list = (await invoke('get_ollama_models', { endpoint: trimmed || null })) as OllamaModel[];
      setModels(list);
      setLastFetchedEndpoint(trimmed);
      modelsCache.current.set(trimmed, list);
      setOllamaNotInstalled(false);
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Failed to load Ollama models';
      setError(msg);
      setOllamaNotInstalled(isOllamaNotInstalledError(msg));
      if (!silent) toast.error(msg);
    } finally {
      setIsLoadingOllama(false);
    }
  };

  useEffect(() => {
    let mounted = true;
    if (modelConfig.provider === 'ollama' && !hasAutoFetched && mounted) {
      fetchOllamaModels(skipInitialFetch).then(() => { if (mounted) setHasAutoFetched(true); });
    }
    return () => { mounted = false; };
  }, [modelConfig.provider]);

  useEffect(() => {
    if (modelConfig.provider !== 'openrouter' || openRouterModels.length > 0) return;
    setIsLoadingOpenRouter(true);
    invoke<{ id: string }[]>('get_openrouter_models')
      .then(data => setOpenRouterModels(data.map(m => m.id)))
      .catch(err => console.error('Error loading OpenRouter models:', err))
      .finally(() => setIsLoadingOpenRouter(false));
  }, [modelConfig.provider]);

  useEffect(() => {
    const provider = modelConfig.provider;
    const command = modelCommands.get(provider);
    if (!command || !apiKey?.trim()) {
      setLoadingProvider(null);
      return;
    }
    let active = true;
    setLoadingProvider(provider);
    invoke<AccountModelListResponse>(command, { apiKey })
      .then(response => {
        const ids = response.models.map(m => m.id);
        if (active) {
          setAccountModels(prev => ({
            ...prev,
            [provider]: { apiKey, ids, isFallback: response.is_fallback },
          }));
        }
      })
      // modelOptions uses the fallback list.
      .catch(err => {
        console.error(`Error loading ${provider} models:`, err);
        if (active) setAccountModels(prev => ({ ...prev, [provider]: { apiKey, ids: [], isFallback: true } }));
      })
      .finally(() => { if (active) setLoadingProvider(null); });
    return () => { active = false; };
  }, [modelConfig.provider, apiKey]);

  useEffect(() => {
    const providerModels = modelOptions[modelConfig.provider];
    if (!providerModels?.length || (modelConfig.model && providerModels.includes(modelConfig.model))) return;
    if (modelConfig.model && modelCommands.has(modelConfig.provider) && (!hasCurrentAccountList || currentAccountList.isFallback)) {
      return;
    }
    const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
    const cachedModel = map[modelConfig.provider];
    if (cachedModel && providerModels.includes(cachedModel)) {
      setModelConfig((prev: ModelConfig) => ({ ...prev, model: cachedModel }));
    }
  }, [models, openRouterModels, builtinAiModels, accountModels, modelConfig.provider]);

  useEffect(() => {
    for (const modelName of previousDownloadingRef.current) {
      if (!downloadingModels.has(modelName)) {
        fetchOllamaModels(true);
        break;
      }
    }
    previousDownloadingRef.current = new Set(downloadingModels);
  }, [downloadingModels]);

  const loadBuiltinAiModels = async () => {
    if (builtinAiModels.length > 0) return;
    try {
      const data = (await invoke('builtin_ai_list_models')) as any[];
      setBuiltinAiModels(data.map((m: any) => m.name));
      if (data.length > 0 && !modelConfig.model) {
        const firstAvailable = data.find((m: any) => m.status?.type === 'available');
        if (firstAvailable) setModelConfig((prev: ModelConfig) => ({ ...prev, model: firstAvailable.name }));
      }
    } catch (err) {
      console.error('Error loading Built-in AI models:', err);
      toast.error('Failed to load Built-in AI models');
    }
  };

  const clearRemovedKeyHide = (provider: string) => {
    setRemovedKeyProviders(prev => {
      if (!prev.has(provider)) return prev;
      const next = new Set(prev);
      next.delete(provider);
      return next;
    });
  };

  const handleRemoveApiKey = async () => {
    if (!requiresApiKey || !storedApiKey?.trim() || isLoadingInitialModelConfig) return;
    const provider = modelConfig.provider;
    await configContext.runModelSettingsOperation(async () => {
      setIsRemovingApiKey(true);
      try {
        const accepted = await confirm(
          'Removing this key stops this provider from generating summaries until you add another key. Transcription keys are separate.',
          { title: 'Remove saved summary API key?', kind: 'warning', okLabel: 'Remove key' }
        );
        if (!accepted) return;
        await invoke('api_delete_api_key', { provider });
        setRemovedKeyProviders(prev => new Set(prev).add(provider));
        updateProviderApiKey?.(provider, null);
        const clearKey = (cur: ModelConfig): ModelConfig => (cur.provider === provider ? { ...cur, apiKey: null } : cur);
        setModelConfig(clearKey);
        if (propsSetModelConfig !== setModelConfig) propsSetModelConfig(clearKey);
        toast.success('Saved summary API key removed');
      } catch (err) {
        console.error('Failed to remove summary API key:', err);
        toast.error('Could not remove the saved API key');
      } finally {
        setIsRemovingApiKey(false);
      }
    });
  };

  const saveSettings = async () => {
    if (isDoneDisabled) return;
    await configContext.runModelSettingsOperation(async () => {
      setIsSavingSettings(true);
      try {
        const isCustom = modelConfig.provider === 'custom-openai';
        const maxTokens = isCustom && custom.maxTokens ? parseInt(custom.maxTokens, 10) : null;
        const temperature = isCustom && custom.temperature ? parseFloat(custom.temperature) : null;
        const topP = isCustom && custom.topP ? parseFloat(custom.topP) : null;
        if (isCustom) {
          try {
            await invoke('api_save_custom_openai_config', {
              endpoint: custom.endpoint.trim(),
              apiKey: custom.apiKey.trim() || null,
              model: custom.model.trim(),
              maxTokens,
              temperature,
              topP,
            });
          } catch (err) {
            console.error('Failed to save custom OpenAI config:', err);
            toast.error('Failed to save custom OpenAI configuration');
            return;
          }
        }
        const updatedConfig: ModelConfig = {
          ...modelConfig,
          apiKey: typeof apiKey === 'string' ? apiKey.trim() || null : null,
          ollamaEndpoint: modelConfig.provider === 'ollama' ? (ollamaEndpoint.trim() || null) : (modelConfig.ollamaEndpoint || null),
          customOpenAIEndpoint: isCustom ? custom.endpoint.trim() : null,
          customOpenAIModel: isCustom ? custom.model.trim() : null,
          customOpenAIApiKey: isCustom && custom.apiKey.trim() ? custom.apiKey.trim() : null,
          maxTokens,
          temperature,
          topP,
          model: selectedModel,
        };
        setModelConfig(updatedConfig);
        if (updatedConfig.model) {
          const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
          map[updatedConfig.provider] = updatedConfig.model;
          localStorage.setItem('providerModelMap', JSON.stringify(map));
        }
        if (updateProviderApiKey && updatedConfig.apiKey && !isCustom) {
          updateProviderApiKey(updatedConfig.provider, updatedConfig.apiKey);
        }
        await onSave(updatedConfig);
        if (updatedConfig.apiKey && !isCustom) clearRemovedKeyHide(updatedConfig.provider);
      } catch (err) {
        console.error('Failed to save model settings:', err);
        toast.error('Failed to save model settings');
      } finally {
        setIsSavingSettings(false);
      }
    });
  };

  const testCustomOpenAIConnection = async () => {
    if (!custom.endpoint.trim() || !custom.model.trim()) {
      toast.error('Please enter endpoint URL and model name first');
      return;
    }
    setIsTestingConnection(true);
    try {
      const result = await invoke<{ status: string; message: string }>('api_test_custom_openai_connection', {
        endpoint: custom.endpoint.trim(),
        apiKey: custom.apiKey.trim() || null,
        model: custom.model.trim(),
      });
      toast.success(result.message || 'Connection successful!');
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setIsTestingConnection(false);
    }
  };

  const downloadRecommendedModel = async () => {
    const recommendedModel = 'gemma3:1b';
    if (isDownloading(recommendedModel)) {
      toast.info(`${recommendedModel} is already downloading`, {
        description: `Progress: ${Math.round(getProgress(recommendedModel) || 0)}%`,
      });
      return;
    }
    try {
      await invoke('pull_ollama_model', { modelName: recommendedModel, endpoint: ollamaEndpoint.trim() || null });
      await fetchOllamaModels(true);
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Failed to download model';
      if (isOllamaNotInstalledError(msg)) {
        toast.error('Ollama is not installed', {
          description: 'Please download and install Ollama before downloading models.',
          duration: 7000,
          action: { label: 'Download', onClick: openOllamaDownload },
        });
        setOllamaNotInstalled(true);
      }
    }
  };

  const handleProviderChange = (value: string) => {
    const provider = value as ModelConfig['provider'];
    setError('');
    const map = JSON.parse(localStorage.getItem('providerModelMap') || '{}');
    if (modelConfig.model) {
      map[modelConfig.provider] = modelConfig.model;
      localStorage.setItem('providerModelMap', JSON.stringify(map));
    }
    const providerModels = modelOptions[provider];
    const savedModel = map[provider];
    const model = savedModel && providerModels?.includes(savedModel) ? savedModel : (providerModels?.[0] ?? '');
    const storedKey = providerApiKeys?.[provider as keyof typeof providerApiKeys] ?? null;
    setModelConfig({ ...modelConfig, provider, model, apiKey: storedKey });
    if (provider === 'builtin-ai') void loadBuiltinAiModels();
    if (provider === 'custom-openai') {
      invoke<any>('api_get_custom_openai_config')
        .then(cfg => { if (cfg) setCustom(customFormFromServerConfig(cfg)); })
        .catch(err => console.error('Failed to load custom OpenAI config:', err));
    }
  };

  const filteredModels = models.filter(model => {
    if (!searchQuery.trim()) return true;
    const q = searchQuery.toLowerCase();
    return model.name.toLowerCase().includes(q) || model.size.toLowerCase().includes(q) || (modelConfig.model === model.name && 'loaded'.includes(q));
  });

  const renderProgress = (label: string, progress: number) => (
    <div className="bg-white dark:bg-ink-900 rounded-md border p-3">
      <div className="flex items-center justify-between mb-2">
        <span className="text-sm font-medium text-blue-600 dark:text-blue-400">{label}</span>
        <span className="text-sm font-semibold text-blue-600 dark:text-blue-400">{Math.round(progress)}%</span>
      </div>
      <div className="w-full h-2 bg-gray-200 dark:bg-ink-800 rounded-full overflow-hidden">
        <div className="h-full bg-gradient-to-r from-blue-500 to-blue-600 rounded-full transition-all duration-300" style={{ width: `${progress}%` }} />
      </div>
    </div>
  );

  return (
    <div>
      <div className="flex justify-between items-center mb-4">
        <h3 className="text-lg font-semibold">Model Settings</h3>
      </div>

      <div className="space-y-4">
        <div>
          <Label>Summarization Model</Label>
          <div className="flex space-x-2 mt-1">
            <Select value={modelConfig.provider} disabled={isSettingsBusy} onValueChange={handleProviderChange}>
              <SelectTrigger><SelectValue placeholder="Select provider" /></SelectTrigger>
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

            {modelConfig.provider !== 'builtin-ai' && modelConfig.provider !== 'custom-openai' && (
              <Popover open={modelComboboxOpen} onOpenChange={setModelComboboxOpen} modal={true}>
                <PopoverTrigger asChild>
                  <Button variant="outline" role="combobox" aria-expanded={modelComboboxOpen} className="flex-1 max-w-[200px] justify-between font-normal">
                    <span className="truncate">{(showSelectedModel && modelConfig.model) || 'Select model...'}</span>
                    <ChevronsUpDown className="ml-2 h-4 w-4 shrink-0 opacity-50" />
                  </Button>
                </PopoverTrigger>
                <PopoverContent className="w-[250px] p-0" align="start">
                  <Command>
                    <CommandInput placeholder="Search models..." />
                    <CommandList className="max-h-[300px]">
                      {(modelConfig.provider === 'openrouter' && isLoadingOpenRouter) || isAccountDiscoveryPending ? (
                        <div className="py-6 text-center text-sm text-muted-foreground">
                          <RefreshCw className="mx-auto h-4 w-4 animate-spin mb-2" />
                          Loading models...
                        </div>
                      ) : (
                        <>
                          <CommandEmpty>No models found.</CommandEmpty>
                          <CommandGroup>
                            {modelOptions[modelConfig.provider]?.map(model => (
                              <CommandItem
                                key={model}
                                value={model}
                                onSelect={val => {
                                  clearRemovedKeyHide(modelConfig.provider);
                                  setModelConfig((prev: ModelConfig) => ({ ...prev, model: val }));
                                  setModelComboboxOpen(false);
                                }}
                              >
                                <Check className={cn('mr-2 h-4 w-4', showSelectedModel && modelConfig.model === model ? 'opacity-100' : 'opacity-0')} />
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

        {modelConfig.provider === 'custom-openai' && (
          <div className="space-y-4 border-t pt-4">
            <div>
              <Button type="button" variant="outline" size="sm" onClick={() => patchCustom({ endpoint: 'http://localhost:1234/v1', model: '', apiKey: '' })}>
                Use LM Studio
              </Button>
              <p className="text-xs text-muted-foreground mt-1">Start the local server in LM Studio. Then fetch models and select a model for summaries.</p>
            </div>
            <div>
              <Label htmlFor="custom-endpoint">Endpoint URL *</Label>
              <Input id="custom-endpoint" value={custom.endpoint} onChange={e => patchCustom({ endpoint: e.target.value })} placeholder="http://localhost:8000/v1" className="mt-1" />
              <p className="text-xs text-muted-foreground mt-1">Base URL of the OpenAI-compatible API</p>
            </div>
            <Button type="button" variant="outline" size="sm" onClick={fetchCustomModels} disabled={isLoadingCustomModels || !custom.endpoint.trim()}>
              {isLoadingCustomModels ? 'Fetching Models...' : 'Fetch Models'}
            </Button>
            {customModelsError && <p role="status" className="text-sm text-muted-foreground">{customModelsError}</p>}
            {customModels.length > 0 && (
              <div>
                <Label htmlFor="custom-model-list">Server Models</Label>
                <select id="custom-model-list" className="w-full rounded-md border bg-background p-2 mt-1" value={customModels.includes(custom.model) ? custom.model : ''} onChange={e => patchCustom({ model: e.target.value })}>
                  <option value="" disabled>Select a model</option>
                  {customModels.map(m => <option key={m} value={m}>{m}</option>)}
                </select>
              </div>
            )}
            <div>
              <Label htmlFor="custom-model">Model Name *</Label>
              <Input id="custom-model" value={custom.model} onChange={e => patchCustom({ model: e.target.value })} placeholder="gpt-4, llama-3-70b, etc." className="mt-1" />
              <p className="text-xs text-muted-foreground mt-1">Model identifier to use for requests</p>
            </div>
            <div>
              <Label htmlFor="custom-api-key">API Key (optional)</Label>
              <Input id="custom-api-key" type="password" value={custom.apiKey} onChange={e => patchCustom({ apiKey: e.target.value })} placeholder="Leave empty if not required" className="mt-1" />
            </div>
            <div>
              <div className="flex items-center justify-between cursor-pointer py-2" onClick={() => setIsCustomOpenAIAdvancedOpen(!isCustomOpenAIAdvancedOpen)}>
                <Label className="cursor-pointer">Advanced Options</Label>
                {isCustomOpenAIAdvancedOpen ? <ChevronUp className="h-4 w-4 text-muted-foreground" /> : <ChevronDown className="h-4 w-4 text-muted-foreground" />}
              </div>
              {isCustomOpenAIAdvancedOpen && (
                <div className="space-y-3 pl-2 border-l-2 border-muted mt-2">
                  <div>
                    <Label htmlFor="custom-max-tokens">Max Tokens</Label>
                    <Input id="custom-max-tokens" type="number" value={custom.maxTokens} onChange={e => patchCustom({ maxTokens: e.target.value })} placeholder="e.g., 4096" className="mt-1" />
                  </div>
                  <div>
                    <Label htmlFor="custom-temperature">Temperature (0.0-2.0)</Label>
                    <Input id="custom-temperature" type="number" step="0.1" min="0" max="2" value={custom.temperature} onChange={e => patchCustom({ temperature: e.target.value })} placeholder="e.g., 0.7" className="mt-1" />
                  </div>
                  <div>
                    <Label htmlFor="custom-top-p">Top P (0.0-1.0)</Label>
                    <Input id="custom-top-p" type="number" step="0.1" min="0" max="1" value={custom.topP} onChange={e => patchCustom({ topP: e.target.value })} placeholder="e.g., 0.9" className="mt-1" />
                  </div>
                </div>
              )}
            </div>
            <Button type="button" variant="outline" size="sm" onClick={testCustomOpenAIConnection} disabled={isTestingConnection || !custom.endpoint.trim() || !custom.model.trim()} className="w-full">
              {isTestingConnection ? <><RefreshCw className="mr-2 h-4 w-4 animate-spin" />Testing Connection...</> : <><CheckCircle2 className="mr-2 h-4 w-4" />Test Connection</>}
            </Button>
          </div>
        )}

        {requiresApiKey && (
          <div>
            <Label>API Key</Label>
            <div className="relative mt-1">
              <Input type={showApiKey ? 'text' : 'password'} value={apiKey || ''} onChange={e => setApiKey(e.target.value)} disabled={isApiKeyLocked || isSettingsBusy} placeholder="Enter your API key" className="pr-24" />
              {isApiKeyLocked && apiKey?.trim() && (
                <div onClick={() => { setIsLockButtonVibrating(true); setTimeout(() => setIsLockButtonVibrating(false), 500); }} className="absolute inset-0 flex items-center justify-center bg-muted/50 rounded-md cursor-not-allowed" />
              )}
              <div className="absolute inset-y-0 right-0 pr-1 flex items-center space-x-1">
                {apiKey?.trim() && (
                  <Button type="button" variant="ghost" size="icon" disabled={isSettingsBusy} onClick={() => setIsApiKeyLocked(!isApiKeyLocked)} className={isLockButtonVibrating ? 'animate-vibrate text-red-500 dark:text-red-400' : ''} title={isApiKeyLocked ? 'Unlock to edit' : 'Lock to prevent editing'}>
                    {isApiKeyLocked ? <Lock /> : <Unlock />}
                  </Button>
                )}
                <Button type="button" variant="ghost" size="icon" disabled={isSettingsBusy} onClick={() => setShowApiKey(!showApiKey)}>
                  {showApiKey ? <EyeOff /> : <Eye />}
                </Button>
              </div>
            </div>
            {storedApiKey?.trim() && (
              <Button type="button" variant="outline" size="sm" className="mt-2" disabled={isSettingsBusy || isLoadingInitialModelConfig} onClick={handleRemoveApiKey}>
                {isRemovingApiKey ? 'Removing key...' : 'Remove saved API key'}
              </Button>
            )}
          </div>
        )}

        {modelConfig.provider === 'ollama' && (
          <>
            <div>
              <div className="flex items-center justify-between cursor-pointer py-2" onClick={() => setIsEndpointSectionCollapsed(!isEndpointSectionCollapsed)}>
                <Label className="cursor-pointer">Custom Endpoint (optional)</Label>
                {isEndpointSectionCollapsed ? <ChevronDown className="h-4 w-4 text-muted-foreground" /> : <ChevronUp className="h-4 w-4 text-muted-foreground" />}
              </div>
              {!isEndpointSectionCollapsed && (
                <>
                  <p className="text-sm text-muted-foreground mt-1 mb-2">Leave empty or enter a custom endpoint (e.g., http://x.yy.zz:11434)</p>
                  <div className="flex gap-2 mt-1">
                    <div className="relative flex-1">
                      <Input
                        type="url"
                        value={ollamaEndpoint}
                        onChange={e => {
                          setOllamaEndpoint(e.target.value);
                          if (e.target.value.trim() !== lastFetchedEndpoint.trim()) {
                            setModels([]);
                            setError('');
                          }
                        }}
                        placeholder="http://localhost:11434"
                        className={cn('pr-10', endpointValidationState === 'invalid' && 'border-red-500')}
                      />
                      {endpointValidationState === 'valid' && <CheckCircle2 className="absolute right-3 top-1/2 -translate-y-1/2 h-5 w-5 text-green-500 dark:text-green-400" />}
                      {endpointValidationState === 'invalid' && <XCircle className="absolute right-3 top-1/2 -translate-y-1/2 h-5 w-5 text-red-500 dark:text-red-400" />}
                    </div>
                    <Button type="button" size="sm" onClick={() => fetchOllamaModels()} disabled={isLoadingOllama} variant="outline" className="whitespace-nowrap">
                      <RefreshCw className={cn('mr-2 h-4 w-4', isLoadingOllama && 'animate-spin')} />
                      {isLoadingOllama ? 'Fetching...' : 'Fetch Models'}
                    </Button>
                  </div>
                  {ollamaEndpointChanged && !error && (
                    <Alert className="mt-3 border-yellow-500 bg-yellow-50 dark:bg-yellow-500/10">
                      <AlertDescription className="text-yellow-800 dark:text-yellow-200">
                        Endpoint changed. Please click &quot;Fetch Models&quot; to load models from the new endpoint before saving.
                      </AlertDescription>
                    </Alert>
                  )}
                </>
              )}
            </div>

            <div>
              <div className="flex items-center justify-between mb-4">
                <h4 className="text-sm font-bold">Available Ollama Models</h4>
                {lastFetchedEndpoint && models.length > 0 && (
                  <div className="flex items-center gap-2 text-sm">
                    <span className="text-muted-foreground">Using:</span>
                    <code className="px-2 py-1 bg-muted rounded text-xs">{lastFetchedEndpoint || 'http://localhost:11434'}</code>
                  </div>
                )}
              </div>
              {models.length > 0 && (
                <div className="mb-4">
                  <Input placeholder="Search models..." value={searchQuery} onChange={e => setSearchQuery(e.target.value)} className="w-full" />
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
                      <Button variant="default" size="sm" onClick={openOllamaDownload} className="w-full bg-blue-600 hover:bg-blue-700">
                        <ExternalLink className="mr-2 h-4 w-4" />
                        Download Ollama
                      </Button>
                      <div className="text-sm text-muted-foreground text-center">
                        After installing Ollama, restart this application and click &quot;Fetch Models&quot; to continue.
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
                          <Button variant="outline" size="sm" onClick={downloadRecommendedModel} disabled={isDownloading('gemma3:1b')} className="w-full">
                            {isDownloading('gemma3:1b')
                              ? <><RefreshCw className="mr-2 h-4 w-4 animate-spin" />Downloading gemma3:1b...</>
                              : <><Download className="mr-2 h-4 w-4" />Download gemma3:1b (Recommended, ~800MB)</>}
                          </Button>
                          {isDownloading('gemma3:1b') && getProgress('gemma3:1b') !== undefined && renderProgress('Downloading gemma3:1b', getProgress('gemma3:1b')!)}
                        </div>
                      )}
                    </>
                  )}
                </div>
              ) : !ollamaEndpointChanged && (
                <ScrollArea className="max-h-[calc(100vh-450px)] overflow-y-auto pr-4">
                  {filteredModels.length === 0 ? (
                    <Alert><AlertDescription>No models found matching &quot;{searchQuery}&quot;. Try a different search term.</AlertDescription></Alert>
                  ) : (
                    <div className="grid gap-4">
                      {filteredModels.map(model => {
                        const progress = getProgress(model.name);
                        const modelIsDownloading = isDownloading(model.name);
                        return (
                          <div
                            key={model.id}
                            className={cn(
                              'bg-card p-2 m-0 rounded-md border transition-colors',
                              modelConfig.model === model.name ? 'ring-1 ring-blue-500 border-blue-500 background-blue-100' : 'hover:bg-muted/50',
                              !modelIsDownloading && 'cursor-pointer'
                            )}
                            onClick={() => { if (!modelIsDownloading) setModelConfig((prev: ModelConfig) => ({ ...prev, model: model.name })); }}
                          >
                            <div>
                              <b className="font-bold">{model.name}&nbsp;</b>
                              <span className="text-muted-foreground">with a size of </span>
                              <span className="font-mono font-bold text-sm">{model.size}</span>
                            </div>
                            {modelIsDownloading && progress !== undefined && <div className="mt-3 pt-3 border-t border-gray-200 dark:border-ink-800">{renderProgress('Downloading...', progress)}</div>}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </ScrollArea>
              )}
            </div>
          </>
        )}

        {modelConfig.provider === 'builtin-ai' && (
          <div className="mt-6">
            <BuiltInModelManager
              selectedModel={modelConfig.model}
              layout={layout}
              onModelSelect={model => setModelConfig((prev: ModelConfig) => ({ ...prev, model }))}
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
