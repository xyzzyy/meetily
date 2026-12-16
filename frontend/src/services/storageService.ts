import { invoke } from '@tauri-apps/api/core';
import { Transcript } from '@/types';

export interface SaveMeetingRequest {
  meetingTitle: string;
  transcripts: Transcript[];
  folderPath: string | null;
}

export interface SaveMeetingResponse {
  meeting_id: string;
}

export interface Meeting {
  id: string;
  title: string;
  [key: string]: any;
}

export class StorageService {
  saveMeeting = (meetingTitle: string, transcripts: Transcript[], folderPath: string | null) =>
    invoke<SaveMeetingResponse>('api_save_transcript', { meetingTitle, transcripts, folderPath });
  getMeeting = (meetingId: string) => invoke<Meeting>('api_get_meeting', { meetingId });
  getMeetings = () => invoke<Meeting[]>('api_get_meetings');
}

export const storageService = new StorageService();
