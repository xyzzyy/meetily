import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';
import { TranscriptUpdate, Transcript, PaginatedTranscriptsResponse } from '@/types';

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
  // Copy and summary generation need the full meeting, including unloaded pages.
  async getAllTranscripts(meetingId: string): Promise<Transcript[]> {
    const read = (limit: number) => invoke<PaginatedTranscriptsResponse>(
      'api_get_meeting_transcripts', { meetingId, limit, offset: 0 },
    );
    const first = await read(1);
    if (first.total_count === 0) return [];
    if (first.total_count === first.transcripts.length) return first.transcripts;
    return (await read(first.total_count)).transcripts;
  }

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
