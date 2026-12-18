import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { DEFAULT_DIARIZATION_SETTINGS } from '../../src/types/diarization';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalEvent = { ...await import('@tauri-apps/api/event') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
const originalVoices = { ...await import('../../src/components/RememberedVoices') };
type Status = { embeddingInstalled: boolean; installed: boolean; refinementSupported: boolean; installedModels: string[] };
let status: Promise<Status>;
let enabled = true;
const saved: string[] = [];
const downloads: string[] = [];
mock.module('@tauri-apps/api/core', () => ({ ...originalCore, invoke: (command: string, args?: { model: string }) => {
  if (command === 'download_diarization_model') downloads.push(args!.model);
  return status;
} }));
mock.module('@tauri-apps/api/event', () => ({ ...originalEvent, listen: async () => () => {} }));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({
  diarizationSettings: { ...DEFAULT_DIARIZATION_SETTINGS, enabled },
  isLoadingDiarizationSettings: false, updateDiarizationSettings: async ({ model }: { model: string }) => { saved.push(model); },
}) }));
mock.module('../../src/components/RememberedVoices', () => ({ RememberedVoices: () => null }));
const { SpeakerDiarizationSettings } = await import('../../src/components/SpeakerDiarizationSettings');
const { SettingsRow } = await import('../../src/components/settings/SettingsRow');
let renderer: ReactTestRenderer;
afterEach(() => { enabled = true; act(() => renderer?.unmount()); });
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/api/event', () => originalEvent);
  mock.module('../../src/contexts/ConfigContext', () => originalConfig);
  mock.module('../../src/components/RememberedVoices', () => originalVoices);
  mock.restore();
});
const row = (title: string) => renderer.root.findAllByType(SettingsRow).find(node => node.props.title === title)!;

for (const supported of [false, true]) {
  test(`post-call controls follow platform support (${supported}) without blocking live labels`, async () => {
    status = Promise.resolve({ installed: true, embeddingInstalled: true, installedModels: ['wespeaker'], refinementSupported: supported });
    await act(async () => { renderer = create(<SpeakerDiarizationSettings />); });
    expect(row('Run post-call refinement automatically').props.control.props.disabled).toBe(!supported);
    expect(row('Run post-call refinement automatically').props.control.props.checked).toBe(supported);
    expect(row('Show speaker labels during recording').props.control.props.disabled).toBe(false);
    expect(row('Enable speaker labels').props.control.props.disabled).toBe(false);
    expect(renderer.root.findAllByType('select')).toHaveLength(supported ? 1 : 0);
    if (!supported) expect(row('Run post-call refinement automatically').props.description).toContain('Apple Silicon');
  });
}

test('post-call controls stay disabled until the check completes', async () => {
  let resolve!: (value: Status) => void;
  status = new Promise(yes => { resolve = yes; });
  await act(async () => { renderer = create(<SpeakerDiarizationSettings />); });
  expect(row('Run post-call refinement automatically').props.control.props.disabled).toBe(true);
  await act(async () => { resolve({ installed: true, embeddingInstalled: true, installedModels: ['wespeaker'], refinementSupported: true }); });
  expect(row('Run post-call refinement automatically').props.control.props.disabled).toBe(false);
});

test('a failed capability check explains why post-call analysis is unavailable', async () => {
  status = Promise.reject(new Error('test status failure'));
  await act(async () => { renderer = create(<SpeakerDiarizationSettings />); });
  expect(row('Run post-call refinement automatically').props.control.props.disabled).toBe(true);
  expect(row('Run post-call refinement automatically').props.description).toContain('Could not check');
});

test('switches installed models immediately and downloads missing models only on request', async () => {
  status = Promise.resolve({ installed: true, embeddingInstalled: true, installedModels: ['wespeaker', 'pyannote'], refinementSupported: true });
  await act(async () => { renderer = create(<SpeakerDiarizationSettings />); });
  const select = renderer.root.findByType('select');
  expect(select.findAllByType('option').map(option => option.props.value))
    .toEqual(['wespeaker', 'nemotronInt8', 'nemotronFp16', 'pyannote']);
  await act(async () => select.props.onChange({ target: { value: 'pyannote' } }));
  await act(async () => select.props.onChange({ target: { value: 'nemotronInt8' } }));
  expect(saved).toEqual(['pyannote']);
  expect(downloads).toEqual([]);
  status = Promise.resolve({ installed: true, embeddingInstalled: true, installedModels: ['wespeaker', 'pyannote', 'nemotronInt8'], refinementSupported: true });
  await act(async () => row('Local speaker models').props.control.props.onClick());
  expect(downloads).toEqual(['nemotronInt8']);
  expect(saved).toEqual(['pyannote', 'nemotronInt8']);
});

test('an existing WeSpeaker installation can enable live labels before post-call models download', async () => {
  enabled = false;
  status = Promise.resolve({ installed: false, embeddingInstalled: true, installedModels: [], refinementSupported: true });
  await act(async () => { renderer = create(<SpeakerDiarizationSettings />); });
  expect(row('Enable speaker labels').props.control.props.disabled).toBe(false);
  expect(row('Local speaker models').props.control.props.children).toBe('Download model');
});
