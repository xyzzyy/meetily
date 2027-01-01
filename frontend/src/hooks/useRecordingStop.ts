import { useEffect, useRef } from 'react';
import { usePathname, useRouter } from 'next/navigation';
import { toast } from 'sonner';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import { useTauriEvent } from '@/hooks/useTauriEvent';
import { startAutoEnhancement, refineSpeakersAfterRecording } from '@/lib/enhancement-preferences';
import {
  applyPinnedSummaryLanguageToMeeting,
  detectAndCacheSummaryLanguage,
} from '@/lib/summary-language-preferences';
import { indexedDBService } from '@/services/indexedDBService';
import type { RecordingStoppedPayload } from '@/services/recordingService';
import { storageService, type Meeting } from '@/services/storageService';

const INCOMPLETE_TOAST = 'recording-transcript-incomplete';
const FAILED_TOAST = 'recording-save-failed';
const NAVIGATION_DELAY_MS = 2000;

/** The pinned default needs no transcript. Only detection needs the saved text. */
async function setSummaryLanguage(meetingId: string, transcriptTexts: string[] | null): Promise<void> {
  let pinned: string | null = null;
  try {
    pinned = await applyPinnedSummaryLanguageToMeeting(meetingId);
  } catch (error) {
    console.warn('Failed to apply pinned summary language preference for new meeting:', error);
    toast.warning('Could not apply default summary language', {
      description: 'The meeting was saved, but the default summary language was not applied.',
    });
  }
  if (pinned || !transcriptTexts) return;
  try {
    await detectAndCacheSummaryLanguage(meetingId, transcriptTexts);
  } catch (error) {
    console.warn('Failed to detect summary language for new meeting:', error);
    toast.warning('Could not detect summary language', {
      description: 'The meeting was saved, but Auto could not detect the summary language.',
    });
  }
}

/** Enhancement also assigns speakers, so only one of the two jobs runs. */
async function enhanceOrRefineSpeakers(
  meetingId: string,
  folderPath: string | null,
  refetchMeetings: () => Promise<void>,
): Promise<void> {
  try {
    if (await startAutoEnhancement(meetingId, folderPath)) return;
  } catch (error) {
    toast.error('Auto enhance could not start', { description: String(error) });
  }
  try {
    if (folderPath && await refineSpeakersAfterRecording(meetingId)) await refetchMeetings();
  } catch (error) {
    console.warn('Final speaker refinement kept the live transcript:', error);
  }
}

/**
 * React to a stopped recording: report the result, prepare the saved meeting,
 * and open it. Rust has already saved the meeting when `recording-stopped`
 * arrives, so nothing here is needed to keep the recording.
 */
export function useRecordingStop(): void {
  const { clearTranscripts } = useTranscripts();
  const { refetchMeetings, setCurrentMeeting, setIsMeetingActive } = useSidebar();
  const router = useRouter();
  const pathname = usePathname();

  // Each start makes the work of earlier stops leave the shared interface alone.
  const startCountRef = useRef(0);
  const navigationTimerRef = useRef<ReturnType<typeof setTimeout>>();
  // Open the meeting only if the user stays on the page where the stop began.
  const pathnameRef = useRef(pathname);
  const stopPathRef = useRef<string | null>(null);
  useEffect(() => { pathnameRef.current = pathname; }, [pathname]);
  useEffect(() => () => clearTimeout(navigationTimerRef.current), []);

  useTauriEvent('recording-started', () => {
    startCountRef.current++;
    clearTimeout(navigationTimerRef.current);
    toast.dismiss(INCOMPLETE_TOAST);
    toast.dismiss(FAILED_TOAST);
  });

  useTauriEvent<{ stage: string }>('recording-shutdown-progress', ({ payload }) => {
    if (payload.stage === 'stopping_audio') stopPathRef.current = pathnameRef.current;
  });

  useTauriEvent<RecordingStoppedPayload>('recording-stopped', async ({ payload }) => {
    const { meeting_id: meetingId, folder_path: folderPath, transcript_warning: warning } = payload;
    const startCount = startCountRef.current;
    const stopPath = stopPathRef.current;
    setIsMeetingActive(false);

    if (payload.save_error) {
      toast.error('Recording save failed', { id: FAILED_TOAST, description: payload.save_error, duration: 20000 });
    }
    if (!payload.saved || !meetingId) {
      // The IndexedDB copy stays unsaved, so the home page offers to recover it.
      if (warning) {
        toast.warning('Transcript may be incomplete', { id: INCOMPLETE_TOAST, description: warning, duration: 20000 });
      }
      return;
    }

    await indexedDBService.markMeetingSaved(meetingId)
      .catch(error => console.warn('Failed to mark the recovery copy as saved:', error));

    let meeting: Meeting | null = null;
    try {
      meeting = await storageService.getMeeting(meetingId);
    } catch (error) {
      console.warn('Could not read the saved meeting:', error);
    }
    await setSummaryLanguage(meetingId, meeting?.transcripts.map(transcript => transcript.text) ?? null);
    void enhanceOrRefineSpeakers(meetingId, folderPath, refetchMeetings);
    await refetchMeetings();
    if (startCountRef.current !== startCount) return;

    setCurrentMeeting({ id: meetingId, title: meeting?.title ?? payload.meeting_name ?? 'New Meeting' });
    const action = { label: 'View Meeting', onClick: () => router.push(`/meeting-details?id=${meetingId}`) };
    if (warning) {
      toast.warning('Meeting saved. Transcript may be incomplete', {
        id: INCOMPLETE_TOAST, description: warning, action, duration: 20000,
      });
    } else {
      toast.success('Recording saved successfully!', {
        description: `${payload.segment_count} transcript segments saved.`, action, duration: 10000,
      });
    }

    navigationTimerRef.current = setTimeout(() => {
      if (pathnameRef.current === stopPath) router.push(`/meeting-details?id=${meetingId}&source=recording`);
      clearTranscripts();
    }, NAVIGATION_DELAY_MS);
  });
}
