import { useState, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { indexedDBService, MeetingMetadata, StoredTranscript } from '@/services/indexedDBService';
import { recordingService } from '@/services/recordingService';
import { storageService } from '@/services/storageService';
import { applyPinnedSummaryLanguageToMeeting } from '@/lib/summary-language-preferences';
import { toast } from 'sonner';

interface AudioRecoveryStatus {
  status: string;
  chunk_count: number;
  estimated_duration_seconds: number;
  audio_file_path?: string;
  message: string;
}

export function useTranscriptRecovery() {
  const [recoverableMeetings, setRecoverableMeetings] = useState<MeetingMetadata[]>([]);
  const checkForRecoverableTranscripts = useCallback(async () => {
    try {
      const cutoff = Date.now() - 7 * 24 * 60 * 60 * 1000;
      const stored = (await indexedDBService.getAllMeetings()).filter(m => m.lastUpdated > cutoff);

      // Rust saves a stopped recording before it stops reporting it. Read the
      // active recording first, so that each stored one is active, saved, or lost.
      const { meeting_id: activeId } = await recordingService.getRecordingState();
      const savedIds = new Set((await storageService.getMeetings()).map(m => m.id));

      // The app can quit after the save, before the stored copy is marked.
      // A failed mark is retried at the next check and must not hide lost recordings.
      await Promise.all(
        stored.filter(m => savedIds.has(m.meetingId)).map(m =>
          indexedDBService.markMeetingSaved(m.meetingId)
            .catch(error => console.warn('Failed to mark the recovery copy as saved:', error)))
      );

      const withAudio = await Promise.all(
        stored.filter(m => m.meetingId !== activeId && !savedIds.has(m.meetingId)).map(async (meeting) => {
          if (!meeting.folderPath) return meeting;
          try {
            const hasAudio = await invoke<boolean>('has_audio_checkpoints', { meetingFolder: meeting.folderPath });
            return { ...meeting, folderPath: hasAudio ? meeting.folderPath : undefined };
          } catch (error) {
            console.warn('Failed to check audio for meeting:', error);
            return { ...meeting, folderPath: undefined };
          }
        })
      );
      setRecoverableMeetings(withAudio);
    } catch (error) {
      console.error('Failed to check for recoverable transcripts:', error);
      setRecoverableMeetings([]);
    }
  }, []);

  /** Load transcripts for preview or recovery. Rejects if storage cannot be read. */
  const loadMeetingTranscripts = useCallback(async (meetingId: string): Promise<StoredTranscript[]> => {
    const transcripts = await indexedDBService.getTranscripts(meetingId);
    return transcripts.sort((a, b) => (a.sequenceId || 0) - (b.sequenceId || 0));
  }, []);

  const recoverMeeting = useCallback(async (meetingId: string) => {
    const metadata = await indexedDBService.getMeetingMetadata(meetingId);
    if (!metadata) throw new Error('Meeting metadata not found');
    const transcripts = await loadMeetingTranscripts(meetingId);
    if (transcripts.length === 0) throw new Error('No transcripts found for this meeting');

    const folderPath = metadata.folderPath;
    let audioRecoveryStatus: AudioRecoveryStatus = {
      status: 'none', chunk_count: 0, estimated_duration_seconds: 0, message: 'No folder path available',
    };
    if (folderPath) {
      try {
        audioRecoveryStatus = await invoke<AudioRecoveryStatus>('recover_audio_from_checkpoints', { meetingFolder: folderPath, sampleRate: 48000 });
      } catch (error) {
        console.error('Audio recovery failed:', error);
        audioRecoveryStatus = {
          status: 'failed', chunk_count: 0, estimated_duration_seconds: 0,
          message: error instanceof Error ? error.message : 'Unknown error',
        };
      }
    }

    const formatted = transcripts.map((t, index) => ({
      ...t,
      id: t.id?.toString() || `${Date.now()}-${index}`,
      sequence_id: t.sequenceId || index,
      is_partial: (t as any).is_partial || false,
    }));

    const { meeting_id: savedMeetingId } = await storageService.saveMeeting(meetingId, metadata.title, formatted, folderPath ?? null);
    try {
      await applyPinnedSummaryLanguageToMeeting(savedMeetingId);
    } catch (error) {
      console.warn('Failed to apply pinned summary language to recovered meeting:', error);
      toast.warning('Could not apply default summary language', {
        description: 'The recovered meeting was saved, but the default summary language was not applied.',
      });
    }

    // The meeting is in the database, so a failure here must not report a failed recovery.
    try {
      await indexedDBService.markMeetingSaved(meetingId);
    } catch (error) {
      console.warn('Failed to mark the recovered meeting as saved:', error);
    }
    if (folderPath && audioRecoveryStatus.status === 'success') {
      invoke('cleanup_checkpoints', { meetingFolder: folderPath }).catch((e) => console.warn('Checkpoint cleanup failed:', e));
    }

    setRecoverableMeetings(prev => prev.filter(m => m.meetingId !== meetingId));
    return { success: true, audioRecoveryStatus, meetingId: savedMeetingId };
  }, [loadMeetingTranscripts]);

  const deleteRecoverableMeeting = useCallback(async (meetingId: string) => {
    await indexedDBService.deleteMeeting(meetingId);
    setRecoverableMeetings(prev => prev.filter(m => m.meetingId !== meetingId));
  }, []);

  return {
    recoverableMeetings,
    checkForRecoverableTranscripts, recoverMeeting, loadMeetingTranscripts, deleteRecoverableMeeting,
  };
}
