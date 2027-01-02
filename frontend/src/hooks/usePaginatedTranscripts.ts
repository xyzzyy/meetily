import { useState, useCallback, useRef, useEffect, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Transcript, MeetingMetadata, PaginatedTranscriptsResponse, TranscriptSegmentData } from "@/types";

const DEFAULT_PAGE_SIZE = 100;
// The start of the backend message for a meeting with an unfinished trim.
const UNFINISHED_TRIM = 'A saved trim is not finished.';

export const toSegment = (t: Transcript): TranscriptSegmentData => ({
  id: t.id,
  timestamp: t.audio_start_time ?? 0,
  endTime: t.audio_end_time,
  text: t.text,
  confidence: t.confidence,
  speaker_id: t.speaker_id,
  speaker_label: t.speaker_label,
  speaker_profile_id: t.speaker_profile_id,
  speaker_source: t.speaker_source,
  speaker_color: t.speaker_color,
  is_overlap: t.is_overlap,
  candidate_speaker_ids: t.candidate_speaker_ids,
  diarization_status: t.diarization_status,
  diarization_method: t.diarization_method,
  diarization_confidence: t.diarization_confidence,
});

export function usePaginatedTranscripts({ meetingId }: { meetingId: string | null }) {
  const [metadata, setMetadata] = useState<MeetingMetadata | null>(null);
  const [transcripts, setTranscripts] = useState<Transcript[]>([]);
  const [totalCount, setTotalCount] = useState(0);
  const [isLoading, setIsLoading] = useState(true);
  const [isLoadingMore, setIsLoadingMore] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const offsetRef = useRef(0);
  const failedLoadMoreOffsetRef = useRef<number | null>(null);
  const activeMeetingIdRef = useRef<string | null>(null);
  const requestIdRef = useRef(0);
  const isLoadingRef = useRef(false);
  const lastLoadTimeRef = useRef(0);

  const isCurrentRequest = useCallback(
    (requestId: number) => requestIdRef.current === requestId && activeMeetingIdRef.current === meetingId,
    [meetingId]
  );

  const reset = useCallback(() => {
    requestIdRef.current += 1;
    isLoadingRef.current = false;
    lastLoadTimeRef.current = 0;
    offsetRef.current = 0;
    failedLoadMoreOffsetRef.current = null;
    setMetadata(null);
    setTranscripts([]);
    setTotalCount(0);
    setIsLoading(true);
    setIsLoadingMore(false);
    setHasMore(false);
    setError(null);
  }, []);

  const reportLoadError = useCallback((err: unknown, fallback: string) => {
    const detail = String(err);
    if (!detail.startsWith(UNFINISHED_TRIM)) {
      setError(fallback);
      return;
    }
    // A locked meeting can hold removed text, so drop everything loaded.
    offsetRef.current = 0;
    failedLoadMoreOffsetRef.current = null;
    setMetadata(null);
    setTranscripts([]);
    setTotalCount(0);
    setHasMore(false);
    setError(detail);
  }, []);

  const loadMetadata = useCallback(async (requestId: number): Promise<MeetingMetadata | null> => {
    if (!meetingId || !isCurrentRequest(requestId)) return null;
    try {
      const data = await invoke<MeetingMetadata>('api_get_meeting_metadata', { meetingId });
      if (!isCurrentRequest(requestId)) return null;
      setMetadata(data);
      return data;
    } catch (err) {
      if (isCurrentRequest(requestId)) {
        console.error('Failed to load meeting metadata:', err);
        reportLoadError(err, 'Failed to load meeting details');
      }
      return null;
    }
  }, [meetingId, isCurrentRequest, reportLoadError]);

  const loadTranscriptsAtOffset = useCallback(async (requestId: number, offset: number, append = true, limit = DEFAULT_PAGE_SIZE): Promise<Transcript[]> => {
    if (!meetingId || !isCurrentRequest(requestId)) return [];
    try {
      const response = await invoke<PaginatedTranscriptsResponse>('api_get_meeting_transcripts', {
        meetingId, limit, offset,
      });
      if (!isCurrentRequest(requestId)) return [];
      const newTranscripts = response.transcripts;
      if (append) {
        setTranscripts(prev => {
          if (!isCurrentRequest(requestId)) return prev;
          const existingIds = new Set(prev.map(t => t.id));
          const uniqueNew = newTranscripts.filter(t => !existingIds.has(t.id));
          return [...prev, ...uniqueNew].sort((a, b) => (a.audio_start_time ?? 0) - (b.audio_start_time ?? 0));
        });
      } else {
        setTranscripts(newTranscripts);
      }
      setHasMore(response.has_more);
      setTotalCount(response.total_count);
      offsetRef.current = offset + newTranscripts.length;
      failedLoadMoreOffsetRef.current = null;
      return newTranscripts;
    } catch (err) {
      if (isCurrentRequest(requestId)) {
        console.error('Failed to load transcripts:', err);
        failedLoadMoreOffsetRef.current = append ? offset : null;
        reportLoadError(err, 'Failed to load transcripts');
      }
      return [];
    }
  }, [meetingId, isCurrentRequest, reportLoadError]);

  const loadMoreAtOffset = useCallback(async (offset: number, bypassDebounce: boolean) => {
    const requestId = requestIdRef.current;
    const now = Date.now();
    if (
      !isCurrentRequest(requestId) ||
      (!bypassDebounce && now - lastLoadTimeRef.current < 100) ||
      isLoadingRef.current ||
      !hasMore ||
      !meetingId ||
      isLoading
    ) {
      return;
    }
    lastLoadTimeRef.current = now;
    isLoadingRef.current = true;
    setIsLoadingMore(true);
    setError(null);
    try {
      await loadTranscriptsAtOffset(requestId, offset, true);
    } finally {
      if (isCurrentRequest(requestId)) {
        setIsLoadingMore(false);
        isLoadingRef.current = false;
      }
    }
  }, [hasMore, meetingId, loadTranscriptsAtOffset, isLoading, isCurrentRequest]);

  const loadMore = useCallback(async () => {
    await loadMoreAtOffset(offsetRef.current, false);
  }, [loadMoreAtOffset]);

  const refetch = useCallback(async () => {
    if (!meetingId || activeMeetingIdRef.current !== meetingId) return;
    const limit = Math.max(DEFAULT_PAGE_SIZE, offsetRef.current);
    const requestId = ++requestIdRef.current;
    isLoadingRef.current = true;
    failedLoadMoreOffsetRef.current = null;
    setIsLoadingMore(false);
    setError(null);
    // Keep the loaded rows visible until the refresh succeeds.
    setIsLoading(offsetRef.current === 0);
    try {
      await Promise.all([loadMetadata(requestId), loadTranscriptsAtOffset(requestId, 0, false, limit)]);
    } finally {
      if (isCurrentRequest(requestId)) {
        setIsLoading(false);
        isLoadingRef.current = false;
      }
    }
  }, [meetingId, loadMetadata, loadTranscriptsAtOffset, isCurrentRequest]);

  const retry = useCallback(async () => {
    if (failedLoadMoreOffsetRef.current !== null) {
      await loadMoreAtOffset(failedLoadMoreOffsetRef.current, true);
      return;
    }
    await refetch();
  }, [loadMoreAtOffset, refetch]);

  useEffect(() => {
    activeMeetingIdRef.current = meetingId;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    reset();
    if (meetingId) {
      void (async () => {
        try {
          const cleanup = await listen<{ meetingId: string; status: string }>('diarization-progress', event => {
            if (!disposed && event.payload.meetingId === meetingId && event.payload.status === 'completed') void refetch();
          });
          if (disposed) { cleanup(); return; }
          unlisten = cleanup;
        } catch (err) {
          console.warn('Failed to subscribe to speaker updates:', err);
        }
        if (!disposed) void refetch();
      })();
    }
    return () => {
      disposed = true;
      unlisten?.();
      requestIdRef.current += 1;
      activeMeetingIdRef.current = null;
    };
  }, [meetingId, reset, refetch]);

  const segments = useMemo(() => transcripts.map(toSegment), [transcripts]);

  return {
    metadata, segments, transcripts, isLoading, isLoadingMore, hasMore, totalCount,
    loadedCount: transcripts.length, loadMore, reset, refetch, retry,
    error: activeMeetingIdRef.current === meetingId ? error : null,
  };
}
