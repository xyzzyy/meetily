import { useState, useEffect } from 'react';
import { recordingService } from '@/services/recordingService';

interface UseRecordingStateSyncReturn {
  isBackendRecording: boolean;
  isRecordingDisabled: boolean;
  setIsRecordingDisabled: (value: boolean) => void;
}

/**
 * Custom hook for synchronizing frontend recording state with backend.
 * Polls backend every 1 second to detect recording state changes.
 *
 * Features:
 * - Backend state synchronization (1-second polling)
 * - Recording disabled flag management (prevents re-recording during processing)
 */
export function useRecordingStateSync(
  isRecording: boolean,
  setIsRecording: (value: boolean) => void,
  setIsMeetingActive: (value: boolean) => void
): UseRecordingStateSyncReturn {
  const [isRecordingDisabled, setIsRecordingDisabled] = useState(false);

  useEffect(() => {
    if (typeof window === 'undefined' || !('__TAURI__' in window)) return;
    let active = true;
    let pending = false;
    const checkRecordingState = async () => {
      if (pending) return;
      pending = true;
      try {
        const recording = await recordingService.isRecording();
        if (!active || recording === isRecording) return;
        setIsRecording(recording);
        if (recording) setIsMeetingActive(true);
      } catch (error) {
        if (active) console.error('Failed to check recording state:', error);
      } finally {
        pending = false;
      }
    };
    void checkRecordingState();
    const interval = setInterval(checkRecordingState, 1000);
    return () => {
      active = false;
      clearInterval(interval);
    };
  }, [isRecording, setIsRecording, setIsMeetingActive]);

  return {
    isBackendRecording: isRecording,
    isRecordingDisabled,
    setIsRecordingDisabled,
  };
}
