'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { recordingService } from '@/services/recordingService';
import { toast } from 'sonner';
import { listen } from '@tauri-apps/api/event';
import { resolveDeviceLabel } from '@/lib/audioDevices';

/**
 * Recording state synchronized with backend
 * This context provides a single source of truth for recording state
 * that automatically syncs with the Rust backend, solving:
 * 1. Page refresh desync (backend recording but UI shows stopped)
 * 2. Pause state visibility across components
 */

export enum RecordingStatus {
  IDLE = 'idle',
  STARTING = 'starting',
  RECORDING = 'recording',
  STOPPING = 'stopping',
  PROCESSING_TRANSCRIPTS = 'processing',
  SAVING = 'saving',
  COMPLETED = 'completed',
  ERROR = 'error'
}

interface RecordingState {
  isRecording: boolean;
  isPaused: boolean;
  activeDuration: number | null;
  status: RecordingStatus;
}

interface RecordingStateContextType extends RecordingState {
  setStatus: (status: RecordingStatus) => void;
  isStopping: boolean;
  isProcessing: boolean;
  isSaving: boolean;
  isStartingRecording: boolean;
}

const RecordingStateContext = createContext<RecordingStateContextType | null>(null);

export const useRecordingState = () => {
  const context = useContext(RecordingStateContext);
  if (!context) {
    throw new Error('useRecordingState must be used within a RecordingStateProvider');
  }
  return context;
};

