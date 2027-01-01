import { afterEach, expect, mock, test } from 'bun:test';
import { createElement } from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const toastError = mock((_message: string) => {});
mock.module('sonner', () => ({ toast: { error: toastError, info: () => {}, dismiss: () => {} } }));
mock.module('../../src/components/ThemeSettings', () => ({ ThemeSettings: () => null }));
mock.module('../../src/components/ui/switch', () => ({
  Switch: (props: { checked: boolean; disabled?: boolean; onCheckedChange: (checked: boolean) => void }) =>
    createElement('switch-mock', props),
}));

type Config = {
  notificationSettings: any;
  storageLocations: any;
  isLoadingPreferences: boolean;
  loadPreferences: () => Promise<void>;
  updateNotificationSettings: (settings: any) => Promise<void>;
};
let config: Config;
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => config }));

const { PreferenceSettings } = await import('../../src/components/PreferenceSettings');
let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  toastError.mockClear();
});

const enabledSettings = {
  notification_preferences: { show_recording_started: true, show_recording_stopped: true },
};

test('an unavailable notification setting disables the toggle and explains why', async () => {
  config = {
    notificationSettings: null,
    storageLocations: { database: '/data', models: '/models', recordings: '/recordings' },
    isLoadingPreferences: false,
    loadPreferences: async () => {},
    updateNotificationSettings: async () => {},
  };
  await act(async () => { renderer = create(<PreferenceSettings />); });
  const toggle = renderer!.root.findByType('switch-mock' as any);
  expect(toggle.props.disabled).toBe(true);
  expect(JSON.stringify(renderer!.toJSON())).toContain('Could not load notification settings.');
});

test('a failed notification save keeps the saved toggle value and reports the error', async () => {
  const update = mock(async () => { throw new Error('save failed'); });
  config = {
    notificationSettings: enabledSettings,
    storageLocations: { database: '/data', models: '/models', recordings: '/recordings' },
    isLoadingPreferences: false,
    loadPreferences: async () => {},
    updateNotificationSettings: update,
  };
  await act(async () => { renderer = create(<PreferenceSettings />); });
  expect(renderer!.root.findByType('switch-mock' as any).props.checked).toBe(true);
  await act(async () => {
    renderer!.root.findByType('switch-mock' as any).props.onCheckedChange(false);
  });
  expect(update).toHaveBeenCalledTimes(1);
  expect(renderer!.root.findByType('switch-mock' as any).props.checked).toBe(true);
  expect(toastError).toHaveBeenCalled();
});
