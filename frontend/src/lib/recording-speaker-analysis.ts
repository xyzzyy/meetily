import { invoke } from '@tauri-apps/api/core';

const pendingAnalysis = new Map<string, Promise<unknown>>();

/** Register before checking settings, so navigation cannot overtake startup. */
export function runRecordingSpeakerAnalysis<T>(meetingId: string, work: () => Promise<T>): Promise<T> {
  const task = Promise.resolve().then(work);
  pendingAnalysis.set(meetingId, task);
  const cleanup = () => { if (pendingAnalysis.get(meetingId) === task) pendingAnalysis.delete(meetingId); };
  void task.then(cleanup, cleanup);
  return task;
}

/** A reload loses the local promise, but the native analysis keeps its status. */
export function waitForRecordingSpeakerAnalysis(
  meetingId: string,
  signal: AbortSignal,
): Promise<'ready' | 'cancelled'> {
  return new Promise(resolve => {
    let finished = false;
    let statusFailures = 0;
    let confirmedActive = false;
    let pollTimer: ReturnType<typeof setTimeout> | undefined;
    const finish = (outcome: 'ready' | 'cancelled') => {
      if (finished) return;
      finished = true;
      clearTimeout(pollTimer);
      signal.removeEventListener('abort', cancelled);
      resolve(outcome);
    };
    const cancelled = () => finish('cancelled');
    if (signal.aborted) { finish('cancelled'); return; }
    signal.addEventListener('abort', cancelled, { once: true });
    const inspect = async () => {
      if (finished) return;
      const task = pendingAnalysis.get(meetingId);
      if (task) {
        try {
          await task;
        } catch (error) {
          console.warn('Speaker analysis did not complete; using the current transcript:', error);
        }
        finish('ready');
        return;
      }
      try {
        const state = await invoke<{ currentStatus: string } | null>('get_meeting_diarization_status', { meetingId });
        if (finished) return;
        if (state && ['processing', 'preparing_models', 'rebuilding_windows', 'transcribing_windows', 'saving'].includes(state.currentStatus)) {
          confirmedActive = true;
          pollTimer = setTimeout(() => { void inspect(); }, 1000);
        } else {
          finish('ready');
        }
      } catch (error) {
        // A confirmed analysis is never abandoned; Generate or leaving ends the wait.
        if (confirmedActive || statusFailures < 3) {
          statusFailures += 1;
          pollTimer = setTimeout(() => { void inspect(); }, 1000);
          return;
        }
        console.warn('Speaker analysis did not complete; using the current transcript:', error);
        finish('ready');
      }
    };
    void inspect();
  });
}
