"use client"
import { useSidebar } from "@/components/Sidebar/SidebarProvider";
import { useState, useEffect, useCallback, useRef, Suspense } from "react";
import { MeetingMetadata, MeetingSummary, SummaryProcessResponse, Transcript } from "@/types";
import PageContent from "./page-content";
import { useRouter, useSearchParams } from "next/navigation";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { LoaderIcon } from "lucide-react";
import { useConfig } from "@/contexts/ConfigContext";
import { usePaginatedTranscripts } from "@/hooks/usePaginatedTranscripts";
import { waitForAutoEnhancement } from "@/lib/enhancement-preferences";
import { toast } from "sonner";
import { parseSummaryContent } from "@/lib/summary-content";

type MeetingDetailsResponse = MeetingMetadata & { transcripts: Transcript[] };

function LoadingMeeting() {
  return (
    <div className="flex items-center justify-center h-screen">
      <LoaderIcon className="animate-spin size-6" />
    </div>
  );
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
  // Counts trims, to drop anything still showing or loading the removed text.
  const [trimCount, setTrimCount] = useState(0);
  const trimCountRef = useRef(0);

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

  useEffect(() => {
    let disposed = false;
    const listener = listen<{ meeting_id: string }>('recording-trimmed', event => {
      if (disposed || event.payload.meeting_id !== meetingId) return;
      trimCountRef.current += 1;
      autoGenerationSessionRef.current = { meetingId };
      setTrimCount(trimCountRef.current);
      setMeetingSummary(null);
      setSummaryResponse({ meeting_id: meetingId, meetingName: null, status: 'idle', data: null, start: null, end: null, error: null });
      setShouldAutoGenerate(false);
      setHasCheckedAutoGen(true);
      void refetch();
    });
    return () => { disposed = true; void listener.then(unlisten => unlisten()); };
  }, [meetingId, refetch]);

  const setupAutoGeneration = useCallback(async () => {
    if (hasCheckedAutoGen) return;
    setHasCheckedAutoGen(true);
    if (source !== 'recording' || !isAutoSummary) return;

    const session = autoGenerationSessionRef.current;
    const isCurrent = () => autoGenerationSessionRef.current === session;
    try {
      if (meetingId) {
        await waitForAutoEnhancement(meetingId);
        if (!isCurrent()) return;
        await refetch();
        if (!isCurrent()) return;
      }
      const config = await invoke<{ model?: string } | null>('api_get_model_config');
      if (!isCurrent()) return;
      if (!config?.model) {
        const models = await invoke<{ name: string }[]>('get_ollama_models', { endpoint: null })
          .catch(error => {
            console.error('Failed to check Ollama models:', error);
            return [];
          });
        if (!isCurrent() || !models.some(model => model.name === 'gemma3:1b')) return;
        await invoke('api_save_model_config', {
          provider: 'ollama',
          model: 'gemma3:1b',
          whisperModel: 'large-v3',
          apiKey: null,
          ollamaEndpoint: null,
        });
      }
      if (isCurrent()) setShouldAutoGenerate(true);
    } catch (error) {
      console.error('❌ Failed to setup auto-generation:', error);
      if (isCurrent()) toast.error('Auto summary could not start', {
        description: 'Retry after enhancement finishes, or generate the summary in the meeting.',
        action: { label: 'Retry', onClick: () => { if (isCurrent()) setHasCheckedAutoGen(false); } },
      });
    }
  }, [hasCheckedAutoGen, source, isAutoSummary, meetingId, refetch]);

  // Sync meeting metadata from pagination hook to meeting details state
  useEffect(() => {
    if (isLoadingTranscripts || !meetingId || meetingId === 'intro-call' || metadata?.id !== meetingId) {
      // Keep the current view until the selected meeting's first transcript page is ready.
      return;
    }

    setMeetingDetails({ ...metadata, transcripts });
    setCurrentMeeting({ id: metadata.id, title: metadata.title });
  }, [metadata, transcripts, meetingId, isLoadingTranscripts, setCurrentMeeting]);

  useEffect(() => {
    setMeetingDetails(null);
    setMeetingSummary(null);
    setSummaryResponse(null);
    setError(null);
    setIsLoading(true);
    // Reset auto-generation state to allow new meeting to be checked
    setHasCheckedAutoGen(false);
    setShouldAutoGenerate(false);

    if (!meetingId || meetingId === 'intro-call') {
      console.warn('No valid meeting ID in URL - meetingId:', meetingId);
      setError("No meeting selected");
      setIsLoading(false);
      return;
    }

    let cancelled = false;
    const trimsAtStart = trimCountRef.current;
    const fetchMeetingSummary = async () => {
      try {
        const response = await invoke<SummaryProcessResponse>('api_get_summary', {
          meetingId,
        });
        if (cancelled || trimsAtStart !== trimCountRef.current) return;
        setSummaryResponse(response);
        const summary = parseSummaryContent(response.data);
        setMeetingSummary(response.status === 'idle' ? null : summary);
      } catch (error) {
        if (cancelled) return;
        console.error('FETCH SUMMARY: Error fetching meeting summary:', error);
        setMeetingSummary(null);
      }
    };

    void fetchMeetingSummary().finally(() => {
      if (!cancelled) setIsLoading(false);
    });
    return () => { cancelled = true; };
  }, [meetingId]);

  // Auto-generation check: runs when meeting is loaded with no summary
  useEffect(() => {
    if (meetingDetails?.transcripts.length && !isLoading && summaryResponse?.status === 'idle'
        && meetingSummary === null && !hasCheckedAutoGen) {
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
    return <LoadingMeeting />;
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
          // A trim remounts the view, so no editor keeps or saves the removed text.
          key={`${meetingId}:${trimCount}`}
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
    <Suspense fallback={<LoadingMeeting />}>
      <MeetingDetailsContent />
    </Suspense>
  );
}
