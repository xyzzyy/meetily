import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';

export type StopOutcome = 'stopped' | 'already_stopping' | 'not_active';

export interface RecordingState {
  is_recording: boolean;
  /** The recording that is active or being saved. */
  meeting_id: string | null;
  is_paused: boolean;
  is_active: boolean;
  recording_duration: number | null;
  active_duration: number | null;
}

export interface RecordingStartedPayload {
  meeting_id: string;
  message: string;
  folder_path?: string | null;
}

/** Sent once per stop, after the recording is saved or has failed to save. */
export interface RecordingStoppedPayload {
  meeting_id: string | null;
  meeting_name: string | null;
  folder_path: string | null;
  /** The meeting is in the database. */
  saved: boolean;
  segment_count: number;
  save_error: string | null;
  transcript_warning: string | null;
}

// Bound the start invoke: > ~40s Bluetooth mic cold-start and ~90s worst-case
// Windows device enumeration, but still finite so a hung native start settles
// the UI into ERROR instead of an eternal STARTING spinner.
const START_TIMEOUT_MS = 120000;

// ponytail: on timeout we only reject — no auto stop_recording. Calling stop
// against a stuck start could itself block; the ERROR state lets the user
// retry and the backend engine-lifecycle lock serializes that retry.
function withStartTimeout<T>(promise: Promise<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(
      () => reject(new Error('Recording start timed out after 120s')),
      START_TIMEOUT_MS
    );
    promise.then(
      (value) => { clearTimeout(timer); resolve(value); },
      (err) => { clearTimeout(timer); reject(err); }
    );
  });
}

export class RecordingService {
  async isRecording(): Promise<boolean> {
    return invoke<boolean>('is_recording');
  }

  async getRecordingState(): Promise<RecordingState> {
    return invoke<RecordingState>('get_recording_state');
  }

  async getRecordingMeetingName(): Promise<string | null> {
    return invoke<string | null>('get_recording_meeting_name');
  }

  /** Pass null for default mic/system device. */
  async startRecordingWithDevices(
    micDeviceName: string | null,
    systemDeviceName: string | null,
    meetingName: string
  ): Promise<void> {
    return withStartTimeout(invoke('start_recording_with_devices_and_meeting', {
      micDeviceName,
      systemDeviceName,
      meetingName
    }));
  }

  async onRecordingStarted(callback: (payload: RecordingStartedPayload) => void): Promise<UnlistenFn> {
    return listen<RecordingStartedPayload>('recording-started', (event) => {
      callback(event.payload);
    });
  }

  async onRecordingStarting(callback: () => void): Promise<UnlistenFn> {
    return listen('recording-starting', callback);
  }

  async onRecordingStopped(callback: (payload: RecordingStoppedPayload) => void): Promise<UnlistenFn> {
    return listen<RecordingStoppedPayload>('recording-stopped', (event) => {
      callback(event.payload);
    });
  }

  async onRecordingPaused(callback: () => void): Promise<UnlistenFn> {
    return listen('recording-paused', callback);
  }

  async onRecordingResumed(callback: () => void): Promise<UnlistenFn> {
    return listen('recording-resumed', callback);
  }

  /** Mid-recording microphone hot-swap succeeded. */
  async onMicDeviceSwitched(callback: (payload: { device_name: string; device_label?: string }) => void): Promise<UnlistenFn> {
    return listen<{ device_name: string; device_label?: string }>('mic-device-switched', (event) => {
      callback(event.payload);
    });
  }

  /** No usable microphone at recording start; recording proceeds with system audio only. */
  async onMicUnavailable(callback: () => void): Promise<UnlistenFn> {
    return listen('mic-unavailable', () => {
      callback();
    });
  }

  /** Mid-recording microphone hot-swap failed. */
  async onMicSwapFailed(callback: (payload: { error: string; device_name: string; device_label?: string }) => void): Promise<UnlistenFn> {
    return listen<{ error: string; device_name: string; device_label?: string }>('mic-swap-failed', (event) => {
      callback(event.payload);
    });
  }

  /** Mid-recording microphone recovery gave up after repeated failures. */
  async onMicRecoveryExhausted(callback: (payload: { device_name: string; device_label?: string }) => void): Promise<UnlistenFn> {
    return listen<{ device_name: string; device_label?: string }>('mic-recovery-exhausted', (event) => {
      callback(event.payload);
    });
  }
}

export const recordingService = new RecordingService();
