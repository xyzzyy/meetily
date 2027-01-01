import { afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

let toastOptions: any;
const toastInfo = mock((_message: string, options: any) => {
  toastOptions = options;
  return 'recording-toast';
});
const dismiss = mock(() => {});
mock.module('sonner', () => ({ toast: { info: toastInfo, dismiss } }));

const set = mock(async (_key: string, _value: boolean) => {});
const save = mock(async () => {});
const get = mock(async (_key: string) => true);
const load = mock(async (_file: string) => ({ get, set, save }));
mock.module('@tauri-apps/plugin-store', () => ({ Store: { load } }));

const { showRecordingNotification } = await import('../../src/lib/recordingNotification');
let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  set.mockClear();
  save.mockClear();
  toastInfo.mockClear();
});

async function checkDontShowAgain() {
  await showRecordingNotification();
  await act(async () => { renderer = create(toastOptions.description); });
  const checkbox = renderer!.root.findByType('input');
  await act(async () => { checkbox.props.onChange({ target: { checked: true } }); });
}

test('checking "Don\'t show this again" persists when the toast is dismissed', async () => {
  await checkDontShowAgain();
  await act(async () => { await toastOptions.onDismiss?.(); });
  expect(set).toHaveBeenCalledWith('show_recording_notification', false);
  expect(save).toHaveBeenCalled();
});

test('checking "Don\'t show this again" persists when the toast auto-closes', async () => {
  await checkDontShowAgain();
  await act(async () => { await toastOptions.onAutoClose?.(); });
  expect(set).toHaveBeenCalledWith('show_recording_notification', false);
  expect(save).toHaveBeenCalled();
});
