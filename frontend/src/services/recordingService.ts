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

const START_TIMEOUT_MS = 120000;

function withStartTimeout<T>(promise: Promise<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('Recording start timed out after 120s')), START_TIMEOUT_MS);
    promise.then(
      (value) => { clearTimeout(timer); resolve(value); },
      (err) => { clearTimeout(timer); reject(err); }
    );
  });
}

const onPayload = <T>(event: string, cb: (payload: T) => void): Promise<UnlistenFn> =>
  listen<T>(event, (e) => cb(e.payload));

export class RecordingService {
  isRecording = () => invoke<boolean>('is_recording');
  getRecordingState = () => invoke<RecordingState>('get_recording_state');
  getRecordingMeetingName = () => invoke<string | null>('get_recording_meeting_name');
  startRecording = () => withStartTimeout(invoke<void>('start_recording'));
  startRecordingWithDevices = (micDeviceName: string | null, systemDeviceName: string | null, meetingName: string) =>
    withStartTimeout(invoke<void>('start_recording_with_devices_and_meeting', { micDeviceName, systemDeviceName, meetingName }));
  stopRecording = (savePath: string) => invoke<StopOutcome>('stop_recording', { args: { save_path: savePath } });
  pauseRecording = () => invoke<void>('pause_recording');
  resumeRecording = () => invoke<void>('resume_recording');

  onRecordingStarted = (cb: (payload: RecordingStartedPayload) => void) => onPayload('recording-started', cb);
  onRecordingStarting = (cb: () => void) => listen('recording-starting', cb);
  onRecordingStopped = (cb: (payload: RecordingStoppedPayload) => void) => onPayload('recording-stopped', cb);
  onRecordingPaused = (cb: () => void) => listen('recording-paused', cb);
  onRecordingResumed = (cb: () => void) => listen('recording-resumed', cb);
  onChunkDropWarning = (cb: (warning: string) => void) => onPayload('chunk-drop-warning', cb);
  onSpeechDetected = (cb: () => void) => listen('speech-detected', cb);
  onMicDeviceSwitched = (cb: (payload: { device_name: string; device_label?: string }) => void) => onPayload('mic-device-switched', cb);
  onMicUnavailable = (cb: () => void) => listen('mic-unavailable', () => cb());
  onMicSwapFailed = (cb: (payload: { error: string; device_name: string; device_label?: string }) => void) => onPayload('mic-swap-failed', cb);
  onMicRecoveryExhausted = (cb: (payload: { device_name: string; device_label?: string }) => void) => onPayload('mic-recovery-exhausted', cb);
}

export const recordingService = new RecordingService();
