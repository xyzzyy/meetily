import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const toastSuccess = mock(() => {});
const toastError = mock(() => {});
const setSelectedDevices = mock(() => {});
let prefs = {
  save_folder: '/tmp/recordings',
  auto_save: true,
  file_format: 'mp4',
  device_selection_version: [1, 1] as [number, number],
  preferred_mic_device: null as string | null,
  preferred_system_device: null as string | null,
};
let failSave = false;

const originals = await Promise.all([
  '@tauri-apps/api/core',
  '@tauri-apps/plugin-store',
  'sonner',
  'lucide-react',
  '../../src/components/ui/switch',
  '../../src/components/DeviceSelection',
  '../../src/contexts/RecordingStateContext',
  '../../src/contexts/ConfigContext',
].map(async path => [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

mock.module('@tauri-apps/api/core', () => ({
  invoke: mock(async (command: string, args?: any) => {
    if (command === 'get_recording_preferences') return prefs;
    if (command === 'set_recording_preferences') {
      if (failSave) throw new Error('disk full');
      prefs = { ...prefs, ...args.preferences };
      return undefined;
    }
    if (command === 'get_default_recordings_folder_path') return '/tmp/recordings';
    return undefined;
  }),
}));
mock.module('@tauri-apps/plugin-store', () => ({
  Store: { load: async () => ({ get: async () => true, set: async () => {}, save: async () => {} }) },
}));
mock.module('sonner', () => ({ toast: { success: toastSuccess, error: toastError } }));
mock.module('lucide-react', () => ({ FolderOpen: () => null }));
mock.module('../../src/components/ui/switch', () => ({
  Switch: ({ checked, onCheckedChange, disabled }: any) => (
    <input
      type="checkbox"
      checked={checked}
      disabled={disabled}
      onChange={event => onCheckedChange(event.target.checked)}
    />
  ),
}));
mock.module('../../src/components/DeviceSelection', () => ({ DeviceSelection: () => null }));
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: false }) }));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({ setSelectedDevices }) }));

const { RecordingSettings } = await import('../../src/components/RecordingSettings');
let renderer: ReactTestRenderer | undefined;
const flush = () => act(async () => { await new Promise(resolve => setImmediate(resolve)); });
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  toastSuccess.mockClear();
  toastError.mockClear();
  prefs = { ...prefs, auto_save: true };
  failSave = false;
});

test('toggling audio saving reports the saving preference, not the devices', async () => {
  await act(async () => { renderer = create(<RecordingSettings />); });
  await flush();
  const saveToggle = renderer!.root.findAllByType('input')[0];
  await act(async () => { saveToggle.props.onChange({ target: { checked: false } }); });
  await flush();
  expect(toastSuccess).toHaveBeenCalledWith('Audio recording saving disabled');
  expect(toastSuccess).not.toHaveBeenCalledWith('Device preferences saved', expect.anything());
});

test('a failed audio saving save shows the saving error', async () => {
  failSave = true;
  await act(async () => { renderer = create(<RecordingSettings />); });
  await flush();
  const saveToggle = renderer!.root.findAllByType('input')[0];
  await act(async () => { saveToggle.props.onChange({ target: { checked: false } }); });
  await flush();
  expect(toastError).toHaveBeenCalledWith('Failed to save audio recording preference', {
    description: 'disk full',
  });
});
