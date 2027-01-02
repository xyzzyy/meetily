'use client';

import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, ReactNode } from 'react';
import { useRouter } from 'next/navigation';
import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';
import { toast } from 'sonner';

export interface EnhancementProgress {
  meeting_id: string;
  stage: string;
  progress_percentage: number;
  message: string;
}

/**
 * The backend runs one enhancement at a time. A run that ends stays until its meeting's popup takes the
 * result, so the popup never has to be listening at the moment the backend reports it.
 */
export interface EnhancementRun {
  meetingId: string;
  status: 'running' | 'completed' | 'failed';
  progress: EnhancementProgress | null;
  error: string | null;
  warning?: string | null;
}

export interface EnhancementDialogState {
  meetingId: string;
  meetingFolderPath: string | null;
  open: boolean;
}

interface EnhancementRunContextType {
  /** The run in progress. */
  run: EnhancementRun | null;
  /** Results no popup has taken yet, by meeting ID. */
  endedRuns: Partial<Record<string, EnhancementRun>>;
  dialog: EnhancementDialogState | null;
  openEnhancement: (meetingId: string, meetingFolderPath?: string | null) => void;
  setDialogOpen: (open: boolean, meetingId?: string) => void;
  markStarted: (meetingId: string) => void;
  markStartFailed: (meetingId: string) => void;
  dismissResult: (meetingId: string) => void;
  /** Resolves to how the cancel request ended; 'ended' means the run completed or failed first. */
  cancelEnhancement: () => Promise<'cancelled' | 'ended' | 'rejected'>;
}

// Another meeting's Enhance popup can be open when a run ends. An open popup blocks
// clicks outside it, so these notices opt back in to keep View reachable.
const reachableNotice = { className: 'pointer-events-auto' };

const EnhancementRunContext = createContext<EnhancementRunContextType | null>(null);

export const useEnhancementRun = () => {
  const ctx = useContext(EnhancementRunContext);
  if (!ctx) throw new Error('useEnhancementRun must be used within EnhancementRunProvider');
  return ctx;
};

