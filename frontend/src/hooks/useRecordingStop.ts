import { useEffect, useCallback, useRef } from 'react';
import { useRouter } from 'next/navigation';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { invoke } from '@tauri-apps/api/core';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import { useRecordingState, RecordingStatus } from '@/contexts/RecordingStateContext';
import { startAutoEnhancement, refineSpeakersAfterRecording } from '@/lib/enhancement-preferences';
import { storageService } from '@/services/storageService';
import { indexedDBService } from '@/services/indexedDBService';
import type { Transcript } from '@/types';
import type { RecordingStoppedPayload } from '@/services/recordingService';
import {
  applyPinnedSummaryLanguageToMeeting,
  detectAndCacheSummaryLanguage,
} from '@/lib/summary-language-preferences';

interface RecordingStopSession {
  saveError: string | null;
  transcriptWarning: string | null;
  transcripts?: Transcript[];
  folderPath?: string | null;
  meetingName?: string | null;
  saveToken?: string;
}

async function completeRecordingSave(saveToken: string, saveSucceeded: boolean): Promise<void> {
  const toastId = `recording-save-status-${saveToken}`;
  try {
    await invoke('complete_recording_save', { saveToken, saveSucceeded });
    toast.dismiss(toastId);
  } catch (error) {
    console.error('Could not release recording save guard:', error);
    toast.error('Could not finish the recording save status', {
      id: toastId,
      duration: Infinity,
      dismissible: false,
      closeButton: false,
      description: 'Quit is still blocked. Retry to update the save status.',
      action: { label: 'Retry', onClick: event => {
        event.preventDefault();
        void completeRecordingSave(saveToken, saveSucceeded);
      } },
    });
  }
}

/** Write queued segments to recovery storage. Never throws, so the quit guard can still be released. */
async function flushTranscriptRecovery(): Promise<void> {
  const toastId = 'recording-recovery-write-failed';
  try {
    await indexedDBService.flushPendingTranscripts(true);
    toast.dismiss(toastId);
  } catch (error) {
    console.error('Could not write the last transcript segments to recovery storage:', error);
    toast.error('Could not save the full transcript for recovery', {
      id: toastId,
      description: 'If you close the app now, the last part of the transcript may be lost.',
      duration: 20000,
    });
  }
}

/** Merge transcript snapshots by sequence ID. Later copies win; ids stay stable. */
function mergeTranscripts(base: Transcript[], updates: Transcript[]): Transcript[] {
  const bySequence = new Map(base.map(t => [t.sequence_id ?? t.id, t]));
  for (const segment of updates) {
    const key = segment.sequence_id ?? segment.id;
    const prior = bySequence.get(key);
    bySequence.set(key, { ...prior, ...segment, id: prior?.id ?? segment.id });
  }
  return Array.from(bySequence.values()).sort((a, b) =>
    (a.chunk_start_time ?? a.audio_start_time ?? 0) - (b.chunk_start_time ?? b.audio_start_time ?? 0)
    || (a.sequence_id ?? 0) - (b.sequence_id ?? 0)
  );
}

interface UseRecordingStopReturn {
  handleRecordingStop: (callApi: boolean) => Promise<void>;
  setIsStopping: (value: boolean) => void;
}

