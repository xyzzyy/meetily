import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { DEFAULT_DIARIZATION_SETTINGS } from '../../src/types/diarization';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalEvent = { ...await import('@tauri-apps/api/event') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
const originalVoices = { ...await import('../../src/components/RememberedVoices') };
type Status = { embeddingInstalled: boolean; installed: boolean; refinementSupported: boolean; installedModels: string[] };
let status: Status;
const handlers = new Map<string, (event: any) => void>();
mock.module('@tauri-apps/api/core', () => ({ ...originalCore, invoke: (command: string) => {
  if (command === 'get_diarization_model_status') return Promise.resolve(status);
  return Promise.resolve();
} }));
mock.module('@tauri-apps/api/event', () => ({ ...originalEvent, listen: async (name: string, handler: (event: any) => void) => {
  handlers.set(name, handler);
  return () => { handlers.delete(name); };
} }));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({
  diarizationSettings: DEFAULT_DIARIZATION_SETTINGS,
  isLoadingDiarizationSettings: false, updateDiarizationSettings: async () => {},
}) }));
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

test('a finished speaker model download refreshes the installed state', async () => {
  status = { installed: false, embeddingInstalled: false, installedModels: [], refinementSupported: true };
  await act(async () => { renderer = create(<SpeakerDiarizationSettings />); });
  expect(row('Local speaker models').props.control.props.children).toBe('Download model');

  status = { installed: true, embeddingInstalled: true, installedModels: ['wespeaker'], refinementSupported: true };
  await act(async () => {
    handlers.get('diarization-model-download-finished')!({ payload: {} });
  });
  expect(row('Local speaker models').props.control.props.children).not.toBe('Download model');
  expect(row('Enable speaker labels').props.control.props.disabled).toBe(false);
});
