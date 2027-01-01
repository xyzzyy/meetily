import { invoke } from '@tauri-apps/api/core';
import { Transcript } from '@/types';

export interface SaveMeetingResponse {
  meeting_id: string;
}

export interface Meeting {
  id: string;
  title: string;
  transcripts: Transcript[];
  [key: string]: any;
}

export class StorageService {
  /** A meeting that is already saved does not change. */
  saveMeeting = (meetingId: string, meetingTitle: string, transcripts: Transcript[], folderPath: string | null) =>
    invoke<SaveMeetingResponse>('api_save_transcript', { meetingId, meetingTitle, transcripts, folderPath });
  getMeeting = (meetingId: string) => invoke<Meeting>('api_get_meeting', { meetingId });
  getMeetings = () => invoke<Pick<Meeting, 'id' | 'title'>[]>('api_get_meetings');
}

export const storageService = new StorageService();
