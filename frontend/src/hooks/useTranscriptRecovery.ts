import { useState, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { indexedDBService, MeetingMetadata, StoredTranscript } from '@/services/indexedDBService';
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

export interface UseTranscriptRecoveryReturn {
  recoverableMeetings: MeetingMetadata[];
  isLoading: boolean;
  isRecovering: boolean;
  checkForRecoverableTranscripts: () => Promise<void>;
  recoverMeeting: (meetingId: string) => Promise<{ success: boolean; audioRecoveryStatus?: AudioRecoveryStatus | null; meetingId?: string }>;
  loadMeetingTranscripts: (meetingId: string) => Promise<StoredTranscript[]>;
  deleteRecoverableMeeting: (meetingId: string) => Promise<void>;
}

export function useTranscriptRecovery(): UseTranscriptRecoveryReturn {
  const [recoverableMeetings, setRecoverableMeetings] = useState<MeetingMetadata[]>([]);
  const [isLoading, setIsLoading] = useState(false);
  const [isRecovering, setIsRecovering] = useState(false);

  const checkForRecoverableTranscripts = useCallback(async () => {
    setIsLoading(true);
    try {
      const meetings = await indexedDBService.getAllMeetings();
      const now = Date.now();
      const recent = meetings.filter(m => m.lastUpdated > now - 7 * 24 * 60 * 60 * 1000 && m.lastUpdated < now - 15 * 1000);
      const withAudio = await Promise.all(
        recent.map(async (meeting) => {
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
    } finally {
      setIsLoading(false);
    }
  }, []);

  const loadMeetingTranscripts = useCallback(async (meetingId: string): Promise<StoredTranscript[]> => {
    try {
      const transcripts = await indexedDBService.getTranscripts(meetingId);
      return transcripts.sort((a, b) => (a.sequenceId || 0) - (b.sequenceId || 0));
    } catch (error) {
      console.error('Failed to load meeting transcripts:', error);
      return [];
    }
  }, []);

  const recoverMeeting = useCallback(async (meetingId: string) => {
    setIsRecovering(true);
    try {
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

      const { meeting_id: savedMeetingId } = await storageService.saveMeeting(metadata.title, formatted, folderPath ?? null);
      try {
        await applyPinnedSummaryLanguageToMeeting(savedMeetingId);
      } catch (error) {
        console.warn('Failed to apply pinned summary language to recovered meeting:', error);
        toast.warning('Could not apply default summary language', {
          description: 'The recovered meeting was saved, but the default summary language was not applied.',
        });
      }

      await indexedDBService.markMeetingSaved(meetingId);
      if (folderPath && audioRecoveryStatus.status === 'success') {
        invoke('cleanup_checkpoints', { meetingFolder: folderPath }).catch((e) => console.warn('Checkpoint cleanup failed:', e));
      }

      setRecoverableMeetings(prev => prev.filter(m => m.meetingId !== meetingId));
      return { success: true, audioRecoveryStatus, meetingId: savedMeetingId };
    } finally {
      setIsRecovering(false);
    }
  }, [loadMeetingTranscripts]);

  const deleteRecoverableMeeting = useCallback(async (meetingId: string) => {
    await indexedDBService.deleteMeeting(meetingId);
    setRecoverableMeetings(prev => prev.filter(m => m.meetingId !== meetingId));
  }, []);

  return {
    recoverableMeetings, isLoading, isRecovering,
    checkForRecoverableTranscripts, recoverMeeting, loadMeetingTranscripts, deleteRecoverableMeeting,
  };
}
