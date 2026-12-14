import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';
import { TranscriptUpdate, Transcript } from '@/types';

export interface TranscriptionStatus {
  chunks_in_queue: number;
  is_processing: boolean;
  last_activity_ms: number;
}

export interface TranscriptionErrorPayload {
  error: string;
  userMessage: string;
  actionable: boolean;
  phase: 'startup' | 'active';
}

export interface ModelDownloadCompletePayload {
  modelName: string;
}

export class TranscriptService {
  getTranscriptHistory = () => invoke<Transcript[]>('get_transcript_history');
  getTranscriptionStatus = () => invoke<TranscriptionStatus>('get_transcription_status');

  onTranscriptUpdate = (cb: (update: TranscriptUpdate) => void): Promise<UnlistenFn> =>
    listen<TranscriptUpdate>('transcript-update', (e) => cb(e.payload));
  onTranscriptionComplete = (cb: () => void): Promise<UnlistenFn> =>
    listen('transcription-complete', cb);
  onTranscriptionError = (cb: (error: TranscriptionErrorPayload) => void): Promise<UnlistenFn> =>
    listen<TranscriptionErrorPayload>('transcription-error', (e) => cb(e.payload));
  onTranscriptError = (cb: (error: string) => void): Promise<UnlistenFn> =>
    listen<string>('transcript-error', (e) => cb(e.payload));
  onModelDownloadComplete = (cb: (modelName: string) => void): Promise<UnlistenFn> =>
    listen<ModelDownloadCompletePayload>('model-download-complete', (e) => cb(e.payload.modelName));
  onParakeetModelDownloadComplete = (cb: (modelName: string) => void): Promise<UnlistenFn> =>
    listen<ModelDownloadCompletePayload>('parakeet-model-download-complete', (e) => cb(e.payload.modelName));
}

export const transcriptService = new TranscriptService();
