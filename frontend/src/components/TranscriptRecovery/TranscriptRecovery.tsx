/**
 * TranscriptRecovery Component
 *
 * Modal dialog for recovering interrupted meetings from IndexedDB.
 * Displays recoverable meetings, allows preview, and enables recovery or deletion.
 */

import React, { useState, useEffect } from 'react';
import { confirm } from '@tauri-apps/plugin-dialog';
import { formatDistanceToNow } from 'date-fns';
import { AlertCircle, CheckCircle2, Clock, FileText, Trash2, XCircle } from 'lucide-react';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { ScrollArea } from '@/components/ui/scroll-area';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { MeetingMetadata, StoredTranscript } from '@/services/indexedDBService';
import { cn } from '@/lib/utils';

interface TranscriptRecoveryProps {
  isOpen: boolean;
  onClose: () => void;
  recoverableMeetings: MeetingMetadata[];
  onRecover: (meetingId: string) => Promise<any>;
  onDelete: (meetingId: string) => Promise<void>;
  onLoadPreview: (meetingId: string) => Promise<StoredTranscript[]>;
}

function formatPreviewTimestamp(transcript: StoredTranscript): string {
  if (!transcript.timestamp) return '--:--';
  const date = new Date(transcript.timestamp);
  if (!Number.isNaN(date.getTime())) return date.toLocaleTimeString();
  if (transcript.audio_start_time !== undefined) {
    const totalSecs = Math.floor(transcript.audio_start_time);
    return `${Math.floor(totalSecs / 60).toString().padStart(2, '0')}:${(totalSecs % 60).toString().padStart(2, '0')}`;
  }
  return '--:--';
}

