import { useState, useEffect, useRef } from 'react';
import { TranscriptSegmentData } from '@/types';

const INTERVAL_MS = 15; // Character reveal interval
const DURATION_MS = 800; // Total streaming duration
const INITIAL_CHARS = 5; // Show first N characters immediately

interface StreamingSegment {
  id: string;
  visibleText: string;
}

export function useTranscriptStreaming(
  segments: TranscriptSegmentData[],
  isRecording: boolean,
  enableStreaming: boolean
) {
  const [streamingSegment, setStreamingSegment] = useState<StreamingSegment | null>(null);
  const lastSegmentId = useRef<string | null>(null);

  useEffect(() => {
    if (!isRecording || !enableStreaming || !segments.length) {
      setStreamingSegment(null);
      lastSegmentId.current = null;
      return;
    }

    const { id, text } = segments[segments.length - 1];
    if (lastSegmentId.current === id) return;
    lastSegmentId.current = id;
    let index = INITIAL_CHARS;
    const reveal = () => setStreamingSegment({ id, visibleText: text.slice(0, index) });
    reveal();
    if (text.length <= index) return;

    const ticks = Math.floor(DURATION_MS / INTERVAL_MS);
    const step = Math.max(2, Math.ceil((text.length - index) / ticks));
    const timer = setInterval(() => {
      index += step;
      reveal();
      if (index >= text.length) clearInterval(timer);
    }, INTERVAL_MS);
    return () => clearInterval(timer);
  }, [segments, isRecording, enableStreaming]);

  return {
    streamingSegmentId: streamingSegment?.id ?? null,
    getDisplayText: (segment: TranscriptSegmentData) =>
      streamingSegment?.id === segment.id ? streamingSegment.visibleText : segment.text,
  };
}
