import { describe, expect, test } from 'bun:test';

import {
  getProviderCommands,
  hasDownloadingModel,
} from '../../src/lib/transcription-model-readiness';

describe('transcription model readiness', () => {
  test.each([
    ['localWhisper', 'whisper'],
    ['parakeet', 'parakeet'],
    ['nemotron', 'nemotron'],
    ['cohere', 'cohere'],
    ['funasr', 'funasr'],
  ])('maps %s to %s_* commands', (provider, prefix) => {
    expect(getProviderCommands(provider)).toEqual({
      initialize: `${prefix}_init`,
      hasAvailableModels: `${prefix}_has_available_models`,
      getAvailableModels: `${prefix}_get_available_models`,
    });
  });

  test('does not silently treat an unsupported provider as Parakeet', () => {
    expect(getProviderCommands('deepgram')).toBeNull();
  });

  test('recognizes only active downloads', () => {
    expect(hasDownloadingModel([{ status: 'Available' }])).toBeFalse();
    expect(hasDownloadingModel([{ status: { Downloading: { progress: 0 } } }])).toBeTrue();
    expect(hasDownloadingModel([{ status: { Downloading: { progress: 42 } } }])).toBeTrue();
  });
});
