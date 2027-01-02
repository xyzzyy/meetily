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

/** The backend runs one enhancement at a time. A failed run stays until its popup shows the error. */
export interface EnhancementRun {
  meetingId: string;
  status: 'running' | 'failed';
  progress: EnhancementProgress | null;
  error: string | null;
}

export interface EnhancementDialogState {
  meetingId: string;
  meetingFolderPath: string | null;
  open: boolean;
}

interface EnhancementRunContextType {
  run: EnhancementRun | null;
  dialog: EnhancementDialogState | null;
  openEnhancement: (meetingId: string, meetingFolderPath?: string | null) => void;
  setDialogOpen: (open: boolean) => void;
  markStarted: (meetingId: string) => void;
  markStartFailed: (meetingId: string) => void;
  dismissFailure: (meetingId: string) => void;
  /** Resolves to whether the backend accepted the cancel request. */
  cancelEnhancement: () => Promise<boolean>;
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
  const [dialog, setDialog] = useState<EnhancementDialogState | null>(null);
  // Event handlers read the popup state between renders, so it changes here with the state.
  const dialogRef = useRef(dialog);
  const showDialog = useCallback((next: EnhancementDialogState | null) => {
    dialogRef.current = next;
    setDialog(next);
  }, []);
  const folderPaths = useRef(new Map<string, string | null>());
  // A cancelled run still reports progress and its end while it stops; neither needs a notice.
  const cancelledMeetingRef = useRef<string | null>(null);

  const openEnhancement = useCallback((meetingId: string, meetingFolderPath?: string | null) => {
    if (meetingFolderPath !== undefined) folderPaths.current.set(meetingId, meetingFolderPath);
    showDialog({ meetingId, meetingFolderPath: folderPaths.current.get(meetingId) ?? null, open: true });
  }, [showDialog]);

  const setDialogOpen = useCallback((open: boolean) => {
    const current = dialogRef.current;
    if (current) showDialog({ ...current, open });
  }, [showDialog]);

  const viewMeeting = useCallback((meetingId: string) => {
    const onMeeting = window.location.pathname.startsWith('/meeting-details')
      && new URLSearchParams(window.location.search).get('id') === meetingId;
    if (!onMeeting) router.push(`/meeting-details?id=${meetingId}`);
    openEnhancement(meetingId);
  }, [openEnhancement, router]);
  const viewMeetingRef = useRef(viewMeeting);
  useEffect(() => { viewMeetingRef.current = viewMeeting; }, [viewMeeting]);

  const markStarted = useCallback((meetingId: string) => {
    setRun({ meetingId, status: 'running', progress: null, error: null });
  }, []);

  const markStartFailed = useCallback((meetingId: string) => {
    setRun(current => current?.meetingId === meetingId ? null : current);
  }, []);

  const dismissFailure = useCallback((meetingId: string) => {
    setRun(current => current?.meetingId === meetingId && current.status === 'failed' ? null : current);
  }, []);

  const cancelEnhancement = useCallback(async () => {
    const meetingId = run?.status === 'running' ? run.meetingId : null;
    if (!meetingId) return false;
    // The run keeps the meeting locked until the backend reports that it stopped.
    cancelledMeetingRef.current = meetingId;
    try {
      await invoke('cancel_retranscription_command');
      return true;
    } catch (error) {
      cancelledMeetingRef.current = null;
      console.error('Failed to cancel retranscription:', error);
      return false;
    }
  }, [run]);

  useEffect(() => {
    const unlisteners: UnlistenFn[] = [];
    let disposed = false;
    const popupShows = (meetingId: string) =>
      dialogRef.current?.open === true && dialogRef.current.meetingId === meetingId;
    const finishCancelled = (meetingId: string) => {
      if (cancelledMeetingRef.current !== meetingId) return false;
      cancelledMeetingRef.current = null;
      return true;
    };

    const setup = async () => {
      const handlers = [
        listen<EnhancementProgress>('retranscription-progress', event => {
          const progress = event.payload;
          if (cancelledMeetingRef.current === progress.meeting_id) return;
          // Also picks up a run the app did not start, such as after a window reload.
          setRun({ meetingId: progress.meeting_id, status: 'running', progress, error: null });
        }),
        listen<{ meeting_id: string; warning?: string | null; trimmed?: boolean }>('retranscription-complete', event => {
          const { meeting_id: meetingId, warning, trimmed } = event.payload;
          const cancelled = finishCancelled(meetingId);
          setRun(current => current?.meetingId === meetingId ? null : current);
          if (popupShows(meetingId)) return;
          if (trimmed) {
            // A completed trim replaced the recording, so report its real result.
            // A trim has no result to review or undo, so View only shows the meeting.
            toast.success('Trim finished', {
              ...reachableNotice,
              description: warning || 'The recording was trimmed and transcribed. A trim cannot be undone.',
              action: { label: 'View', onClick: () => router.push(`/meeting-details?id=${meetingId}`) },
            });
            return;
          }
          if (cancelled) return;
          toast.success('Enhancement finished', {
            ...reachableNotice,
            description: warning || 'The enhanced transcript was applied. Undo is available.',
            action: { label: 'View', onClick: () => viewMeetingRef.current(meetingId) },
          });
        }),
        listen<{ meeting_id: string; error: string; cancelled?: boolean; trim?: boolean; trimmed?: boolean }>('retranscription-error', event => {
          const { meeting_id: meetingId, error, cancelled, trim, trimmed } = event.payload;
          const wasCancelled = finishCancelled(meetingId);
          // A saved trim that did not finish locks the meeting, so always report it.
          if (!trimmed && (wasCancelled || cancelled === true)) {
            setRun(current => current?.meetingId === meetingId ? null : current);
            return;
          }
          // A trim has no result or retry in the Enhance popup, so nothing is kept for it.
          if (trim) {
            setRun(current => current?.meetingId === meetingId ? null : current);
            toast.error(trimmed ? 'Trim is not finished' : 'Trim failed', {
              ...reachableNotice,
              duration: 30_000,
              description: error,
              action: { label: 'Show meeting', onClick: () => router.push(`/meeting-details?id=${meetingId}`) },
            });
            return;
          }
          // An open popup shows the error itself, so only a minimized run keeps it.
          if (popupShows(meetingId)) {
            setRun(current => current?.meetingId === meetingId ? null : current);
            return;
          }
          setRun({ meetingId, status: 'failed', progress: null, error });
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
    run, dialog, openEnhancement, setDialogOpen, markStarted, markStartFailed, dismissFailure, cancelEnhancement,
  }), [run, dialog, openEnhancement, setDialogOpen, markStarted, markStartFailed, dismissFailure, cancelEnhancement]);

  return (
    <EnhancementRunContext.Provider value={value}>
      {children}
    </EnhancementRunContext.Provider>
  );
}
