"use client"
import { useSidebar } from "@/components/Sidebar/SidebarProvider";
import { useState, useEffect, useCallback, useRef, Suspense } from "react";
import { MeetingSummary, SummaryProcessResponse, Transcript } from "@/types";
import PageContent from "./page-content";
import { useRouter, useSearchParams } from "next/navigation";
import { invoke } from "@tauri-apps/api/core";
import { LoaderIcon } from "lucide-react";
import { useConfig } from "@/contexts/ConfigContext";
import { usePaginatedTranscripts } from "@/hooks/usePaginatedTranscripts";
import { waitForAutoEnhancement } from "@/lib/enhancement-preferences";
import { toast } from "sonner";
import { parseSummaryContent } from "@/lib/summary-content";

interface MeetingDetailsResponse {
  id: string;
  title: string;
  created_at: string;
  updated_at: string;
  transcripts: Transcript[];
  folder_path?: string;
}

function MeetingDetailsContent() {
  const searchParams = useSearchParams();
  const meetingId = searchParams.get('id');
  const autoGenerationSessionRef = useRef({ meetingId });
  if (autoGenerationSessionRef.current.meetingId !== meetingId) {
    autoGenerationSessionRef.current = { meetingId };
  }
  useEffect(() => () => { autoGenerationSessionRef.current = { meetingId: null }; }, []);
  const source = searchParams.get('source'); // Check if navigated from recording
  const { setCurrentMeeting, refetchMeetings } = useSidebar();
  const { isAutoSummary } = useConfig(); // Get auto-summary toggle state
  const router = useRouter();
  const [meetingDetails, setMeetingDetails] = useState<MeetingDetailsResponse | null>(null);
  const [summaryResponse, setSummaryResponse] = useState<SummaryProcessResponse | null>(null);
  const [meetingSummary, setMeetingSummary] = useState<MeetingSummary | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState<boolean>(true);
  const [shouldAutoGenerate, setShouldAutoGenerate] = useState<boolean>(false);
  const [hasCheckedAutoGen, setHasCheckedAutoGen] = useState<boolean>(false);

  // Use pagination hook for efficient transcript loading
  const {
    metadata,
    segments,
    transcripts,
    isLoading: isLoadingTranscripts,
    isLoadingMore,
    hasMore,
    totalCount,
    loadedCount,
    loadMore,
    refetch,
    retry,
    error: transcriptError,
  } = usePaginatedTranscripts({ meetingId: meetingId || '' });

  const setupAutoGeneration = useCallback(async () => {
    if (hasCheckedAutoGen) return;

    if (source !== 'recording' || !isAutoSummary) {
      setHasCheckedAutoGen(true);
      return;
    }

    const session = autoGenerationSessionRef.current;
    const isCurrent = () => autoGenerationSessionRef.current === session;
    setHasCheckedAutoGen(true);
    try {
      if (meetingId) {
        await waitForAutoEnhancement(meetingId);
        if (!isCurrent()) return;
        await refetch();
        if (!isCurrent()) return;
      }
      const currentConfig = await invoke<{ model?: string | null } | null>('api_get_model_config');
      if (!isCurrent()) return;

      if (currentConfig?.model) {
        setShouldAutoGenerate(true);
      } else {
        toast.info('Choose a summary model to generate a summary', {
          description: 'Open Summary settings to select a model for this meeting.',
        });
      }
    } catch (error) {
      console.error('❌ Failed to setup auto-generation:', error);
      if (isCurrent()) toast.error('Auto summary could not start', {
        description: 'Retry after enhancement finishes, or generate the summary in the meeting.',
        action: { label: 'Retry', onClick: () => { if (isCurrent()) setHasCheckedAutoGen(false); } },
      });
    }
  }, [hasCheckedAutoGen, source, isAutoSummary, meetingId, refetch]);

  useEffect(() => {
    if (isLoadingTranscripts || !meetingId || meetingId === 'intro-call' || metadata?.id !== meetingId) {
      // Keep the current view until the selected meeting's first transcript page is ready.
      return;
    }

    if (metadata) {
      setMeetingDetails({
        id: metadata.id,
        title: metadata.title,
        created_at: metadata.created_at,
        updated_at: metadata.updated_at,
        transcripts,
        folder_path: metadata.folder_path,
      });

      setCurrentMeeting({ id: metadata.id, title: metadata.title });
    }
  }, [metadata, transcripts, meetingId, isLoadingTranscripts, setCurrentMeeting]);

  useEffect(() => {
    setMeetingDetails(null);
    setMeetingSummary(null);
    setSummaryResponse(null);
    setError(null);
    setIsLoading(true);
    setHasCheckedAutoGen(false);
    setShouldAutoGenerate(false);
  }, [meetingId]);

  useEffect(() => {
    if (!meetingId || meetingId === 'intro-call') {
      setError("No meeting selected");
      setIsLoading(false);
      return;
    }

    let cancelled = false;
    const fetchMeetingSummary = async () => {
      try {
        const response = await invoke<SummaryProcessResponse>('api_get_summary', {
          meetingId,
        });
        if (cancelled) return;
        setSummaryResponse(response);
        const summary = parseSummaryContent(response.data);
        setMeetingSummary(response.status === 'idle' ? null : summary);
      } catch (error) {
        if (cancelled) return;
        console.error('FETCH SUMMARY: Error fetching meeting summary:', error);
        setMeetingSummary(null);
      } finally {
        if (!cancelled) setIsLoading(false);
      }
    };

    void fetchMeetingSummary();
    return () => { cancelled = true; };
  }, [meetingId]);

  useEffect(() => {
    if (
      meetingDetails &&
      !isLoading &&
      summaryResponse?.status === 'idle' &&
      meetingSummary === null &&
      meetingDetails.transcripts &&
      meetingDetails.transcripts.length > 0 &&
      !hasCheckedAutoGen
    ) {
      void setupAutoGeneration();
    }
  }, [meetingDetails, meetingSummary, summaryResponse, isLoading, hasCheckedAutoGen, setupAutoGeneration]);

  const initialTranscriptError = metadata?.id !== meetingId ? transcriptError : null;
  if (error || initialTranscriptError) {
    return (
      <div className="flex items-center justify-center h-screen">
        <div className="text-center">
          <p className="text-red-500 dark:text-red-400 mb-4">{error || initialTranscriptError}</p>
          <button
            onClick={() => router.push('/')}
            className="px-4 py-2 bg-blue-500 text-white rounded hover:bg-blue-600"
          >
            Go Back
          </button>
        </div>
      </div>
    );
  }

  // Show loading spinner while initial data loads
  if (isLoading || !meetingDetails || meetingDetails.id !== meetingId) {
    return <div className="flex items-center justify-center h-screen">
      <LoaderIcon className="animate-spin size-6 " />
    </div>;
  }

  return (
    <div className="flex h-screen min-h-0 flex-col">
      {transcriptError && (
        <div role="alert" className="flex items-center justify-between gap-3 border-b border-amber-200 bg-amber-50 px-4 py-2 text-sm text-amber-950 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200">
          <span>{transcriptError}. Try again.</span>
          <button type="button" onClick={() => void retry()} className="shrink-0 underline">Retry</button>
        </div>
      )}
      <div className="min-h-0 flex-1">
        <PageContent
          key={meetingId}
          initialSummary={summaryResponse}
          meeting={meetingDetails}
          summaryData={meetingSummary}
          shouldAutoGenerate={shouldAutoGenerate}
          onAutoGenerateComplete={() => setShouldAutoGenerate(false)}
          onMeetingUpdated={refetchMeetings}
          onRefetchTranscripts={refetch}
          // Pagination props for efficient transcript loading
          segments={segments}
          hasMore={hasMore}
          isLoadingMore={isLoadingMore}
          totalCount={totalCount}
          loadedCount={loadedCount}
          onLoadMore={loadMore}
        />
      </div>
    </div>
  );
}

export default function MeetingDetails() {
  return (
    <Suspense fallback={
      <div className="flex items-center justify-center h-screen">
        <LoaderIcon className="animate-spin size-6" />
      </div>
    }>
      <MeetingDetailsContent />
    </Suspense>
  );
}
