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
const TRANSCRIPTION_RUNTIME_USER_MESSAGE =
  'Speech recognition could not initialize. Restart Meetily. If the problem continues, repair or reinstall the app.';

const pad2 = (value: number) => String(value).padStart(2, '0');

const generateMeetingTitle = () => {
  const now = new Date();
  return `Meeting ${pad2(now.getDate())}_${pad2(now.getMonth() + 1)}_${String(now.getFullYear()).slice(-2)}_${pad2(now.getHours())}_${pad2(now.getMinutes())}_${pad2(now.getSeconds())}`;
};

export function useRecordingStart(
  isRecording: boolean,
  setIsRecording: (value: boolean) => void,
  showModal?: (name: 'modelSelector', message?: string) => void
) {
  const [isAutoStarting, setIsAutoStarting] = useState(false);
  const isStartingRef = useRef(false);

  const { clearTranscripts, setMeetingTitle } = useTranscripts();
  const { setIsMeetingActive } = useSidebar();
  const { selectedDevices } = useConfig();
  const { setStatus } = useRecordingState();

  const checkModelReadiness = useCallback(async (): Promise<'ready' | 'downloading' | 'missing'> => {
    let provider: string;
    try {
      const config = await invoke<{ provider?: string } | null>('api_get_transcript_config');
      if (!config?.provider) throw new Error('No transcription model is configured.');
      provider = config.provider;
    } catch (error) {
      // Let the Rust recorder surface the authoritative config error.
      console.error('Failed to load transcription provider:', error);
      return 'ready';
    }

    const commands = getProviderCommands(provider);
    if (!commands) {
      console.error(`Unsupported transcription provider: ${provider}`);
      return 'missing';
    }

    try {
      await invoke(commands.initialize);
      if (await invoke<boolean>(commands.hasAvailableModels)) return 'ready';
    } catch (error) {
      console.error('Failed to check transcription model status:', error);
    }

    try {
      const models = await invoke<ModelWithStatus[]>(commands.getAvailableModels);
      return hasDownloadingModel(models) ? 'downloading' : 'missing';
    } catch (error) {
      console.error('Failed to check model download status:', error);
      return 'missing';
    }
  }, []);

  const executeRecordingStart = useCallback(async (rethrowOnError: boolean) => {
    const readiness = await checkModelReadiness();
    if (readiness !== 'ready') {
      if (readiness === 'downloading') {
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

    const title = generateMeetingTitle();
    setMeetingTitle(title);
    setStatus(RecordingStatus.STARTING, 'Initializing recording...');

    try {
      await recordingService.startRecordingWithDevices(
        selectedDevices?.micDevice || null,
        selectedDevices?.systemDevice || null,
        title
      );
      setIsRecording(true);
      clearTranscripts();
      setIsMeetingActive(true);
      await showRecordingNotification();
    } catch (error) {
      console.error('Failed to start recording:', error);
      const errorMsg = error instanceof Error ? error.message : String(error);
      if (errorMsg.includes('already in progress')) {
        setStatus(RecordingStatus.RECORDING);
        return;
      }

      const isRuntimeError = String(error) === TRANSCRIPTION_RUNTIME_START_ERROR_CODE;
      if (rethrowOnError && errorMsg.includes('Recording start timed out')) {
        toast.error('Recording start timed out — please try again');
      }

      setStatus(RecordingStatus.ERROR, isRuntimeError ? TRANSCRIPTION_RUNTIME_USER_MESSAGE : errorMsg);
      if (rethrowOnError) {
        setIsRecording(false);
        if (isRuntimeError) return;
        throw error;
      }
      if (!isRuntimeError) alert(`Failed to start recording.\n\n${errorMsg}`);
    }
  }, [checkModelReadiness, setMeetingTitle, setIsRecording, clearTranscripts, setIsMeetingActive, selectedDevices, showModal, setStatus]);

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

  useEffect(() => {
    if (typeof window === 'undefined') return;
    if (sessionStorage.getItem('autoStartRecording') === 'true' && !isRecording && !isAutoStarting) {
      sessionStorage.removeItem('autoStartRecording');
      void startAutoRecording();
    }
  }, [isRecording, isAutoStarting, startAutoRecording]);

  useEffect(() => {
    const handleDirectStart = () => { void startAutoRecording(); };
    window.addEventListener('start-recording-from-sidebar', handleDirectStart);
    return () => window.removeEventListener('start-recording-from-sidebar', handleDirectStart);
  }, [startAutoRecording]);

  return { handleRecordingStart, isAutoStarting };
}