export function useRecordingStop(
  setIsRecording: (value: boolean) => void,
  setIsRecordingDisabled: (value: boolean) => void
): UseRecordingStopReturn {
  const { setStatus } = useRecordingState();

  const {
    transcriptsRef,
    flushBuffer,
    clearTranscripts,
    meetingTitle,
    markMeetingAsSaved,
    currentMeetingId,
  } = useTranscripts();

  const {
    refetchMeetings,
    setCurrentMeeting,
    setIsMeetingActive,
  } = useSidebar();

  const router = useRouter();

  // A stop owns its session until a later recording starts.
  const stopSessionRef = useRef<RecordingStopSession>({ saveError: null, transcriptWarning: null });
  const stopInProgressRef = useRef<RecordingStopSession | null>(null);
  const pendingNavigationRef = useRef<RecordingStopSession | null>(null);
  // The page's Stop button calls handleRecordingStop only after stop_recording returns.
  const stopRequestedRef = useRef(false);
  const isMountedRef = useRef(true);
  const disposeListenersRef = useRef<(() => void) | null>(null);

  // Keep event subscriptions mounted while callbacks change between renders.
  const eventHandlersRef = useRef({ flushBuffer, setIsRecording, setIsRecordingDisabled, setIsMeetingActive, setStatus });
  useEffect(() => {
    eventHandlersRef.current = { flushBuffer, setIsRecording, setIsRecordingDisabled, setIsMeetingActive, setStatus };
  });

  // Set up recording lifecycle listeners once per mount.
  useEffect(() => {
    isMountedRef.current = true;
    const unlisteners: (() => void)[] = [];
    let cancelled = false;
    const retainUnlistener = (unlisten: () => void) => {
      if (cancelled) unlisten();
      else unlisteners.push(unlisten);
    };

    void listen('recording-started', () => {
      // Capture the old transcript before the new recording clears the context.
      if (transcriptsRef.current.length > 0) {
        stopSessionRef.current.transcripts = mergeTranscripts(
          stopSessionRef.current.transcripts ?? [],
          transcriptsRef.current,
        );
      }
      stopSessionRef.current = { saveError: null, transcriptWarning: null };
      // A requested stop that never reached the handler has ended by now.
      if (!isMountedRef.current && !stopInProgressRef.current) {
        stopRequestedRef.current = false;
        disposeListenersRef.current?.();
      }
      toast.dismiss('recording-transcript-incomplete');
      toast.dismiss('recording-save-failed');
      sessionStorage.removeItem('last_recording_folder_path');
      sessionStorage.removeItem('last_recording_meeting_name');
    }).then(retainUnlistener).catch(error => {
      console.error('Failed to setup recording started listener:', error);
    });

    const setupRecordingStoppedListener = async () => {
      try {
        const unlisten = await listen<RecordingStoppedPayload>('recording-stopped', (event) => {
          const { folder_path, meeting_name, save_error, transcript_warning, save_token } = event.payload;
          stopSessionRef.current.saveToken = save_token;
          stopSessionRef.current.saveError = save_error ?? null;
          stopSessionRef.current.transcriptWarning = transcript_warning ?? null;
          stopSessionRef.current.folderPath = folder_path ?? null;
          stopSessionRef.current.meetingName = meeting_name ?? null;
          if (transcript_warning && isMountedRef.current) {
            toast.warning('Transcript may be incomplete', {
              id: 'recording-transcript-incomplete',
              description: transcript_warning,
              duration: 20000,
            });
          } else if (!transcript_warning) {
            toast.dismiss('recording-transcript-incomplete');
          }
          if (save_error && isMountedRef.current) {
            const { flushBuffer, setIsRecording, setIsRecordingDisabled, setIsMeetingActive, setStatus } = eventHandlersRef.current;
            flushBuffer();
            setIsRecording(false);
            setIsRecordingDisabled(false);
            setIsMeetingActive(false);
            setStatus(RecordingStatus.ERROR);
            toast.error('Recording save failed', {
              id: 'recording-save-failed',
              description: save_error,
              duration: 20000,
            });
          }

          if (folder_path) {
            sessionStorage.setItem('last_recording_folder_path', folder_path);
          }
          if (meeting_name) {
            sessionStorage.setItem('last_recording_meeting_name', meeting_name);
          }
        });
        retainUnlistener(unlisten);
      } catch (error) {
        console.error('Failed to setup recording stopped listener:', error);
      }
    };

    setupRecordingStoppedListener();

    const disposeListeners = () => {
      cancelled = true;
      unlisteners.forEach(unlisten => unlisten());
      unlisteners.length = 0;
    };
    disposeListenersRef.current = disposeListeners;
    return () => {
      isMountedRef.current = false;
      // Keep session changes visible until stop work and delayed cleanup have finished.
      if (!stopInProgressRef.current && !stopRequestedRef.current && !pendingNavigationRef.current) disposeListeners();
    };
  }, []);

  const handleRecordingStop = useCallback(async (isCallApi: boolean) => {
    // Keep this recording's data while a later recording takes over the UI.
    const stopSession = stopSessionRef.current;
    const isCurrent = () => stopSessionRef.current === stopSession;
    const recoveryMeetingId = currentMeetingId || sessionStorage.getItem('indexeddb_current_meeting_id');
    if (stopInProgressRef.current === stopSession) return;
    stopRequestedRef.current = false;
    stopSession.transcripts = [...transcriptsRef.current];
    const initialFolderPath = sessionStorage.getItem('last_recording_folder_path');
    const initialMeetingName = sessionStorage.getItem('last_recording_meeting_name');
    stopInProgressRef.current = stopSession;
    let savedToSQLite = false;
    let stopFailed = false;
    try {
      if (isCurrent() && isMountedRef.current) {
        setStatus(RecordingStatus.STOPPING);
        setIsRecording(false);
        setIsRecordingDisabled(true);
      }

      // Keep the transcript recovery copy after a failed file save.
      if (stopSession.saveError) {
        flushBuffer();
        if (isCurrent()) setIsMeetingActive(false);
        throw new Error(stopSession.saveError);
      }

      // Rust stop_recording already awaits the transcription worker before emitting
      // recording-stopped, so only flush the UI buffer and let React commit state.
      if (isCurrent()) {
        setStatus(RecordingStatus.PROCESSING_TRANSCRIPTS);
        flushBuffer();
        await new Promise(resolve => setTimeout(resolve, 500));
        if (isCurrent()) stopSession.transcripts = mergeTranscripts(stopSession.transcripts ?? [], transcriptsRef.current);
      }

      if (stopSession.saveError) {
        throw new Error(stopSession.saveError);
      }

      if (isCallApi) {
        if (isCurrent()) setStatus(RecordingStatus.SAVING);

        // IndexedDB can hold final segments that were still in the UI buffer when
        // the next recording started. Read only this recording's recovery ID.
        let storedTranscripts: Transcript[] = [];
        if (recoveryMeetingId) {
          try {
            const stored = await indexedDBService.getTranscripts(recoveryMeetingId);
            storedTranscripts = stored.map(({ id, meetingId: _meetingId, storedAt: _storedAt, sequenceId, ...segment }) => ({
              ...segment,
              id: id?.toString() || `${recoveryMeetingId}-${segment.sequence_id ?? sequenceId}`,
              sequence_id: segment.sequence_id ?? sequenceId,
            }));
          } catch (error) {
            console.warn('Could not read stored transcripts; keeping the stop snapshot:', error);
          }
        }
        const freshTranscripts = mergeTranscripts(stopSession.transcripts ?? [], storedTranscripts);
        if (stopSession.saveError) throw new Error(stopSession.saveError);

        const folderPath = stopSession.folderPath ?? initialFolderPath;
        const savedMeetingName = stopSession.meetingName ?? initialMeetingName;

        try {
          const responseData = await storageService.saveMeeting(
            savedMeetingName || meetingTitle || 'New Meeting',  // PREFER savedMeetingName (backend source)
            freshTranscripts,
            folderPath
          );

          const meetingId = responseData.meeting_id;
          if (!meetingId) {
            console.error('No meeting_id in response:', responseData);
            throw new Error('No meeting ID received from save operation');
          }

          if (stopSession.saveError) throw new Error(stopSession.saveError);
          // SQLite is committed. Mark that recording even if a new one has started.
          await markMeetingAsSaved(recoveryMeetingId);
          savedToSQLite = true;

          let shouldDetectSummaryLanguage = false;
          try {
            shouldDetectSummaryLanguage = !(await applyPinnedSummaryLanguageToMeeting(meetingId));
          } catch (error) {
            console.warn('Failed to apply pinned summary language preference for new meeting:', error);
            if (isCurrent() && isMountedRef.current) toast.warning('Could not apply default summary language', {
              description: 'The meeting was saved, but the default summary language was not applied.',
            });
          }

          if (shouldDetectSummaryLanguage) {
            try {
              await detectAndCacheSummaryLanguage(
                meetingId,
                freshTranscripts.map(t => t.text)
              );
            } catch (error) {
              console.warn('Failed to detect summary language for new meeting:', error);
              if (isCurrent() && isMountedRef.current) toast.warning('Could not detect summary language', {
                description: 'The meeting was saved, but Auto could not detect the summary language.',
              });
            }
          }

          void (async () => {
            try {
              // Enhancement also assigns speakers. Do not run both jobs on this meeting.
              try {
                if (await startAutoEnhancement(meetingId, folderPath)) return;
              } catch (error) {
                toast.error('Auto enhance could not start', { description: String(error) });
              }
              if (folderPath && await refineSpeakersAfterRecording(meetingId)) {
                await refetchMeetings();
              }
            } catch (error) {
              console.warn('Final speaker refinement kept the live transcript:', error);
            }
          })();

          await refetchMeetings();
          // Only the current mounted page may change shared UI or navigation.
          if (!isCurrent() || !isMountedRef.current) return;

          sessionStorage.removeItem('last_recording_folder_path');
          sessionStorage.removeItem('last_recording_meeting_name');

          try {
            const meetingData = await storageService.getMeeting(meetingId);
            if (!isCurrent() || !isMountedRef.current) return;
            if (meetingData) {
              setCurrentMeeting({
                id: meetingId,
                title: meetingData.title
              });
            }
          } catch (error) {
            if (!isCurrent() || !isMountedRef.current) return;
            console.warn('Could not fetch meeting details, using ID only:', error);
            setCurrentMeeting({ id: meetingId, title: savedMeetingName || meetingTitle || 'New Meeting' });
          }

          setStatus(RecordingStatus.COMPLETED);

          // Keep the transcript warning visible after the meeting is saved.
          const showSavedToast = stopSession.transcriptWarning ? toast.warning : toast.success;
          showSavedToast(stopSession.transcriptWarning ? 'Meeting saved. Transcript may be incomplete' : 'Recording saved successfully!', {
            id: stopSession.transcriptWarning ? 'recording-transcript-incomplete' : undefined,
            description: stopSession.transcriptWarning ?? `${freshTranscripts.length} transcript segments saved.`,
            action: {
              label: 'View Meeting',
              onClick: () => router.push(`/meeting-details?id=${meetingId}`)
            },
            duration: stopSession.transcriptWarning ? 20000 : 10000,
          });

          pendingNavigationRef.current = stopSession;
          setTimeout(() => {
            try {
              if (!isCurrent()) return;
              // Navigate only from the page the user is still on.
              if (isMountedRef.current) {
                router.push(`/meeting-details?id=${meetingId}&source=recording`);
              }
              clearTranscripts();
              setStatus(RecordingStatus.IDLE);
            } finally {
              if (pendingNavigationRef.current === stopSession) pendingNavigationRef.current = null;
              if (!isMountedRef.current && !stopInProgressRef.current && !stopRequestedRef.current && !pendingNavigationRef.current) {
                disposeListenersRef.current?.();
              }
            }
          }, 2000);

        } catch (saveError) {
          stopFailed = true;
          const saveErrorMessage = saveError instanceof Error
            ? saveError.message
            : String(saveError || 'Unknown error');
          console.error('Failed to save meeting to database:', saveError);
          if (!isCurrent()) {
            // Leave the newer recording's state alone, but still report the lost save.
            toast.error('Failed to save the previous meeting', {
              description: `${saveErrorMessage} Its transcript is kept for recovery on the home page.`,
              duration: 20000,
            });
            return;
          }
          setStatus(RecordingStatus.ERROR);
          toast.error('Failed to save meeting', {
            description: saveErrorMessage
          });
          throw saveError;
        }
      } else if (isCurrent()) {
        setStatus(RecordingStatus.IDLE);
      }

      if (!isCurrent()) return;
      setIsMeetingActive(false);
      if (isMountedRef.current) setIsRecordingDisabled(false);
    } catch (error) {
      stopFailed = true;
      console.error('Error in handleRecordingStop:', error);
      if (!isCurrent()) return;
      setStatus(RecordingStatus.ERROR);
      if (isMountedRef.current) setIsRecordingDisabled(false);
    } finally {
      // Without a SQLite copy, recovery storage is the only copy that survives a quit.
      // Commit its batched writes while the save token still blocks exit.
      if (!savedToSQLite) await flushTranscriptRecovery();
      // Release only this stop's token, after SQLite save or reported failure.
      if (stopSession.saveToken) {
        await completeRecordingSave(stopSession.saveToken, savedToSQLite && !stopFailed);
      }
      // Navigation can unmount the page while the shared recording state lives on.
      if (!isMountedRef.current && isCurrent() && savedToSQLite) {
        clearTranscripts();
        setStatus(RecordingStatus.IDLE);
        setIsMeetingActive(false);
      }
      // An older stop must not release a newer stop's guard.
      if (stopInProgressRef.current === stopSession) {
        stopInProgressRef.current = null;
      }
      if (!isMountedRef.current && !stopInProgressRef.current && !pendingNavigationRef.current) {
        disposeListenersRef.current?.();
      }
    }
  }, [
    setIsRecording,
    setIsRecordingDisabled,
    setStatus,
    transcriptsRef,
    flushBuffer,
    clearTranscripts,
    meetingTitle,
    markMeetingAsSaved,
    currentMeetingId,
    refetchMeetings,
    setCurrentMeeting,
    setIsMeetingActive,
    router,
  ]);

  return {
    handleRecordingStop,
    setIsStopping: (value: boolean) => {
      stopRequestedRef.current = value;
      if (value) {
        setStatus(RecordingStatus.STOPPING);
      } else if (!isMountedRef.current && !stopInProgressRef.current && !pendingNavigationRef.current) {
        // A duplicate or inactive stop does not start post-processing.
        disposeListenersRef.current?.();
      }
    },
  };
}
