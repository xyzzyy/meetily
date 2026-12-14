'use client';

import type { StopOutcome } from '@/services/recordingService';

import { invoke } from '@tauri-apps/api/core';
import { appDataDir } from '@tauri-apps/api/path';
import { useCallback, useState } from 'react';
import { Play, Pause, Square, Mic, AlertCircle, X } from 'lucide-react';
import { SummaryResponse } from '@/types/summary';
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import type { TranscriptionErrorPayload } from '@/services/transcriptService';
import { useTauriEvent } from '@/hooks/useTauriEvent';

interface RecordingControlsProps {
  isRecording: boolean;
  barHeights?: string[];
  onRecordingStop: (callApi?: boolean) => void;
  onRecordingStart: () => void;
  onTranscriptReceived: (summary: SummaryResponse) => void;
  onStopInitiated?: () => void; // Called immediately when stop button is clicked
  onStopRequestFinished?: () => void;
  isRecordingDisabled: boolean;
  isParentProcessing: boolean;
  selectedDevices?: {
    micDevice: string | null;
    systemDevice: string | null;
  };
  meetingName?: string;
}

export const RecordingControls: React.FC<RecordingControlsProps> = ({
  isRecording,
  barHeights,
  onRecordingStop,
  onRecordingStart,
  onTranscriptReceived,
  onStopInitiated,
  onStopRequestFinished,
  isRecordingDisabled,
  isParentProcessing,
  selectedDevices,
  meetingName,
}) => {
  const { isPaused, isStopping: isGloballyStopping, isStartingRecording } = useRecordingState();

  const [isProcessing, setIsProcessing] = useState(false);
  const [isStopping, setIsStopping] = useState(false);
  const [pauseAction, setPauseAction] = useState<'pausing' | 'resuming' | null>(null);
  const [deviceError, setDeviceError] = useState<{ title: string; message: string } | null>(null);

  const handleStartRecording = useCallback(async () => {
    if (isStartingRecording) return;
    try {
      await onRecordingStart();
    } catch (error) {
      console.error('Failed to start recording:', error);
      const errorMsg = error instanceof Error ? error.message : String(error);
      if (errorMsg.startsWith('Your saved ') && errorMsg.includes('Choose a device in Recording Settings.')) {
        setDeviceError({ title: 'Update Audio Device Selection', message: errorMsg });
      } else if (errorMsg.includes('microphone') || errorMsg.includes('mic') || errorMsg.includes('input')) {
        setDeviceError({
          title: 'Microphone Not Available',
          message: 'Unable to access your microphone. Please check that:\n• Your microphone is connected\n• The app has microphone permissions\n• No other app is using the microphone',
        });
      } else if (errorMsg.includes('system audio') || errorMsg.includes('speaker') || errorMsg.includes('output')) {
        setDeviceError({
          title: 'System Audio Not Available',
          message: 'Unable to capture system audio. Please check that:\n• A virtual audio device (like BlackHole) is installed\n• The app has screen recording permissions (macOS)\n• System audio is properly configured',
        });
      } else if (errorMsg.includes('permission')) {
        setDeviceError({
          title: 'Permission Required',
          message: 'Recording permissions are required. Please:\n• Grant microphone access in System Settings\n• Grant screen recording access for system audio (macOS)\n• Restart the app after granting permissions',
        });
      } else {
        setDeviceError({
          title: 'Recording Failed',
          message: errorMsg || 'Unable to start recording. Please check your audio device settings and try again.',
        });
      }
    }
  }, [onRecordingStart, isStartingRecording]);

  const stopRecordingAction = useCallback(async () => {
    try {
      setIsProcessing(true);
      const dataDir = await appDataDir();
      const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
      const result = await invoke<StopOutcome>('stop_recording', {
        args: { save_path: `${dataDir}/recording-${timestamp}.wav` },
      });
      if (result !== 'stopped') return;
      setIsProcessing(false);
      onRecordingStop(true);
    } catch (error) {
      console.error('Failed to stop recording:', error);
      const msg = error instanceof Error ? error.message : String(error ?? '');
      if (msg.includes('No recording in progress')) return;
      onRecordingStop(false);
    } finally {
      setIsProcessing(false);
      setIsStopping(false);
      onStopRequestFinished?.();
    }
  }, [onRecordingStop, onStopRequestFinished]);

  const handleStopRecording = useCallback(async () => {
    if (!isRecording || isStopping || isGloballyStopping || isStartingRecording) return;
    onStopInitiated?.();
    setIsStopping(true);
    await stopRecordingAction();
  }, [isRecording, isStopping, isGloballyStopping, isStartingRecording, stopRecordingAction, onStopInitiated]);

  const togglePauseRecording = useCallback(async () => {
    if (!isRecording || pauseAction) return;
    const action = isPaused ? 'resuming' : 'pausing';
    setPauseAction(action);
    try {
      await invoke(isPaused ? 'resume_recording' : 'pause_recording');
    } catch (error) {
      console.error(`Failed to ${isPaused ? 'resume' : 'pause'} recording:`, error);
      alert(`Failed to ${isPaused ? 'resume' : 'pause'} recording. Please check the console for details.`);
    } finally {
      setPauseAction(null);
    }
  }, [isRecording, isPaused, pauseAction]);

  // The stop spinner reacts to transcription errors here. The message itself is
  // shown by the app-wide handler in useModalState.
  useTauriEvent<TranscriptionErrorPayload>('transcription-error', (event) => {
    console.error('Transcription error received:', event.payload);
    setIsProcessing(false);
  });

  useTauriEvent('speech-detected', () => {});

  return (
    <TooltipProvider>
      <div className="flex flex-col space-y-2">
        <div className="flex items-center space-x-2 bg-white dark:bg-ink-900 rounded-full shadow-lg px-4 py-2">
          {(isProcessing || isGloballyStopping) && !isParentProcessing ? (
            <div className="flex items-center space-x-2">
              <div className="animate-spin rounded-full h-5 w-5 border-b-2 border-gray-900 dark:border-ink-200" />
              <span className="text-sm text-gray-600 dark:text-ink-300">Processing recording...</span>
            </div>
          ) : (
            <>
              {!isRecording ? (
                <Tooltip>
                  <TooltipTrigger asChild>
                    <button
                      onClick={() => handleStartRecording()}
                      disabled={isProcessing || isRecordingDisabled || isStartingRecording}
                      className={`w-12 h-12 flex items-center justify-center ${
                        isProcessing || isStartingRecording ? 'bg-gray-400 dark:bg-ink-600' : 'bg-red-500 hover:bg-red-600'
                      } rounded-full text-white transition-colors relative`}
                    >
                      {isStartingRecording ? (
                        <div className="animate-spin rounded-full h-5 w-5 border-b-2 border-white" />
                      ) : (
                        <Mic size={20} />
                      )}
                    </button>
                  </TooltipTrigger>
                  <TooltipContent><p>Start recording</p></TooltipContent>
                </Tooltip>
              ) : (
                <>
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <button
                        onClick={() => void togglePauseRecording()}
                        aria-label={isPaused ? 'Resume recording' : 'Pause recording'}
                        disabled={pauseAction !== null || isStopping}
                        className={`w-10 h-10 flex items-center justify-center ${
                          pauseAction !== null || isStopping
                            ? 'bg-gray-200 dark:bg-ink-800 border-2 border-gray-300 dark:border-ink-700 text-gray-400'
                            : 'bg-white dark:bg-ink-900 border-2 border-gray-300 dark:border-ink-700 text-gray-600 dark:text-ink-300 hover:border-gray-400 dark:hover:border-ink-500 hover:bg-gray-50 dark:hover:bg-ink-800/50'
                        } rounded-full transition-colors relative`}
                      >
                        {isPaused ? <Play size={16} /> : <Pause size={16} />}
                        {pauseAction && (
                          <div className="absolute -top-8 text-gray-600 dark:text-ink-300 font-medium text-xs">
                            {pauseAction === 'pausing' ? 'Pausing...' : 'Resuming...'}
                          </div>
                        )}
                      </button>
                    </TooltipTrigger>
                    <TooltipContent><p>{isPaused ? 'Resume recording' : 'Pause recording'}</p></TooltipContent>
                  </Tooltip>

                  <Tooltip>
                    <TooltipTrigger asChild>
                      <button
                        onClick={() => handleStopRecording()}
                        aria-label="Stop recording"
                        disabled={isStopping || pauseAction !== null || isStartingRecording}
                        className={`w-10 h-10 flex items-center justify-center ${
                          isStopping || pauseAction !== null || isStartingRecording ? 'bg-gray-400 dark:bg-ink-600' : 'bg-red-500 hover:bg-red-600'
                        } rounded-full text-white transition-colors relative`}
                      >
                        <Square size={16} />
                        {isStopping && (
                          <div className="absolute -top-8 text-gray-600 dark:text-ink-300 font-medium text-xs">
                            Stopping...
                          </div>
                        )}
                      </button>
                    </TooltipTrigger>
                    <TooltipContent><p>Stop recording</p></TooltipContent>
                  </Tooltip>
                </>
              )}

              <div className="flex items-center space-x-1 mx-4">
                {(barHeights && barHeights.length > 0 ? barHeights : ['14px', '22px', '14px']).map((height, index) => (
                  <div
                    key={index}
                    className={`w-1 rounded-full transition-all duration-200 ${isPaused ? 'bg-orange-500' : 'bg-red-500'}${isRecording && !isPaused ? ' animate-pulse' : ''}`}
                    style={{
                      height: isRecording && !isPaused ? height : '4px',
                      opacity: isPaused ? 0.6 : 1,
                      animationDelay: isRecording && !isPaused ? `${index * 150}ms` : undefined,
                    }}
                  />
                ))}
              </div>
            </>
          )}
        </div>

        {deviceError && (
          <Alert variant="destructive" className="mt-4 border-red-300 dark:border-red-500/30 bg-red-50 dark:bg-red-500/10">
            <AlertCircle className="h-5 w-5 text-red-600 dark:text-red-400" />
            <button
              onClick={() => setDeviceError(null)}
              className="absolute right-3 top-3 text-red-600 dark:text-red-400 hover:text-red-800 dark:hover:text-red-200 transition-colors"
              aria-label="Close alert"
            >
              <X className="h-4 w-4" />
            </button>
            <AlertTitle className="text-red-800 dark:text-red-200 font-semibold mb-2">{deviceError.title}</AlertTitle>
            <AlertDescription className="text-red-700 dark:text-red-300">
              {deviceError.message.split('\n').map((line, i) => (
                <div key={i} className={i > 0 ? 'ml-2' : ''}>{line}</div>
              ))}
            </AlertDescription>
          </Alert>
        )}
      </div>
    </TooltipProvider>
  );
};
