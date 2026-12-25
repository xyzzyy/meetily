import { useState, useEffect, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { applyPinnedSummaryLanguageToMeeting } from '@/lib/summary-language-preferences';
import { toast } from 'sonner';
import { useTauriEvent } from './useTauriEvent';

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

export interface ImportWarning {
  warning: string;
  details?: string | null;
}

function formatImportError(err: unknown, fallback: string): string {
  return typeof err === 'string' ? err : (err instanceof Error ? err.message : String(err) || fallback);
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
  startImport: (
    sourcePath: string,
    title: string,
    language?: string | null,
    model?: string | null,
    provider?: string | null
  ) => Promise<void>;
  cancelImport: () => Promise<void>;
  reset: () => void;
}

export function useImportAudio({
  onComplete,
  onError,
}: UseImportAudioOptions = {}): UseImportAudioReturn {
  const [status, setStatus] = useState<ImportStatus>('idle');
  const [fileInfo, setFileInfo] = useState<AudioFileInfo | null>(null);
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Stable refs for callbacks to avoid listener re-registration on every render
  const onCompleteRef = useRef(onComplete);
  const onErrorRef = useRef(onError);
  useEffect(() => { onCompleteRef.current = onComplete; }, [onComplete]);
  useEffect(() => { onErrorRef.current = onError; }, [onError]);

  // Cancellation guard: prevents late events from updating state after cancel
  const isCancelledRef = useRef(false);

  useTauriEvent<ImportProgress>('import-progress', (event) => {
    if (isCancelledRef.current) return;
    setProgress(event.payload);
    setStatus('processing');
  });

  useTauriEvent<ImportResult>('import-complete', async (event) => {
    if (isCancelledRef.current) return;

    setStatus('complete');
    setProgress(null);
    try {
      await applyPinnedSummaryLanguageToMeeting(event.payload.meeting_id);
    } catch (error) {
      console.warn('Failed to apply pinned summary language to imported meeting:', error);
      toast.warning('Could not apply default summary language', {
        description: 'The imported meeting was saved, but the default summary language was not applied.',
      });
    }
    onCompleteRef.current?.(event.payload);
  });

  useTauriEvent<ImportError>('import-error', (event) => {
    if (isCancelledRef.current) return;

    setStatus('error');
    setError(event.payload.error);
    onErrorRef.current?.(event.payload.error);
  });

  useTauriEvent<ImportWarning>('import-warning', (event) => {
    if (isCancelledRef.current) return;

    toast.warning(event.payload.warning, {
      description: event.payload.details ?? undefined,
      duration: 8000,
    });
  });

  const runValidation = useCallback(async (
    request: () => Promise<AudioFileInfo | null>
  ): Promise<AudioFileInfo | null> => {
    setStatus('validating');
    setError(null);

    try {
      const result = await request();
      if (result) {
        setFileInfo(result);
      }
      setStatus('idle');
      return result;
    } catch (err: unknown) {
      setStatus('error');
      const errorMsg = formatImportError(err, 'Failed to validate file');
      setError(errorMsg);
      onErrorRef.current?.(errorMsg);
      return null;
    }
  }, []);

  const selectFile = useCallback(
    () => runValidation(() => invoke<AudioFileInfo | null>('select_and_validate_audio_command')),
    [runValidation]
  );

  const validateFile = useCallback(
    (path: string) => runValidation(() => invoke<AudioFileInfo>('validate_audio_file_command', { path })),
    [runValidation]
  );

  const startImport = useCallback(
    async (
      sourcePath: string,
      title: string,
      language?: string | null,
      model?: string | null,
      provider?: string | null
    ) => {
      isCancelledRef.current = false;
      setStatus('processing');
      setError(null);
      setProgress(null);

      try {
        await invoke('start_import_audio_command', {
          sourcePath,
          title,
          language: language || null,
          model: model || null,
          provider: provider || null,
        });
      } catch (err: unknown) {
        setStatus('error');
        const errorMsg = formatImportError(err, 'Failed to start import');
        setError(errorMsg);
        onErrorRef.current?.(errorMsg);
      }
    },
    []
  );

  // Cancel ongoing import
  const cancelImport = useCallback(async () => {
    isCancelledRef.current = true;
    try {
      await invoke('cancel_import_command');
      setStatus('idle');
      setProgress(null);
    } catch (err: any) {
      console.error('Failed to cancel import:', err);
    }
  }, []);

  // Reset all state
  const reset = useCallback(() => {
    isCancelledRef.current = false;
    setStatus('idle');
    setFileInfo(null);
    setProgress(null);
    setError(null);
  }, []);

  return {
    status,
    fileInfo,
    progress,
    error,
    isProcessing: status === 'processing',
    isBusy: status === 'processing' || status === 'validating',
    selectFile,
    validateFile,
    startImport,
    cancelImport,
    reset,
  };
}
