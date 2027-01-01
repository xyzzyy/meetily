import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { DEFAULT_DIARIZATION_SETTINGS } from '../../src/types/diarization';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalEvent = { ...await import('@tauri-apps/api/event') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
const originalVoices = { ...await import('../../src/components/RememberedVoices') };

type Status = { installedModels: string[]; embeddingInstalled: boolean; refinementSupported: boolean };
let current: Status;
let statusCalls = 0;
const handlers = new Map<string, (event: { payload: unknown }) => void>();

mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke: async (command: string) => {
    if (command === 'get_diarization_model_status') {
      statusCalls += 1;
      return current;
    }
    return undefined;
  },
}));
mock.module('@tauri-apps/api/event', () => ({
  ...originalEvent,
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    handlers.set(name, handler);
    return () => handlers.delete(name);
  },
}));
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({
    diarizationSettings: DEFAULT_DIARIZATION_SETTINGS,
    isLoadingDiarizationSettings: false,
    updateDiarizationSettings: async () => {},
  }),
}));
mock.module('../../src/components/RememberedVoices', () => ({ RememberedVoices: () => null }));

const { SpeakerDiarizationSettings } = await import('../../src/components/SpeakerDiarizationSettings');
const { SettingsRow } = await import('../../src/components/settings/SettingsRow');

let renderer: ReactTestRenderer;
afterEach(() => { handlers.clear(); act(() => renderer?.unmount()); });
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/api/event', () => originalEvent);
  mock.module('../../src/contexts/ConfigContext', () => originalConfig);
  mock.module('../../src/components/RememberedVoices', () => originalVoices);
  mock.restore();
});

const row = (title: string) => renderer.root.findAllByType(SettingsRow).find(node => node.props.title === title)!;

test('a finished model download refreshes the installed state', async () => {
  current = { installedModels: [], embeddingInstalled: false, refinementSupported: true };
  await act(async () => { renderer = create(<SpeakerDiarizationSettings />); });
  expect(row('Local speaker models').props.control.props.children).toBe('Download model');

  expect(handlers.has('diarization-model-download-finished')).toBe(true);
  current = { installedModels: ['wespeaker'], embeddingInstalled: true, refinementSupported: true };
  const callsBefore = statusCalls;
  await act(async () => {
    handlers.get('diarization-model-download-finished')!({ payload: { error: null } });
    await Promise.resolve();
    await Promise.resolve();
  });
  expect(statusCalls).toBeGreaterThan(callsBefore);
  expect(row('Local speaker models').props.control.props.children[1].props.children).toBe('Delete speaker models');
});
