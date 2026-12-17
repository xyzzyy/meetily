import { useRef, useEffect, useCallback, RefObject } from "react";
import { Virtualizer } from "@tanstack/react-virtual";

interface UseAutoScrollProps {
  scrollRef: RefObject<HTMLDivElement | null>;
  segments: readonly unknown[];
  isRecording: boolean;
  isPaused: boolean;
  virtualizer?: Virtualizer<HTMLDivElement, Element>;
  virtualizationThreshold?: number;
  disableAutoScroll?: boolean;
}

const SCROLL_THRESHOLD = 100;

export function useAutoScroll({
  scrollRef,
  segments,
  isRecording,
  isPaused,
  virtualizer,
  virtualizationThreshold = 10,
  disableAutoScroll = false,
}: UseAutoScrollProps) {
  const segmentCount = segments.length;
  const useVirtualization = Boolean(virtualizer && segmentCount >= virtualizationThreshold);
  const autoScrollRef = useRef(true);
  const isProgrammaticScrollRef = useRef(false);
  const prevSegmentCountRef = useRef(segmentCount);

  const isNearBottom = useCallback(() => {
    if (!scrollRef.current) return true;
    const { scrollTop, scrollHeight, clientHeight } = scrollRef.current;
    return scrollHeight - scrollTop - clientHeight <= SCROLL_THRESHOLD;
  }, [scrollRef]);

  useEffect(() => {
    const container = scrollRef.current;
    if (!container) return;
    let scrollTimeout: ReturnType<typeof setTimeout> | null = null;
    const handleScroll = () => {
      if (isProgrammaticScrollRef.current) return;
      if (scrollTimeout) clearTimeout(scrollTimeout);
      scrollTimeout = setTimeout(() => { autoScrollRef.current = isNearBottom(); }, 100);
    };
    container.addEventListener("scroll", handleScroll, { passive: true });
    return () => {
      container.removeEventListener("scroll", handleScroll);
      if (scrollTimeout) clearTimeout(scrollTimeout);
    };
  }, [isNearBottom, scrollRef]);

  useEffect(() => {
    if (disableAutoScroll) return;
    const hasNewSegments = segmentCount > prevSegmentCountRef.current;
    prevSegmentCountRef.current = segmentCount;

    if (!hasNewSegments || !autoScrollRef.current || !isRecording || isPaused || segmentCount === 0 || !isNearBottom()) {
      return;
    }

    isProgrammaticScrollRef.current = true;
    if (useVirtualization && virtualizer) {
      virtualizer.scrollToOffset(virtualizer.getTotalSize() + 1000, { align: "end" });
      setTimeout(() => {
        if (scrollRef.current) scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
      }, 50);
    } else if (scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
    setTimeout(() => { isProgrammaticScrollRef.current = false; }, 150);
  }, [segmentCount, isRecording, isPaused, useVirtualization, virtualizer, scrollRef, isNearBottom, disableAutoScroll]);
}
