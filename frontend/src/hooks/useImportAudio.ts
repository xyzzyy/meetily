import { useState, useEffect, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';
import { applyPinnedSummaryLanguageToMeeting } from '@/lib/summary-language-preferences';
import { toast } from 'sonner';

export interface AudioFileInfo {
  path: string;
  filename: string;
  duration_seconds: number;
  size_bytes: number;
  format: string;
}

export interface ImportProgress {
  stage: string;
  progress_percentage: number;
  message: string;
}

export interface ImportResult {
  meeting_id: string;
  title: string;
  segments_count: number;
  duration_seconds: number;
}

export interface ImportError {
  error: string;
}

export type ImportStatus = 'idle' | 'validating' | 'processing' | 'complete' | 'error';

export interface UseImportAudioOptions {
  onComplete?: (result: ImportResult) => void;
  onError?: (error: string) => void;
}

export interface UseImportAudioReturn {
  status: ImportStatus;
  fileInfo: AudioFileInfo | null;
  progress: ImportProgress | null;
  error: string | null;
  isProcessing: boolean;
  isBusy: boolean;
  selectFile: () => Promise<AudioFileInfo | null>;
  validateFile: (path: string) => Promise<AudioFileInfo | null>;
  startImport: (sourcePath: string, title: string, language?: string | null, model?: string | null, provider?: string | null) => Promise<void>;
  cancelImport: () => Promise<void>;
  reset: () => void;
}

const formatErr = (err: unknown, fallback: string) =>
  typeof err === 'string' ? err : ((err as { message?: string })?.message || String(err) || fallback);

export function useImportAudio({ onComplete, onError }: UseImportAudioOptions = {}): UseImportAudioReturn {
  const [status, setStatus] = useState<ImportStatus>('idle');
  const [fileInfo, setFileInfo] = useState<AudioFileInfo | null>(null);
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [error, setError] = useState<string | null>(null);

  const onCompleteRef = useRef(onComplete);
  const onErrorRef = useRef(onError);
  useEffect(() => { onCompleteRef.current = onComplete; }, [onComplete]);
  useEffect(() => { onErrorRef.current = onError; }, [onError]);
  const isCancelledRef = useRef(false);

  useEffect(() => {
    let disposed = false;
    let unlisteners: UnlistenFn[] = [];

    Promise.all([
      listen<ImportProgress>('import-progress', (event) => {
        if (isCancelledRef.current) return;
        setProgress(event.payload);
        setStatus('processing');
      }),
      listen<ImportResult>('import-complete', async (event) => {
        if (isCancelledRef.current) return;
        setStatus('complete');
        setProgress(null);
        try {
          await applyPinnedSummaryLanguageToMeeting(event.payload.meeting_id);
        } catch (err) {
          console.warn('Failed to apply pinned summary language to imported meeting:', err);
          toast.warning('Could not apply default summary language', {
            description: 'The imported meeting was saved, but the default summary language was not applied.',
          });
        }
        onCompleteRef.current?.(event.payload);
      }),
      listen<ImportError>('import-error', (event) => {
        if (isCancelledRef.current) return;
        setStatus('error');
        setError(event.payload.error);
        onErrorRef.current?.(event.payload.error);
      }),
    ]).then((fns) => {
      if (disposed) fns.forEach((fn) => fn());
      else unlisteners = fns;
    });

    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
  }, []);

  const runValidation = useCallback(async (action: () => Promise<AudioFileInfo | null>): Promise<AudioFileInfo | null> => {
    setStatus('validating');
    setError(null);
    try {
      const result = await action();
      if (result) setFileInfo(result);
      setStatus('idle');
      return result;
    } catch (err) {
      const msg = formatErr(err, 'Failed to validate file');
      setStatus('error');
      setError(msg);
      onErrorRef.current?.(msg);
      return null;
    }
  }, []);

  const selectFile = useCallback(() => runValidation(() => invoke<AudioFileInfo | null>('select_and_validate_audio_command')), [runValidation]);
  const validateFile = useCallback((path: string) => runValidation(() => invoke<AudioFileInfo>('validate_audio_file_command', { path })), [runValidation]);

  const startImport = useCallback(async (sourcePath: string, title: string, language?: string | null, model?: string | null, provider?: string | null) => {
    isCancelledRef.current = false;
    setStatus('processing');
    setError(null);
    setProgress(null);
    try {
      await invoke('start_import_audio_command', {
        sourcePath, title, language: language || null, model: model || null, provider: provider || null,
      });
    } catch (err) {
      const msg = formatErr(err, 'Failed to start import');
      setStatus('error');
      setError(msg);
      onErrorRef.current?.(msg);
    }
  }, []);

  const cancelImport = useCallback(async () => {
    isCancelledRef.current = true;
    try {
      await invoke('cancel_import_command');
      setStatus('idle');
      setProgress(null);
    } catch (err) {
      console.error('Failed to cancel import:', err);
    }
  }, []);

  const reset = useCallback(() => {
    isCancelledRef.current = false;
    setStatus('idle');
    setFileInfo(null);
    setProgress(null);
    setError(null);
  }, []);

  return {
    status, fileInfo, progress, error,
    isProcessing: status === 'processing',
    isBusy: status === 'processing' || status === 'validating',
    selectFile, validateFile, startImport, cancelImport, reset,
  };
}
