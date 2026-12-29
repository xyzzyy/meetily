import { useState, useCallback, useRef, useEffect } from 'react';
import { MeetingSummary, Summary } from '@/types';
import { BlockNoteSummaryViewRef } from '@/components/AISummary/BlockNoteSummaryView';
import { CurrentMeeting, useSidebar } from '@/components/Sidebar/SidebarProvider';
import { invoke as invokeTauri } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { hasVisibleSummaryContent } from '@/lib/summary-content';

interface UseMeetingDataProps {
  meeting: any;
  summaryData: MeetingSummary | null;
  /** @deprecated Unused; kept until page-content.tsx stops passing it. */
  onMeetingUpdated?: () => Promise<void>;
}

export function useMeetingData({ meeting, summaryData }: UseMeetingDataProps) {
  // Use prop directly since summary generation fetches transcripts independently
  const transcripts = meeting.transcripts;
  const [meetingTitle, setMeetingTitle] = useState(meeting.title || '+ New Call');
  const [aiSummary, setAiSummaryContent] = useState<MeetingSummary | null>(summaryData);
  const [isSaving, setIsSaving] = useState(false);
  const [isSummaryDirty, setIsSummaryDirty] = useState(false);
  const legacyEditVersionRef = useRef(0);
  const isSavingRef = useRef(false);
  // Saved content that is older than what the mounted BlockNote editor shows.
  const supersededSaveRef = useRef<MeetingSummary | null>(null);
  const blockNoteSummaryRef = useRef<BlockNoteSummaryViewRef>(null);
  const { setCurrentMeeting, setMeetings, meetings: sidebarMeetings } = useSidebar();

  // Follow a rename made in the sidebar. The list can be older than this meeting's
  // own record when the page opens, so only a later change replaces the title.
  const sidebarTitle = sidebarMeetings.find((m: CurrentMeeting) => m.id === meeting.id)?.title;
  const lastSidebarTitleRef = useRef(sidebarTitle);
  useEffect(() => {
    if (sidebarTitle && sidebarTitle !== lastSidebarTitleRef.current) setMeetingTitle(sidebarTitle);
    lastSidebarTitleRef.current = sidebarTitle;
  }, [sidebarTitle]);

  // Backend replacements are saved content. User edits use handleSummaryChange.
  const setAiSummary = useCallback((summary: MeetingSummary | null) => {
    legacyEditVersionRef.current += 1;
    supersededSaveRef.current = null;
    setAiSummaryContent(summary);
    setIsSummaryDirty(false);
  }, []);

  // Sync aiSummary state when summaryData prop changes (fixes display of fetched summaries)
  useEffect(() => {
    setAiSummary(summaryData);
  }, [summaryData, setAiSummary]); // Only trigger when parent prop changes, not when aiSummary changes

  const handleSummaryChange = useCallback((newSummary: Summary) => {
    legacyEditVersionRef.current += 1;
    setAiSummaryContent(newSummary);
    setIsSummaryDirty(true);
  }, []);

  // The BlockNote editor reports clean after a save and when it mounts. If it mounts
  // again after its newer edits were discarded, show the last saved content.
  const handleEditorDirtyChange = useCallback((isDirty: boolean) => {
    setIsSummaryDirty(isDirty);
    if (!isDirty && supersededSaveRef.current) {
      setAiSummaryContent(supersededSaveRef.current);
      supersededSaveRef.current = null;
    }
  }, []);

  // BlockNote edits live in the editor, so it supplies `isCurrent` to report whether
  // the saved snapshot still matches them.
  const handleSaveSummary = useCallback(async (
    summary: MeetingSummary,
    isCurrent: () => boolean = () => true,
  ) => {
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
    // Keep the saved text. Otherwise the next Save, or an editor that mounts again,
    // brings back the summary from before the edit. A summary that arrived during
    // the save is newer and stays.
    if (legacyEditVersionRef.current !== editVersion) return;
    if (isCurrent()) {
      supersededSaveRef.current = null;
      setAiSummaryContent(summary);
    } else {
      // Applying this now would replace the newer edit in the open editor.
      supersededSaveRef.current = summary;
    }
  }, [meeting.id, meetingTitle]);

  const saveAllChanges = useCallback(async () => {
    // Overlapping saves could finish out of order and store the older content.
    if (isSavingRef.current) return;
    isSavingRef.current = true;
    setIsSaving(true);
    const editVersion = legacyEditVersionRef.current;
    let savedLatestEdit = true;
    try {
      if (blockNoteSummaryRef.current?.isDirty) {
        savedLatestEdit = await blockNoteSummaryRef.current.saveSummary();
      } else if (aiSummary) {
        await handleSaveSummary(aiSummary);
      }

      if (savedLatestEdit && legacyEditVersionRef.current === editVersion) {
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

  const updateMeetingTitle = useCallback((newTitle: string) => {
    setMeetingTitle(newTitle);
    const updatedMeetings = sidebarMeetings.map((m: CurrentMeeting) =>
      m.id === meeting.id ? { id: m.id, title: newTitle } : m
    );
    setMeetings(updatedMeetings);
    setCurrentMeeting({ id: meeting.id, title: newTitle });
  }, [meeting.id, sidebarMeetings, setMeetings, setCurrentMeeting]);

  return {
    transcripts,
    meetingTitle,
    aiSummary,
    isSaving,
    isSummaryDirty,
    blockNoteSummaryRef,
    setAiSummary,
    handleEditorDirtyChange,
    handleSummaryChange,
    handleSaveSummary,
    saveAllChanges,
    updateMeetingTitle,
  };
}