export function RecordingStateProvider({ children }: { children: React.ReactNode }) {
  const [state, setState] = useState<RecordingState>({
    isRecording: false,
    isPaused: false,
    activeDuration: null,
    status: RecordingStatus.IDLE,
  });

  const pollingIntervalRef = useRef<NodeJS.Timeout | null>(null);
  const lifecycleVersionRef = useRef(0);
  const pauseVersionRef = useRef(0);
  const cancelledRef = useRef(false);

  // Stable status setter: avoids recreating context value on every state transition.
  const setStatus = useCallback((status: RecordingStatus) => {
    setState(prev => (prev.status === status ? prev : { ...prev, status }));
  }, []);

  const stopPolling = () => {
    if (pollingIntervalRef.current) {
      clearInterval(pollingIntervalRef.current);
      pollingIntervalRef.current = null;
    }
  };

  const startPolling = () => {
    if (pollingIntervalRef.current) {
      clearInterval(pollingIntervalRef.current);
    }
    pollingIntervalRef.current = setInterval(syncWithBackend, 15000);
  };

  const syncWithBackend = async () => {
    const version = lifecycleVersionRef.current;
    const pauseVersion = pauseVersionRef.current;
    try {
      const backendState = await recordingService.getRecordingState();
      if (cancelledRef.current) return;

      setState(prev => {
        // Start and stop events invalidate a snapshot for the whole session.
        if (version !== lifecycleVersionRef.current) return prev;
        // Pause events must not discard the mount sync that restores recording
        // controls after a refresh. Keep the newer pause state instead.
        const pauseChanged = pauseVersion !== pauseVersionRef.current;
        const nextPaused = pauseChanged ? prev.isPaused : backendState.is_paused;
        if (
          prev.isRecording === backendState.is_recording &&
          prev.isPaused === nextPaused &&
          prev.activeDuration === backendState.active_duration
        ) {
          return prev;
        }
        return {
          ...prev,
          isRecording: backendState.is_recording,
          isPaused: nextPaused,
          activeDuration: backendState.active_duration,
        };
      });

      // Keep the timer ticking after a mid-recording reload, not only after recording-started.
      if (version === lifecycleVersionRef.current) {
        if (backendState.is_recording && !pollingIntervalRef.current) {
          startPolling();
        } else if (!backendState.is_recording && pollingIntervalRef.current) {
          stopPolling();
        }
      }
    } catch (error) {
      console.error('[RecordingStateContext] Failed to sync with backend:', error);
    }
  };

  // The mount-once listeners below cannot read state directly. They would
  // capture the initial value.
  const isRecordingRef = useRef(false);
  useEffect(() => { isRecordingRef.current = state.isRecording; }, [state.isRecording]);

  useEffect(() => {
    // Do not leak a listener when cleanup runs before its registration resolves.
    cancelledRef.current = false;
    const unsubscribers: (() => void)[] = [];
    const register = (promise: Promise<() => void>) =>
      promise.then(fn => { if (cancelledRef.current) fn(); else unsubscribers.push(fn); });

    const setup = async () => {
      try {
        await Promise.all([
          register(recordingService.onRecordingStarted(() => {
            lifecycleVersionRef.current++;
            setState(prev => ({
              ...prev,
              isRecording: true,
              isPaused: false,
              activeDuration: 0,
              status: RecordingStatus.RECORDING,
            }));
            startPolling();
          })),
          register(recordingService.onRecordingStarting(() => {
            setState(prev => prev.status === RecordingStatus.RECORDING
              ? prev
              : { ...prev, status: RecordingStatus.STARTING });
          })),
          register(listen<{ stage: string }>('recording-shutdown-progress', ({ payload }) => {
            if (payload.stage !== 'stopping_audio') return;
            setState(prev => (prev.status === RecordingStatus.RECORDING ||
              (prev.status === RecordingStatus.IDLE && prev.isRecording))
              ? { ...prev, status: RecordingStatus.STOPPING }
              : prev);
          })),
          register(recordingService.onRecordingStopped((payload) => {
            lifecycleVersionRef.current++;
            setState(prev => {
              const inStopFlow = [
                RecordingStatus.STOPPING,
                RecordingStatus.PROCESSING_TRANSCRIPTS,
                RecordingStatus.SAVING,
              ].includes(prev.status);
              const newStatus = inStopFlow ? prev.status : RecordingStatus.STOPPING;
              return {
                ...prev,
                status: payload.save_error ? RecordingStatus.ERROR : newStatus,
                isRecording: false,
                isPaused: false,
                activeDuration: null,
              };
            });
            stopPolling();
          })),
          register(recordingService.onRecordingPaused(() => {
            pauseVersionRef.current++;
            setState(prev => ({ ...prev, isPaused: true }));
          })),
          register(recordingService.onRecordingResumed(() => {
            pauseVersionRef.current++;
            setState(prev => ({ ...prev, isPaused: false }));
          })),
          register(listen<{ error: boolean; message: string }>('linux-audio-notice', ({ payload }) => {
            if (cancelledRef.current) return;
            if (payload.error) toast.error(payload.message, { duration: 8000 });
            else toast.info(payload.message, { duration: 6000 });
          })),
          // Nothing else reports these microphone changes. Without the toasts, a
          // fallback or a dead microphone would be silent.
          register(recordingService.onMicDeviceSwitched(async ({ device_name, device_label }) => {
            const label = device_label || await resolveDeviceLabel(device_name);
            toast.info(`Microphone switched to ${label} for this meeting.`, { duration: 6000 });
          })),
          register(recordingService.onMicSwapFailed(async ({ error, device_name, device_label }) => {
            console.error('[RecordingStateContext] mic-swap-failed →', device_name, error);
            const label = device_label || await resolveDeviceLabel(device_name);
            // A Stop during a swap also fails here. That is expected, so stay quiet.
            if (isRecordingRef.current) {
              toast.error(`Microphone fallback failed for ${label}: ${error}`, { duration: 8000 });
            }
          })),
          // Fires at start, before isRecording is true, so do not gate it.
          register(recordingService.onMicUnavailable(() => {
            toast.error('No microphone available — recording system audio only.', { duration: 8000 });
          })),
          register(recordingService.onMicRecoveryExhausted(async ({ device_name, device_label }) => {
            console.error('[RecordingStateContext] mic-recovery-exhausted →', device_name);
            const label = device_label || await resolveDeviceLabel(device_name);
            if (isRecordingRef.current) {
              toast.error(
                `Microphone '${label}' could not be recovered — recording continues without a microphone. Stop and restart to fix.`,
                { duration: 10000 }
              );
            }
          })),
        ]);
      } catch (error) {
        console.error('[RecordingStateContext] Failed to set up event listeners:', error);
      }
    };

    void setup();
    // A refresh during a recording must restore the recording state.
    void syncWithBackend();

    return () => {
      cancelledRef.current = true;
      unsubscribers.forEach(unsub => unsub());
      stopPolling();
    };
  }, []);

  const contextValue = useMemo(() => ({
    ...state,
    setStatus,
    isStopping: state.status === RecordingStatus.STOPPING,
    isProcessing: state.status === RecordingStatus.PROCESSING_TRANSCRIPTS,
    isSaving: state.status === RecordingStatus.SAVING,
    isStartingRecording: state.status === RecordingStatus.STARTING,
  }), [state, setStatus]);

  return (
    <RecordingStateContext.Provider value={contextValue}>
      {children}
    </RecordingStateContext.Provider>
  );
}
