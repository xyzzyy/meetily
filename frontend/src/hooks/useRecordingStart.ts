import { useState, useEffect, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import { useConfig } from '@/contexts/ConfigContext';
import { useRecordingState, RecordingStatus } from '@/contexts/RecordingStateContext';
import { recordingService } from '@/services/recordingService';
import { showRecordingNotification } from '@/lib/recordingNotification';
import {
  getProviderCommands,
  hasDownloadingModel,
  type ModelWithStatus,
} from '@/lib/transcription-model-readiness';
import { toast } from 'sonner';

const TRANSCRIPTION_RUNTIME_START_ERROR_CODE = 'TRANSCRIPTION_RUNTIME_INITIALIZATION_FAILED';
const TRANSCRIPTION_RUNTIME_USER_MESSAGE = 'Speech recognition could not initialize. Restart Meetily. If the problem continues, repair or reinstall the app.';

const isTranscriptionRuntimeStartError = (error: unknown) =>
  String(error) === TRANSCRIPTION_RUNTIME_START_ERROR_CODE;

interface UseRecordingStartReturn {
  handleRecordingStart: () => Promise<void>;
  isAutoStarting: boolean;
}

interface TranscriptConfig {
  provider?: string;
}

/**
 * Custom hook for managing recording start lifecycle.
 * Handles both manual start (button click) and auto-start (from sidebar navigation).
 *
 * Features:
 * - Meeting title generation (format: Meeting DD_MM_YY_HH_MM_SS)
 * - Transcript clearing on start
 * - Recording notification display
 * - Auto-start from sidebar via sessionStorage flag
 */
export function useRecordingStart(
  isRecording: boolean,
  setIsRecording: (value: boolean) => void,
  showModal?: (name: 'modelSelector', message?: string) => void
): UseRecordingStartReturn {
  const [isAutoStarting, setIsAutoStarting] = useState(false);

  // Synchronous latch: a rapid double-click re-enters handleRecordingStart
  // before any state update lands, so an async/state guard can't stop it.
  const isStartingRef = useRef(false);

  const { clearTranscripts, setMeetingTitle } = useTranscripts();
  const { setIsMeetingActive } = useSidebar();
  const { selectedDevices } = useConfig();
  const { setStatus } = useRecordingState();

  // Generate meeting title with timestamp
  const generateMeetingTitle = useCallback(() => {
    const now = new Date();
    const day = String(now.getDate()).padStart(2, '0');
    const month = String(now.getMonth() + 1).padStart(2, '0');
    const year = String(now.getFullYear()).slice(-2);
    const hours = String(now.getHours()).padStart(2, '0');
    const minutes = String(now.getMinutes()).padStart(2, '0');
    const seconds = String(now.getSeconds()).padStart(2, '0');
    return `Meeting ${day}_${month}_${year}_${hours}_${minutes}_${seconds}`;
  }, []);

  const getTranscriptionProvider = useCallback(async (): Promise<string> => {
    const config = await invoke<TranscriptConfig | null>('api_get_transcript_config');
    if (!config?.provider) {
      throw new Error('No transcription model is configured. Select one in Settings.');
    }
    return config.provider;
  }, []);

  // Check the selected local transcription provider, not a hardcoded engine.
  const checkTranscriptionModelReady = useCallback(async (): Promise<boolean> => {
    let provider: string;
    try {
      provider = await getTranscriptionProvider();
    } catch (error) {
      // Don't guess a provider (and check the wrong model) here. The Rust
      // recorder re-reads the same config and surfaces the real error.
      console.error('Failed to load transcription provider:', error);
      return true;
    }

    try {
      const commands = getProviderCommands(provider);

      if (commands) {
        await invoke(commands.initialize);
        return await invoke<boolean>(commands.hasAvailableModels);
      }

      console.error(`Unsupported transcription provider: ${provider}`);
      return false;
    } catch (error) {
      console.error('Failed to check transcription model status:', error);
      return false;
    }
  }, [getTranscriptionProvider]);

  // Check download status for the selected local transcription provider.
  const checkIfModelDownloading = useCallback(async (): Promise<boolean> => {
    try {
      const provider = await getTranscriptionProvider();
      const commands = getProviderCommands(provider);
      if (!commands) return false;

      const models = await invoke<ModelWithStatus[]>(commands.getAvailableModels);
      return hasDownloadingModel(models);
    } catch (error) {
      console.error('Failed to check model download status:', error);
      return false; // Default to not downloading (will show error + modal)
    }
  }, [getTranscriptionProvider]);

  // The Rust recording command validates the same provider again before capture.
  const checkModelReady = checkTranscriptionModelReady;

  // Shared recording start flow used by button click, sidebar trigger, and post-navigation auto-start.
  const executeRecordingStart = useCallback(async (rethrowOnError: boolean) => {
    const modelReady = await checkModelReady();
    if (!modelReady) {
      const isDownloading = await checkIfModelDownloading();
      if (isDownloading) {
        toast.info('Model download in progress', {
          description: 'Please wait for the transcription model to finish downloading before recording.',
          duration: 5000,
        });
      } else {
        toast.error('Transcription model not ready', {
          description: 'Please download a transcription model before recording.',
          duration: 5000,
        });
        showModal?.('modelSelector', 'Transcription model setup required');
      }
      setStatus(RecordingStatus.IDLE);
      return;
    }

    const generatedTitle = generateMeetingTitle();
    setMeetingTitle(generatedTitle);
    setStatus(RecordingStatus.STARTING, 'Initializing recording...');

    try {
      await recordingService.startRecordingWithDevices(
        selectedDevices?.micDevice || null,
        selectedDevices?.systemDevice || null,
        generatedTitle
      );

      setIsRecording(true);
      clearTranscripts();
      setIsMeetingActive(true);
      await showRecordingNotification();
    } catch (error) {
      console.error('Failed to start recording:', error);
      const errorMsg = error instanceof Error ? error.message : String(error);

      // A racing second start that lost to a live recording must not clobber
      // the running recording's state or leave STARTING latched.
      if (errorMsg.includes('already in progress')) {
        setStatus(RecordingStatus.RECORDING);
        return;
      }

      const isRuntimeError = isTranscriptionRuntimeStartError(error);
      if (rethrowOnError && errorMsg.includes('Recording start timed out')) {
        toast.error('Recording start timed out — please try again');
      }

      setStatus(RecordingStatus.ERROR, isRuntimeError
        ? TRANSCRIPTION_RUNTIME_USER_MESSAGE
        : errorMsg);
      if (rethrowOnError) {
        setIsRecording(false);
        if (isRuntimeError) return;
        // Re-throw so RecordingControls can handle device-specific errors
        throw error;
      }
      if (!isRuntimeError) {
        alert(`Failed to start recording.\n\n${errorMsg}`);
      }
    }
  }, [generateMeetingTitle, setMeetingTitle, setIsRecording, clearTranscripts, setIsMeetingActive, checkModelReady, checkIfModelDownloading, selectedDevices, showModal, setStatus]);

  // Handle manual recording start (from button click)
  const handleRecordingStart = useCallback(async () => {
    if (isStartingRef.current) return;
    isStartingRef.current = true;
    try {
      await executeRecordingStart(true);
    } finally {
      isStartingRef.current = false;
    }
  }, [executeRecordingStart]);

  const startAutoRecording = useCallback(async () => {
    if (isStartingRef.current || isRecording || isAutoStarting) return;
    isStartingRef.current = true;
    setIsAutoStarting(true);
    try {
      await executeRecordingStart(false);
    } finally {
      setIsAutoStarting(false);
      isStartingRef.current = false;
    }
  }, [executeRecordingStart, isRecording, isAutoStarting]);

  // Check for autoStartRecording flag and start recording automatically
  useEffect(() => {
    if (typeof window === 'undefined') return;
    if (sessionStorage.getItem('autoStartRecording') === 'true' && !isRecording && !isAutoStarting) {
      sessionStorage.removeItem('autoStartRecording');
      void startAutoRecording();
    }
  }, [isRecording, isAutoStarting, startAutoRecording]);

  // Listen for direct recording trigger from sidebar when already on home page
  useEffect(() => {
    const handleDirectStart = () => { void startAutoRecording(); };
    window.addEventListener('start-recording-from-sidebar', handleDirectStart);
    return () => window.removeEventListener('start-recording-from-sidebar', handleDirectStart);
  }, [startAutoRecording]);

  return {
    handleRecordingStart,
    isAutoStarting,
  };
}
