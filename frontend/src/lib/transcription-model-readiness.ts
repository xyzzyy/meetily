export interface ModelWithStatus {
  status?: unknown;
}

interface ProviderCommands {
  initialize: string;
  hasAvailableModels: string;
  getAvailableModels: string;
}

const PROVIDER_COMMANDS: Record<string, ProviderCommands> = {
  localWhisper: {
    initialize: 'whisper_init',
    hasAvailableModels: 'whisper_has_available_models',
    getAvailableModels: 'whisper_get_available_models',
  },
  parakeet: {
    initialize: 'parakeet_init',
    hasAvailableModels: 'parakeet_has_available_models',
    getAvailableModels: 'parakeet_get_available_models',
  },
  nemotron: {
    initialize: 'nemotron_init',
    hasAvailableModels: 'nemotron_has_available_models',
    getAvailableModels: 'nemotron_get_available_models',
  },
  cohere: {
    initialize: 'cohere_init',
    hasAvailableModels: 'cohere_has_available_models',
    getAvailableModels: 'cohere_get_available_models',
  },
  funasr: {
    initialize: 'funasr_init',
    hasAvailableModels: 'funasr_has_available_models',
    getAvailableModels: 'funasr_get_available_models',
  },
};

export function getProviderCommands(provider: string): ProviderCommands | null {
  return PROVIDER_COMMANDS[provider] ?? null;
}

export function hasDownloadingModel(models: ModelWithStatus[]): boolean {
  return models.some(({ status }) => (
    status === 'Downloading'
    || (status !== null && typeof status === 'object' && 'Downloading' in status)
  ));
}