export function EnhancementRunProvider({ children }: { children: ReactNode }) {
  const router = useRouter();
  const [run, setRun] = useState<EnhancementRun | null>(null);
  const [endedRuns, setEndedRuns] = useState<Partial<Record<string, EnhancementRun>>>({});
  const [dialog, setDialog] = useState<EnhancementDialogState | null>(null);
  // Event handlers read the popup state between renders, so it changes here with the state.
  const dialogRef = useRef(dialog);
  const showDialog = useCallback((next: EnhancementDialogState | null) => {
    dialogRef.current = next;
    setDialog(next);
  }, []);
  const folderPaths = useRef(new Map<string, string | null>());
  // A cancelled run still reports progress and its end while it stops; neither needs a notice.
  // `ended` records a completion or a real failure the backend reported while the cancel was in flight.
  const pendingCancelRef = useRef<{ meetingId: string; ended: boolean } | null>(null);

  const openEnhancement = useCallback((meetingId: string, meetingFolderPath?: string | null) => {
    if (meetingFolderPath !== undefined) folderPaths.current.set(meetingId, meetingFolderPath);
    showDialog({ meetingId, meetingFolderPath: folderPaths.current.get(meetingId) ?? null, open: true });
  }, [showDialog]);

  const setDialogOpen = useCallback((open: boolean, meetingId?: string) => {
    const current = dialogRef.current;
    if (current && (!meetingId || current.meetingId === meetingId)) showDialog({ ...current, open });
  }, [showDialog]);

  const viewMeeting = useCallback((meetingId: string) => {
    const onMeeting = window.location.pathname.startsWith('/meeting-details')
      && new URLSearchParams(window.location.search).get('id') === meetingId;
    if (!onMeeting) router.push(`/meeting-details?id=${meetingId}`);
    openEnhancement(meetingId);
  }, [openEnhancement, router]);
  const viewMeetingRef = useRef(viewMeeting);
  useEffect(() => { viewMeetingRef.current = viewMeeting; }, [viewMeeting]);

  const dismissResult = useCallback((meetingId: string) => {
    setEndedRuns(current => {
      if (!current[meetingId]) return current;
      const rest = { ...current };
      delete rest[meetingId];
      return rest;
    });
  }, []);

  const clearRun = useCallback((meetingId: string) => {
    setRun(current => current?.meetingId === meetingId ? null : current);
  }, []);

  // A new run replaces only its own meeting's earlier result.
  const markStarted = useCallback((meetingId: string) => {
    dismissResult(meetingId);
    setRun({ meetingId, status: 'running', progress: null, error: null });
  }, [dismissResult]);

  const cancelEnhancement = useCallback(async () => {
    const meetingId = run?.status === 'running' ? run.meetingId : null;
    if (!meetingId) return 'rejected';
    // The run keeps the meeting locked until the backend reports that it stopped.
    // Reuse the pending attempt for this meeting so overlapping cancel clicks all see its end.
    const attempt = pendingCancelRef.current?.meetingId === meetingId
      ? pendingCancelRef.current
      : { meetingId, ended: false };
    pendingCancelRef.current = attempt;
    try {
      await invoke('cancel_retranscription_command');
      return attempt.ended ? 'ended' : 'cancelled';
    } catch (error) {
      if (pendingCancelRef.current === attempt) pendingCancelRef.current = null;
      console.error('Failed to cancel retranscription:', error);
      return attempt.ended ? 'ended' : 'rejected';
    }
  }, [run]);

  useEffect(() => {
    const unlisteners: UnlistenFn[] = [];
    let disposed = false;
    const popupShows = (meetingId: string) =>
      dialogRef.current?.open === true && dialogRef.current.meetingId === meetingId;
    const finishCancelled = (meetingId: string) => {
      const pending = pendingCancelRef.current;
      if (!pending || pending.meetingId !== meetingId) return null;
      pendingCancelRef.current = null;
      return pending;
    };

    const keepResult = (result: EnhancementRun) => {
      clearRun(result.meetingId);
      setEndedRuns(current => ({ ...current, [result.meetingId]: result }));
    };

    const setup = async () => {
      const handlers = [
        listen<EnhancementProgress>('retranscription-progress', event => {
          const progress = event.payload;
          if (pendingCancelRef.current?.meetingId === progress.meeting_id) return;
          // Also picks up a run the app did not start, such as after a window reload.
          dismissResult(progress.meeting_id);
          setRun({ meetingId: progress.meeting_id, status: 'running', progress, error: null });
        }),
        listen<{ meeting_id: string; warning?: string | null }>('retranscription-complete', event => {
          const { meeting_id: meetingId, warning } = event.payload;
          // The result was applied even if a cancel is pending, so it is always reported.
          const pending = finishCancelled(meetingId);
          if (pending) pending.ended = true;
          if (popupShows(meetingId)) {
            keepResult({ meetingId, status: 'completed', progress: null, error: null, warning });
            return;
          }
          clearRun(meetingId);
          toast.success('Enhancement finished', {
            ...reachableNotice,
            description: warning || 'The enhanced transcript was applied. Undo is available.',
            action: { label: 'View', onClick: () => viewMeetingRef.current(meetingId) },
          });
        }),
        listen<{ meeting_id: string; error: string; cancelled?: boolean }>('retranscription-error', event => {
          const { meeting_id: meetingId, error, cancelled } = event.payload;
          if (cancelled === true) {
            finishCancelled(meetingId);
            clearRun(meetingId);
            toast.info('Retranscription cancelled');
            return;
          }
          if (cancelled === false) {
            // The backend confirms a failure, so a pending cancel must not hide it.
            const pending = finishCancelled(meetingId);
            if (pending) pending.ended = true;
          } else if (finishCancelled(meetingId)) {
            clearRun(meetingId);
            toast.info('Retranscription cancelled');
            return;
          }
          keepResult({ meetingId, status: 'failed', progress: null, error });
          // An open popup shows the error itself.
          if (popupShows(meetingId)) return;
          toast.error('Enhancement failed', {
            ...reachableNotice,
            description: error,
            action: { label: 'View', onClick: () => viewMeetingRef.current(meetingId) },
          });
        }),
      ];
      for (const handler of handlers) {
        const unlisten = await handler;
        if (disposed) unlisten(); else unlisteners.push(unlisten);
      }
    };
    void setup();

    return () => {
      disposed = true;
      unlisteners.forEach(unlisten => unlisten());
    };
  }, []);

  const value = useMemo(() => ({
    run, endedRuns, dialog, openEnhancement, setDialogOpen, markStarted, markStartFailed: clearRun, dismissResult, cancelEnhancement,
  }), [run, endedRuns, dialog, openEnhancement, setDialogOpen, markStarted, clearRun, dismissResult, cancelEnhancement]);

  return (
    <EnhancementRunContext.Provider value={value}>
      {children}
    </EnhancementRunContext.Provider>
  );
}
