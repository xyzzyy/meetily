import { afterAll, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';
const originalCore = { ...await import('@tauri-apps/api/core') };
const originalEvents = { ...await import('@tauri-apps/api/event') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/api/event', () => originalEvents);
});
let backendActive = false;
const handlers = new Map<string, (event: { payload: any }) => void>();
mock.module('@tauri-apps/api/core', () => ({ invoke: async () => ({
  is_recording: backendActive, is_paused: false, is_active: backendActive,
  recording_duration: null, active_duration: null,
}) }));
mock.module('@tauri-apps/api/event', () => ({ listen: async (name: string, handler: any) => {
  handlers.set(name, handler);
  return () => { handlers.delete(name); };
} }));
const { RecordingStateProvider, useRecordingState, RecordingStatus } = await import('../../src/contexts/RecordingStateContext');
for (const recovered of [false, true]) {
test(`the status follows the stop stages that Rust reports, recovered=${recovered}`, async () => {
  backendActive = recovered;
  let state: ReturnType<typeof useRecordingState>;
  function Status() { state = useRecordingState(); return <span>{state.status}</span>; }
  let view: ReturnType<typeof create>;
  const emit = (name: string, payload: object) => act(async () => { handlers.get(name)!({ payload }); });
  try {
    await act(async () => { view = create(<RecordingStateProvider><Status /></RecordingStateProvider>); });
    if (!recovered) {
      backendActive = true;
      await emit('recording-started', {});
    }
    for (const [stage, status] of [
      ['stopping_audio', RecordingStatus.STOPPING],
      ['processing_transcripts', RecordingStatus.PROCESSING_TRANSCRIPTS],
      ['unloading_model', RecordingStatus.PROCESSING_TRANSCRIPTS],
      ['finalizing', RecordingStatus.SAVING],
      ['complete', RecordingStatus.SAVING],
    ] as const) {
      await emit('recording-shutdown-progress', { stage, message: stage });
      expect(state!.status).toBe(status);
      expect(state!.isRecording).toBe(true);
    }
    await emit('recording-stopped', { saved: true, save_error: null });
    expect(state!).toMatchObject({ status: RecordingStatus.IDLE, isRecording: false });
    await emit('recording-stopped', { saved: false, save_error: 'Disk full' });
    expect(state!).toMatchObject({ status: RecordingStatus.ERROR, statusMessage: 'Disk full' });
  } finally {
    await act(async () => { view!.unmount(); });
  }
  expect(handlers.has('recording-shutdown-progress')).toBe(false);
});
}
