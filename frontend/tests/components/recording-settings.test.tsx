import React from 'react';
import { afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
const originalState = { ...await import('../../src/contexts/RecordingStateContext') };
const originalDeviceSelection = { ...await import('../../src/components/DeviceSelection') };
const originalSwitch = { ...await import('../../src/components/ui/switch') };
const originalSonner = { ...await import('sonner') };

let saved: Array<{ micDevice: string | null; systemDevice: string | null }> = [];
let failSave = false;
const preferences = {
  device_selection_version: [1, 1] as [number, number],
  save_folder: '/recordings',
  auto_save: true,
  file_format: 'mp4',
  preferred_mic_device: 'mic-1',
  preferred_system_device: null,
};

mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke: async (command: string) => {
    if (command === 'get_recording_preferences') return preferences;
    if (command === 'set_recording_preferences') {
      if (failSave) throw new Error('disk full');
      return undefined;
    }
    if (command === 'open_recordings_folder') return undefined;
    return undefined;
  },
}));
mock.module('@tauri-apps/plugin-store', () => ({
  Store: {
    load: async () => ({
      get: async () => true,
      set: async () => { if (failSave) throw new Error('disk full'); },
      save: async () => {},
    }),
  },
}));
mock.module('../../src/contexts/ConfigContext', () => ({
  ...originalConfig,
  useConfig: () => ({ setSelectedDevices: (devices: { micDevice: string | null; systemDevice: string | null }) => saved.push(devices) }),
}));
mock.module('../../src/contexts/RecordingStateContext', () => ({
  ...originalState,
  useRecordingState: () => ({ isRecording: false }),
}));
mock.module('../../src/components/DeviceSelection', () => ({
  ...originalDeviceSelection,
  DeviceSelection: ({ onDeviceChange }: { onDeviceChange: (devices: { micDevice: string | null; systemDevice: string | null }) => void }) =>
    React.createElement('button', {
      type: 'button',
      'data-testid': 'change-devices',
      onClick: () => onDeviceChange({ micDevice: 'mic-2', systemDevice: null }),
    }),
}));
mock.module('../../src/components/ui/switch', () => ({
  ...originalSwitch,
  Switch: ({ checked, onCheckedChange, disabled }: { checked: boolean; onCheckedChange: (value: boolean) => void; disabled?: boolean }) =>
    React.createElement('button', {
      type: 'button',
      role: 'switch',
      'aria-checked': checked,
      disabled,
      onClick: () => onCheckedChange(!checked),
    }),
}));
mock.module('sonner', () => ({ ...originalSonner, toast: Object.assign(() => {}, { success: () => {}, error: () => {} }) }));

const { RecordingSettings } = await import('../../src/components/RecordingSettings');
let renderer: ReactTestRenderer | undefined;
afterEach(() => { act(() => renderer?.unmount()); renderer = undefined; saved = []; failSave = false; });

const mount = async () => {
  await act(async () => { renderer = create(React.createElement(RecordingSettings)); });
  await act(async () => {});
  return renderer!;
};
const switches = (view: ReactTestRenderer) => view.root.findAllByProps({ role: 'switch' });

test('a failed auto-save preference keeps the switch where it was', async () => {
  failSave = true;
  const view = await mount();
  expect(switches(view)[0].props['aria-checked']).toBe(true);
  await act(async () => { switches(view)[0].props.onClick(); });
  expect(switches(view)[0].props['aria-checked']).toBe(true);
});

test('a failed device save reverts the shown and in-memory devices', async () => {
  failSave = true;
  const view = await mount();
  await act(async () => { view.root.findByProps({ 'data-testid': 'change-devices' }).props.onClick(); });
  expect(saved.at(-1)).toEqual({ micDevice: 'mic-1', systemDevice: null });
});

test('a failed notification save keeps the switch where it was', async () => {
  failSave = true;
  const view = await mount();
  const notification = () => switches(view)[1];
  expect(notification().props['aria-checked']).toBe(true);
  await act(async () => { notification().props.onClick(); });
  expect(notification().props['aria-checked']).toBe(true);
});
