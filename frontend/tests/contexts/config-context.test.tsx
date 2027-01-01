import React from 'react';
import { afterAll, afterEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { DEFAULT_DIARIZATION_SETTINGS, type DiarizationSettings } from '../../src/types/diarization';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalEvent = { ...await import('@tauri-apps/api/event') };
const originalService = { ...await import('../../src/services/configService') };
const providers = ['claude', 'groq', 'openai', 'openrouter'] as const;
type Provider = typeof providers[number];

function deferred<T = void>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

let requests: Record<Provider, ReturnType<typeof deferred<string>>> | undefined;
let save: (settings: DiarizationSettings) => Promise<void> = async () => {};
let savedDiarization: DiarizationSettings | null = null;

mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke: async (command: string, args?: { provider?: Provider }) => {
    if (command === 'api_get_api_key' && args?.provider && requests) return requests[args.provider].promise;
    if (command === 'get_ollama_models') return [];
    return null;
  },
}));
mock.module('@tauri-apps/api/event', () => ({ ...originalEvent, listen: async () => () => {} }));
mock.module('../../src/services/configService', () => ({
  ...originalService,
  configService: {
    getTranscriptConfig: async () => null,
    getModelConfig: async () => null,
    getRecordingPreferences: async () => null,
    getDiarizationSettings: async () => savedDiarization,
    saveDiarizationSettings: (settings: DiarizationSettings) => save(settings),
  },
}));

const { ConfigProvider, useConfig } = await import('../../src/contexts/ConfigContext');
let current: ReturnType<typeof useConfig>;
let renderer: ReactTestRenderer;
function ReadConfig() { current = useConfig(); return null; }

afterEach(() => {
  act(() => renderer?.unmount());
  requests = undefined;
  savedDiarization = null;
});
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/api/event', () => originalEvent);
  mock.module('../../src/services/configService', () => originalService);
});

describe('provider API keys', () => {
  for (const newKey of [null, 'replacement-test-key']) {
    test(`late startup reads do not restore a ${newKey === null ? 'removed' : 'replaced'} key`, async () => {
      requests = Object.fromEntries(providers.map(provider => [provider, deferred<string>()])) as Record<Provider, ReturnType<typeof deferred<string>>>;
      await act(async () => { renderer = create(<ConfigProvider><ReadConfig /></ConfigProvider>); });
      await act(async () => { current.updateProviderApiKey('openai', newKey); });
      await act(async () => {
        for (const provider of providers) requests![provider].resolve(`${provider}-old-key`);
        await Promise.all(providers.map(provider => requests![provider].promise));
      });
      expect(current.providerApiKeys.openai).toBe(newKey);
      expect(current.providerApiKeys.claude).toBe('claude-old-key');
      expect(current.providerApiKeys.groq).toBe('groq-old-key');
      expect(current.providerApiKeys.openrouter).toBe('openrouter-old-key');
    });
  }

  test('model settings operations remain exclusive and release the lock after failure', async () => {
    requests = Object.fromEntries(providers.map(provider => [provider, deferred<string>()])) as Record<Provider, ReturnType<typeof deferred<string>>>;
    await act(async () => { renderer = create(<ConfigProvider><ReadConfig /></ConfigProvider>); });
    const pending = deferred<void>();
    let first!: Promise<boolean>;
    let secondRan = false;
    await act(async () => { first = current.runModelSettingsOperation(async () => pending.promise); });
    expect(current.isModelSettingsBusy).toBe(true);
    let second!: boolean;
    await act(async () => { second = await current.runModelSettingsOperation(async () => { secondRan = true; }); });
    expect(second).toBe(false);
    expect(secondRan).toBe(false);
    await act(async () => { pending.resolve(); expect(await first).toBe(true); });
    expect(current.isModelSettingsBusy).toBe(false);
    await act(async () => {
      await expect(current.runModelSettingsOperation(async () => { throw new Error('save failed'); })).rejects.toThrow('save failed');
    });
    expect(current.isModelSettingsBusy).toBe(false);
    await act(async () => { expect(await current.runModelSettingsOperation(async () => {})).toBe(true); });
    await act(async () => {
      for (const provider of providers) requests![provider].resolve('');
      await Promise.all(providers.map(provider => requests![provider].promise));
    });
  });
});

// Exercise the real provider with delayed storage to reproduce overlapping saves.
describe('speaker settings persistence', () => {
  const saved = { ...DEFAULT_DIARIZATION_SETTINGS, showProvisionalLabels: false };

  async function mount() {
    savedDiarization = saved;
    await act(async () => { renderer = create(<ConfigProvider><ReadConfig /></ConfigProvider>); });
    expect(current.diarizationSettings).toEqual(saved);
  }

  for (const firstSucceeds of [false, true]) {
    test(`latest failure restores ${firstSucceeds ? 'the first saved edit' : 'the loaded settings'}`, async () => {
      const first = deferred();
      const second = deferred();
      const calls: DiarizationSettings[] = [];
      save = settings => { calls.push(settings); return calls.length === 1 ? first.promise : second.promise; };
      await mount();
      const edit1 = { ...saved, enabled: true };
      const edit2 = { ...edit1, showProvisionalLabels: true };
      let result1!: Promise<unknown>;
      let result2!: Promise<unknown>;
      await act(async () => {
        result1 = current.updateDiarizationSettings(edit1).catch(error => error);
        result2 = current.updateDiarizationSettings(edit2).catch(error => error);
      });
      expect(calls).toEqual([edit1]);
      expect(current.diarizationSettings).toEqual(edit2);
      await act(async () => {
        if (firstSucceeds) first.resolve(); else first.reject(new Error('first failed'));
        await result1;
      });
      expect(calls).toEqual([edit1, edit2]);
      expect(current.diarizationSettings).toEqual(edit2);
      await act(async () => { second.reject(new Error('second failed')); await result2; });
      expect(current.diarizationSettings).toEqual(firstSucceeds ? edit1 : saved);
    });
  }

  test('a queued save can succeed after an earlier failure', async () => {
    const first = deferred();
    let count = 0;
    save = () => ++count === 1 ? first.promise : Promise.resolve();
    await mount();
    const latest = { ...saved, enabled: true, showProvisionalLabels: true };
    await act(async () => {
      const failed = current.updateDiarizationSettings({ ...saved, enabled: true }).catch(error => error);
      const success = current.updateDiarizationSettings(latest);
      first.reject(new Error('first failed'));
      await Promise.all([failed, success]);
    });
    expect(current.diarizationSettings).toEqual(latest);
  });
});
