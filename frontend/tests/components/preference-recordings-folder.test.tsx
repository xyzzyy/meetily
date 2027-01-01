import { afterEach, expect, mock, test } from 'bun:test';
import { createElement } from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const invoked: string[] = [];
mock.module('@tauri-apps/api/core', () => ({
  invoke: async (command: string) => {
    invoked.push(command);
    if (command === 'get_recording_preferences') return { save_folder: '/custom/recordings' };
    return undefined;
  },
}));
mock.module('../../src/components/ThemeSettings', () => ({ ThemeSettings: () => null }));
mock.module('../../src/components/ui/switch', () => ({
  Switch: (props: any) => createElement('switch-mock', props),
}));
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({
    notificationSettings: {
      notification_preferences: { show_recording_started: true, show_recording_stopped: true },
    },
    storageLocations: { database: '/data', models: '/models', recordings: '/default/recordings' },
    isLoadingPreferences: false,
    loadPreferences: async () => {},
    updateNotificationSettings: async () => {},
  }),
}));

const { PreferenceSettings } = await import('../../src/components/PreferenceSettings');
let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});

test('shows the configured recordings folder, not only the default folder', async () => {
  await act(async () => { renderer = create(<PreferenceSettings />); });
  await act(async () => {});
  const text = JSON.stringify(renderer!.toJSON());
  expect(text).toContain('/custom/recordings');
  expect(text).not.toContain('/default/recordings');
  const button = renderer!.root.findAllByType('button')[0];
  await act(async () => { await button.props.onClick(); });
  expect(invoked).toContain('open_recordings_folder');
});
