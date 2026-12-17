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
 * 3. Comprehensive state for future features (reconnection, etc.)
 */

// Recording lifecycle status enum
export enum RecordingStatus {
  IDLE = 'idle',                          // Not recording
  STARTING = 'starting',                  // Initiating recording
  RECORDING = 'recording',                // Active recording
  STOPPING = 'stopping',                  // Stop initiated, waiting for backend
  PROCESSING_TRANSCRIPTS = 'processing',  // Transcription completion wait
  SAVING = 'saving',                      // Saving to database
  COMPLETED = 'completed',                // Successfully saved
  ERROR = 'error'                         // Error occurred
}

interface RecordingState {
  isRecording: boolean;           // Is a recording session active
  isPaused: boolean;              // Is the recording paused
  isActive: boolean;              // Is actively recording (recording && !paused)
  recordingDuration: number | null;  // Total duration including pauses
  activeDuration: number | null;     // Active recording time (excluding pauses)

  // NEW: Lifecycle status
  status: RecordingStatus;
  statusMessage?: string;  // Optional message for current status
}

interface RecordingStateContextType extends RecordingState {
  // NEW: Setters for status management
  setStatus: (status: RecordingStatus, message?: string) => void;

  // Computed helpers (derived from status)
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
    isActive: false,
    recordingDuration: null,
    activeDuration: null,
    status: RecordingStatus.IDLE,  // NEW: Initialize with IDLE status
    statusMessage: undefined,       // NEW: No message initially
  });

  const pollingIntervalRef = useRef<NodeJS.Timeout | null>(null);
  const lifecycleVersionRef = useRef(0);
  const pauseVersionRef = useRef(0);

  // Stable status setter: avoids recreating context value on every state transition.
  const setStatus = useCallback((status: RecordingStatus, message?: string) => {
    setState(prev => {
      if (prev.status === status && prev.statusMessage === message) return prev;
      console.log(`[RecordingState] Status: ${prev.status} → ${status}`, message || '');
      return {
        ...prev,
        status,
        statusMessage: message,
      };
    });
  }, []);

  /**
   * Sync recording state with backend
   * Called on mount (fixes refresh desync) and periodically while recording
   */
  const syncWithBackend = async () => {
    const version = lifecycleVersionRef.current;
    const pauseVersion = pauseVersionRef.current;
    try {
      const backendState = await recordingService.getRecordingState();

      setState(prev => {
        // Start and stop events invalidate a snapshot for the whole session.
        if (version !== lifecycleVersionRef.current) return prev;
        // Pause events must not discard the mount sync that restores recording
        // controls after a refresh. Keep the newer pause state instead.
        const pauseChanged = pauseVersion !== pauseVersionRef.current;
        const nextPaused = pauseChanged ? prev.isPaused : backendState.is_paused;
        const nextActive = pauseChanged
          ? backendState.is_recording && !prev.isPaused
          : backendState.is_active;
        if (
          prev.isRecording === backendState.is_recording &&
          prev.isPaused === nextPaused &&
          prev.isActive === nextActive &&
          prev.recordingDuration === backendState.recording_duration &&
          prev.activeDuration === backendState.active_duration
        ) {
          return prev;
        }
        return {
          ...prev,
          isRecording: backendState.is_recording,
          isPaused: nextPaused,
          isActive: nextActive,
          recordingDuration: backendState.recording_duration,
          activeDuration: backendState.active_duration,
        };
      });

      console.log('[RecordingStateContext] Synced with backend:', backendState);
    } catch (error) {
      console.error('[RecordingStateContext] Failed to sync with backend:', error);
      // Don't update state on error - keep current state
    }
  };

  /**
   * Start polling backend state (called when recording starts)
   */
  const startPolling = () => {
    if (pollingIntervalRef.current) {
      clearInterval(pollingIntervalRef.current);
    }

    console.log('[RecordingStateContext] Starting drift-sync polling (15s interval)');
    pollingIntervalRef.current = setInterval(syncWithBackend, 15000);
  };

  /**
   * Stop polling backend state (called when recording stops)
   */
  const stopPolling = () => {
    if (pollingIntervalRef.current) {
      console.log('[RecordingStateContext] Stopping state polling');
      clearInterval(pollingIntervalRef.current);
      pollingIntervalRef.current = null;
    }
  };

  // The mount-once listeners below cannot read state directly. They would
  // capture the initial value.
  const isRecordingRef = useRef(false);
  useEffect(() => { isRecordingRef.current = state.isRecording; }, [state.isRecording]);

  useEffect(() => {
    // Do not leak a listener when cleanup runs before its registration resolves.
    let cancelled = false;
    const unsubscribers: (() => void)[] = [];
    const register = (promise: Promise<() => void>) =>
      promise.then(fn => { if (cancelled) fn(); else unsubscribers.push(fn); });

    const setup = async () => {
      try {
        await Promise.all([
          register(recordingService.onRecordingStarted(() => {
            lifecycleVersionRef.current++;
            setState(prev => ({
              ...prev,
              isRecording: true,
              isPaused: false,
              isActive: true,
              recordingDuration: 0,
              activeDuration: 0,
              status: RecordingStatus.RECORDING,
            }));
            startPolling();
          })),
          register(recordingService.onRecordingStarting(() => {
            setState(prev => prev.status === RecordingStatus.RECORDING
              ? prev
              : { ...prev, status: RecordingStatus.STARTING, statusMessage: 'Starting recording...' });
          })),
          register(listen<{ stage: string }>('recording-shutdown-progress', ({ payload }) => {
            if (payload.stage !== 'stopping_audio') return;
            setState(prev => (prev.status === RecordingStatus.RECORDING ||
              (prev.status === RecordingStatus.IDLE && prev.isRecording))
              ? { ...prev, status: RecordingStatus.STOPPING, statusMessage: 'Stopping recording...' }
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
                statusMessage: payload.save_error || (newStatus === RecordingStatus.STOPPING ? 'Stopping recording...' : prev.statusMessage),
                isRecording: false,
                isPaused: false,
                isActive: false,
                recordingDuration: null,
                activeDuration: null,
              };
            });
            stopPolling();
          })),
          register(recordingService.onRecordingPaused(() => {
            pauseVersionRef.current++;
            setState(prev => ({ ...prev, isPaused: true, isActive: false }));
          })),
          register(recordingService.onRecordingResumed(() => {
            pauseVersionRef.current++;
            setState(prev => ({ ...prev, isPaused: false, isActive: true }));
          })),
          register(listen<{ error: boolean; message: string }>('linux-audio-notice', ({ payload }) => {
            if (cancelled) return;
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
      cancelled = true;
      unsubscribers.forEach(unsub => unsub());
      stopPolling();
    };
  }, []);

  // NEW: Computed helpers from status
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
