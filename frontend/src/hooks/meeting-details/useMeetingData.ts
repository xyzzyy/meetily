import { useState, useCallback, useRef, useEffect } from 'react';
import { MeetingSummary, Summary, MeetingMetadata, Transcript } from '@/types';
import { BlockNoteSummaryViewRef } from '@/components/AISummary/BlockNoteSummaryView';
import { CurrentMeeting, useSidebar } from '@/components/Sidebar/SidebarProvider';
import { invoke as invokeTauri } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { hasVisibleSummaryContent } from '@/lib/summary-content';

interface UseMeetingDataProps {
  meeting: MeetingMetadata & { transcripts: Transcript[] };
  summaryData: MeetingSummary | null;
}

export function useMeetingData({ meeting, summaryData }: UseMeetingDataProps) {
  // State
  // Use prop directly since summary generation fetches transcripts independently
  const transcripts = meeting.transcripts;
  const [meetingTitle, setMeetingTitle] = useState(meeting.title || '+ New Call');
  const [aiSummary, setAiSummaryContent] = useState<MeetingSummary | null>(summaryData);
  const [isSaving, setIsSaving] = useState(false);
  const [isSummaryDirty, setIsSummaryDirty] = useState(false);
  const legacyEditVersionRef = useRef(0);
  const isSavingRef = useRef(false);

  // Ref for BlockNoteSummaryView
  const blockNoteSummaryRef = useRef<BlockNoteSummaryViewRef>(null);

  // Sidebar context
  const { setCurrentMeeting, setMeetings, meetings: sidebarMeetings } = useSidebar();

  // Backend replacements are saved content. User edits use handleSummaryChange.
  const setAiSummary = useCallback((summary: MeetingSummary | null) => {
    legacyEditVersionRef.current += 1;
    setAiSummaryContent(summary);
    setIsSummaryDirty(false);
  }, []);

  useEffect(() => {
    setAiSummary(summaryData);
  }, [summaryData, setAiSummary]);

  const handleSummaryChange = useCallback((newSummary: Summary) => {
    legacyEditVersionRef.current += 1;
    setAiSummaryContent(newSummary);
    setIsSummaryDirty(true);
  }, []);

  const handleSaveSummary = useCallback(async (summary: MeetingSummary) => {
    if (!hasVisibleSummaryContent(summary)) {
      throw new Error('Summary contains no visible content to save.');
    }

    const formattedSummary = 'markdown' in summary || 'summary_json' in summary
      ? summary
      : { MeetingName: meetingTitle, ...summary };
    const editVersion = legacyEditVersionRef.current;
    await invokeTauri('api_save_meeting_summary', {
      meetingId: meeting.id,
      summary: formattedSummary,
    });
    // Keep the saved content. Otherwise the next Save writes the summary from
    // before the edit. A summary or edit that arrived during the save is newer.
    if (legacyEditVersionRef.current === editVersion) setAiSummaryContent(summary);
  }, [meeting.id, meetingTitle]);

  const saveAllChanges = useCallback(async () => {
    // Overlapping saves could finish out of order and store the older content.
    if (isSavingRef.current) return;
    isSavingRef.current = true;
    setIsSaving(true);
    const editVersion = legacyEditVersionRef.current;
    try {
      // Save BlockNote editor changes if dirty
      if (blockNoteSummaryRef.current?.isDirty) {
        console.log('💾 Saving BlockNote editor changes...');
        await blockNoteSummaryRef.current.saveSummary();
      } else if (aiSummary) {
        await handleSaveSummary(aiSummary);
      }

      // The BlockNote editor stays dirty if the user edited it during the save.
      if (legacyEditVersionRef.current === editVersion && !blockNoteSummaryRef.current?.isDirty) {
        setIsSummaryDirty(false);
      }
      toast.success("Changes saved successfully");
    } catch (error) {
      console.error('Failed to save changes:', error);
      toast.error("Failed to save changes", { description: String(error) });
    } finally {
      isSavingRef.current = false;
      setIsSaving(false);
    }
  }, [aiSummary, handleSaveSummary]);

  // Update meeting title from external source (e.g., AI summary)
  // Follow a rename made in the sidebar. The list can be older than this meeting's
  // own record when the page opens, so only a later change replaces the title.
  const sidebarTitle = sidebarMeetings.find((m: CurrentMeeting) => m.id === meeting.id)?.title;
  const lastSidebarTitleRef = useRef(sidebarTitle);
  useEffect(() => {
    if (sidebarTitle && sidebarTitle !== lastSidebarTitleRef.current) setMeetingTitle(sidebarTitle);
    lastSidebarTitleRef.current = sidebarTitle;
  }, [sidebarTitle]);

  const updateMeetingTitle = useCallback((newTitle: string) => {
    setMeetingTitle(newTitle);
    const updatedMeetings = sidebarMeetings.map((m: CurrentMeeting) =>
      m.id === meeting.id ? { id: m.id, title: newTitle } : m
    );
    setMeetings(updatedMeetings);
    setCurrentMeeting({ id: meeting.id, title: newTitle });
  }, [meeting.id, sidebarMeetings, setMeetings, setCurrentMeeting]);

  return {
    // State
    transcripts,
    meetingTitle,
    aiSummary,
    isSaving,
    isSummaryDirty,
    blockNoteSummaryRef,

    // Setters
    setMeetingTitle,
    setAiSummary,
    setIsSummaryDirty,

    // Handlers
    handleSummaryChange,
    handleSaveSummary,
    saveAllChanges,
    updateMeetingTitle,
  };
}
