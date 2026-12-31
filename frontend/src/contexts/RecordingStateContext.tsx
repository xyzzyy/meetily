'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { recordingService } from '@/services/recordingService';
import { toast } from 'sonner';
import { listen } from '@tauri-apps/api/event';
import { resolveDeviceLabel } from '@/lib/audioDevices';
import { activeSeconds, type ActiveClock } from '@/lib/active-clock';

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
  STOPPING = 'stopping',                  // Stopping audio capture
  PROCESSING_TRANSCRIPTS = 'processing',  // Transcribing the remaining audio
  SAVING = 'saving',                      // Saving the files and the meeting
  ERROR = 'error'                         // Error occurred
}

/** The status for each stop stage that Rust reports. Other stages keep the status. */
const SHUTDOWN_STATUS: Record<string, RecordingStatus | undefined> = {
  stopping_audio: RecordingStatus.STOPPING,
  processing_transcripts: RecordingStatus.PROCESSING_TRANSCRIPTS,
  finalizing: RecordingStatus.SAVING,
};

interface RecordingState {
  isRecording: boolean;           // Is a recording session active
  isPaused: boolean;              // Is the recording paused
  isActive: boolean;              // Is actively recording (recording && !paused)
  activeClock: ActiveClock | null; // Only a backend snapshot can set a time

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
    activeClock: null,
    status: RecordingStatus.IDLE,  // NEW: Initialize with IDLE status
    statusMessage: undefined,       // NEW: No message initially
  });

  // Identifies the newest snapshot request. Only its response may update the state.
  const latestSyncRef = useRef(0);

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
   * Replace the recording state with a full backend snapshot.
   * Called on mount, after each lifecycle event, and periodically while recording.
   */
  const syncWithBackend = useCallback(async () => {
    const sync = ++latestSyncRef.current;
    try {
      const backendState = await recordingService.getRecordingState();
      // A later event or request makes this snapshot out of date.
      if (sync !== latestSyncRef.current) return;
      setState(prev => {
        // A stop takes the manager before it ends. A snapshot with no
        // active_duration has no clock or pause information, so keep both and
        // freeze the clock at the time shown when the snapshot arrives.
        if (backendState.is_recording && backendState.active_duration === null) {
          return {
            ...prev,
            isRecording: true,
            isActive: backendState.is_active,
            activeClock: prev.activeClock
              ? {
                  seconds: activeSeconds(prev.activeClock),
                  running: false,
                  sampledAt: performance.now(),
                }
              : null,
          };
        }
        return {
          ...prev,
          isRecording: backendState.is_recording,
          isPaused: backendState.is_paused,
          isActive: backendState.is_active,
          activeClock: backendState.is_recording && backendState.active_duration !== null
            ? {
                seconds: backendState.active_duration,
                running: backendState.is_active,
                sampledAt: performance.now(),
              }
            : null,
        };
      });
      console.log('[RecordingStateContext] Synced with backend:', backendState);
    } catch (error) {
      console.error('[RecordingStateContext] Failed to sync with backend:', error);
      // Don't update state on error - keep current state
    }
  }, []);

  useEffect(() => {
    if (!state.isRecording) return;
    const interval = setInterval(syncWithBackend, 15000);
    return () => clearInterval(interval);
  }, [state.isRecording, syncWithBackend]);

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
            setState(prev => ({
              ...prev,
              isRecording: true,
              isPaused: false,
              isActive: true,
              activeClock: null,
              status: RecordingStatus.RECORDING,
            }));
            void syncWithBackend();
          })),
          register(recordingService.onRecordingStarting(() => {
            setState(prev => prev.status === RecordingStatus.RECORDING
              ? prev
              : { ...prev, status: RecordingStatus.STARTING, statusMessage: 'Starting recording...' });
          })),
          register(listen<{ stage: string; message: string }>('recording-shutdown-progress', ({ payload }) => {
            const status = SHUTDOWN_STATUS[payload.stage];
            if (status) setStatus(status, payload.message);
          })),
          register(recordingService.onRecordingStopped((payload) => {
            // Drop snapshots requested before the stop.
            latestSyncRef.current++;
            setState({
              status: payload.save_error ? RecordingStatus.ERROR : RecordingStatus.IDLE,
              statusMessage: payload.save_error ?? undefined,
              isRecording: false,
              isPaused: false,
              isActive: false,
              activeClock: null,
            });
          })),
          register(recordingService.onRecordingPaused(() => {
            setState(prev => ({ ...prev, isPaused: true, isActive: false }));
            void syncWithBackend();
          })),
          register(recordingService.onRecordingResumed(() => {
            setState(prev => ({ ...prev, isPaused: false, isActive: true }));
            void syncWithBackend();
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