export function TranscriptRecovery({
  isOpen,
  onClose,
  recoverableMeetings,
  onRecover,
  onDelete,
  onLoadPreview,
}: TranscriptRecoveryProps) {
  const [selectedMeetingId, setSelectedMeetingId] = useState<string | null>(null);
  const [previewTranscripts, setPreviewTranscripts] = useState<StoredTranscript[]>([]);
  const [isLoadingPreview, setIsLoadingPreview] = useState(false);
  const [busyAction, setBusyAction] = useState<'recover' | 'delete' | null>(null);
  const [previewFailed, setPreviewFailed] = useState(false);

  useEffect(() => {
    if (!isOpen) return;
    setSelectedMeetingId(null);
    setPreviewTranscripts([]);
  }, [isOpen]);

  const handleMeetingSelect = async (meetingId: string) => {
    setSelectedMeetingId(meetingId);
    setIsLoadingPreview(true);
    setPreviewFailed(false);
    try {
      setPreviewTranscripts((await onLoadPreview(meetingId)).slice(0, 10));
    } catch (error) {
      console.error('Failed to load preview:', error);
      setPreviewTranscripts([]);
      setPreviewFailed(true);
    } finally {
      setIsLoadingPreview(false);
    }
  };

  useEffect(() => {
    if (isOpen && recoverableMeetings.length > 0 && !selectedMeetingId) {
      void handleMeetingSelect(recoverableMeetings[0].meetingId);
    }
  }, [isOpen, recoverableMeetings]);

  const handleRecover = async () => {
    if (!selectedMeetingId) return;
    setBusyAction('recover');
    try {
      await onRecover(selectedMeetingId);
      onClose();
    } catch (error) {
      console.error('Recovery failed:', error);
      alert('Failed to recover meeting. Please try again.');
    } finally {
      setBusyAction(null);
    }
  };

  const handleDelete = async () => {
    if (!selectedMeetingId) return;
    try {
      // Not window.confirm: Tauri replaces it with an async call, so its result is always truthy.
      const confirmed = await confirm(
        'Are you sure you want to delete this meeting? This cannot be undone.',
        { title: 'Delete interrupted meeting?', kind: 'warning', okLabel: 'Delete', cancelLabel: 'Cancel' }
      );
      if (!confirmed) return;
      setBusyAction('delete');
      await onDelete(selectedMeetingId);
      setSelectedMeetingId(null);
      setPreviewTranscripts([]);
    } catch (error) {
      console.error('Delete failed:', error);
      alert('Failed to delete meeting. Please try again.');
    } finally {
      setBusyAction(null);
    }
  };

  const selectedMeeting = recoverableMeetings.find(m => m.meetingId === selectedMeetingId);
  const isBusy = busyAction !== null;

  return (
    <Dialog open={isOpen} onOpenChange={onClose}>
      <DialogContent className="max-w-4xl h-[80vh] flex flex-col p-0">
        <DialogHeader className="px-6 pt-6">
          <DialogTitle className="text-2xl">Recover Interrupted Meetings</DialogTitle>
          <DialogDescription>
            We found {recoverableMeetings.length} meeting{recoverableMeetings.length !== 1 ? 's' : ''} that {recoverableMeetings.length !== 1 ? 'were' : 'was'} interrupted. Select a meeting to preview and recover it.
          </DialogDescription>
        </DialogHeader>

        <div className="flex-1 flex gap-4 px-6 pb-6 overflow-hidden">
          <div className="w-1/3 flex flex-col">
            <h3 className="text-sm font-medium mb-2">Interrupted Meetings</h3>
            <ScrollArea className="flex-1 border rounded-lg">
              <div className="p-2 space-y-2">
                {recoverableMeetings.map((meeting) => (
                  <button
                    key={meeting.meetingId}
                    onClick={() => void handleMeetingSelect(meeting.meetingId)}
                    className={cn(
                      'w-full text-left p-3 rounded-lg border transition-colors',
                      selectedMeetingId === meeting.meetingId ? 'bg-primary/10 border-primary' : 'hover:bg-muted border-transparent'
                    )}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="flex-1 min-w-0">
                        <p className="font-medium text-sm truncate">{meeting.title}</p>
                        <p className="text-xs text-muted-foreground flex items-center gap-1 mt-1">
                          <Clock className="w-3 h-3" />
                          {formatDistanceToNow(new Date(meeting.lastUpdated), { addSuffix: true })}
                        </p>
                        <p className="text-xs text-muted-foreground flex items-center gap-1 mt-1">
                          <FileText className="w-3 h-3" />
                          {meeting.transcriptCount} transcript{meeting.transcriptCount !== 1 ? 's' : ''}
                        </p>
                      </div>
                      {meeting.folderPath ? (
                        <span title="Audio available"><CheckCircle2 className="w-4 h-4 text-green-500 dark:text-green-400 flex-shrink-0" /></span>
                      ) : (
                        <span title="No audio"><AlertCircle className="w-4 h-4 text-yellow-500 dark:text-yellow-400 flex-shrink-0" /></span>
                      )}
                    </div>
                  </button>
                ))}
              </div>
            </ScrollArea>
          </div>

          <div className="flex-1 flex flex-col">
            <h3 className="text-sm font-medium mb-2">Preview</h3>
            <div className="flex-1 border rounded-lg overflow-hidden flex flex-col">
              {selectedMeeting ? (
                <>
                  <div className="p-4 border-b bg-muted/50">
                    <h4 className="font-semibold">{selectedMeeting.title}</h4>
                    <p className="text-sm text-muted-foreground mt-1">Started {new Date(selectedMeeting.startTime).toLocaleString()}</p>
                    <div className="flex items-center gap-4 mt-2 text-sm">
                      <span className="flex items-center gap-1"><FileText className="w-4 h-4" />{selectedMeeting.transcriptCount} transcripts</span>
                      <span className={`flex items-center gap-1 ${selectedMeeting.folderPath ? 'text-green-600 dark:text-green-400' : 'text-yellow-600 dark:text-yellow-400'}`}>
                        {selectedMeeting.folderPath ? <CheckCircle2 className="w-4 h-4" /> : <AlertCircle className="w-4 h-4" />}
                        {selectedMeeting.folderPath ? 'Audio available' : 'No audio'}
                      </span>
                    </div>
                  </div>

                  <ScrollArea className="flex-1 p-4">
                    {isLoadingPreview ? (
                      <div className="flex items-center justify-center h-full text-muted-foreground">Loading preview...</div>
                    ) : previewTranscripts.length > 0 ? (
                      <div className="space-y-3">
                        <Alert>
                          <AlertDescription>
                            Showing first {previewTranscripts.length} transcript segments (of {selectedMeeting.transcriptCount} total)
                          </AlertDescription>
                        </Alert>
                        {previewTranscripts.map((transcript, index) => (
                          <div key={index} className="text-sm">
                            <span className="text-muted-foreground">[{formatPreviewTimestamp(transcript)}]</span>{' '}
                            <span>{transcript.text}</span>
                          </div>
                        ))}
                        {selectedMeeting.transcriptCount > 10 && (
                          <p className="text-sm text-muted-foreground italic">
                            ... and {selectedMeeting.transcriptCount - 10} more transcript{selectedMeeting.transcriptCount - 10 !== 1 ? 's' : ''}
                          </p>
                        )}
                      </div>
                    ) : (
                      <div className="flex items-center justify-center h-full text-muted-foreground">
                        {previewFailed
                          ? 'Could not read the transcripts. They are not deleted. Try again later.'
                          : 'No transcripts to preview'}
                      </div>
                    )}
                  </ScrollArea>
                </>
              ) : (
                <div className="flex items-center justify-center h-full text-muted-foreground">Select a meeting to preview</div>
              )}
            </div>
          </div>
        </div>

        <DialogFooter className="px-6 pb-6">
          <Button variant="outline" onClick={onClose} disabled={isBusy}>Cancel</Button>
          <Button variant="destructive" onClick={handleDelete} disabled={!selectedMeetingId || isBusy}>
            {busyAction === 'delete' ? <><XCircle className="w-4 h-4 mr-2 animate-spin" />Deleting...</> : <><Trash2 className="w-4 h-4 mr-2" />Delete</>}
          </Button>
          <Button onClick={handleRecover} disabled={!selectedMeetingId || isBusy}>
            <CheckCircle2 className={`w-4 h-4 mr-2${busyAction === 'recover' ? ' animate-spin' : ''}`} />
            {busyAction === 'recover' ? 'Recovering...' : 'Recover'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
