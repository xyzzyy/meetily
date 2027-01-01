import { afterAll, expect, mock, test } from 'bun:test';

const originalEvent = { ...await import('@tauri-apps/api/event') };
const listeners = new Map();
mock.module('@tauri-apps/api/event', () => ({
  ...originalEvent,
  listen: async (event, handler) => {
    listeners.set(event, handler);
    return () => listeners.delete(event);
  },
}));
const { RecordingService } = await import('../../src/services/recordingService');

afterAll(() => {
  mock.module('@tauri-apps/api/event', () => originalEvent);
});

test('onRecordingStarted passes the event payload, including the recording folder', async () => {
  const received = [];
  await new RecordingService().onRecordingStarted(payload => received.push(payload));
  listeners.get('recording-started')({ payload: { message: 'started', folder_path: '/recordings/Meeting' } });

  expect(received).toEqual([{ message: 'started', folder_path: '/recordings/Meeting' }]);
});
