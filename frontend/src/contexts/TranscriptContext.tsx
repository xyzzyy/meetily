'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback, useMemo, ReactNode, MutableRefObject } from 'react';
import { Transcript } from '@/types';
import { toast } from 'sonner';
import { useRecordingState } from './RecordingStateContext';
import { transcriptService } from '@/services/transcriptService';
import { recordingService } from '@/services/recordingService';
import { indexedDBService } from '@/services/indexedDBService';

interface TranscriptContextType {
  transcripts: Transcript[];
  transcriptsRef: MutableRefObject<Transcript[]>
  copyTranscript: () => Promise<void>;
  flushBuffer: () => void;
  transcriptContainerRef: React.RefObject<HTMLDivElement>;
  meetingTitle: string;
  setMeetingTitle: (title: string) => void;
  clearTranscripts: () => void;
  currentMeetingId: string | null;
  markMeetingAsSaved: (savedMeetingId: string | null) => Promise<void>;
}

const TranscriptContext = createContext<TranscriptContextType | undefined>(undefined);

interface TranscriptStoreState {
  items: Transcript[];
  seenIds: Set<number>;
}

const EMPTY_TRANSCRIPT_STORE: TranscriptStoreState = {
  items: [],
  seenIds: new Set(),
};

export function TranscriptProvider({ children }: { children: ReactNode }) {
  const [transcriptStore, setTranscriptStore] = useState<TranscriptStoreState>(EMPTY_TRANSCRIPT_STORE);
  const transcripts = transcriptStore.items;
  const [meetingTitle, setMeetingTitle] = useState('+ New Call');
  const [currentMeetingId, setCurrentMeetingId] = useState<string | null>(null);

  const recordingState = useRecordingState();

  const transcriptsRef = useRef<Transcript[]>(transcripts);
  const currentMeetingIdRef = useRef<string | null>(currentMeetingId);
  const isUserAtBottomRef = useRef<boolean>(true);
  const transcriptContainerRef = useRef<HTMLDivElement>(null);
  const attachedContainerRef = useRef<HTMLDivElement | null>(null);
  const handleScrollRef = useRef<(() => void) | null>(null);
  const finalFlushRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    transcriptsRef.current = transcripts;
  }, [transcripts]);

  useEffect(() => {
    currentMeetingIdRef.current = currentMeetingId;
  }, [currentMeetingId]);

  // Smart auto-scroll: attach once the scroll container actually mounts (layout gates
  // children behind onboarding load, so a mount-only [] effect sees a null ref).
  useEffect(() => {
    const container = transcriptContainerRef.current;
    if (container !== attachedContainerRef.current) {
      if (attachedContainerRef.current && handleScrollRef.current) {
        attachedContainerRef.current.removeEventListener('scroll', handleScrollRef.current);
      }
      attachedContainerRef.current = container;
      if (container) {
        const handleScroll = () => {
          isUserAtBottomRef.current = container.scrollTop + container.clientHeight >= container.scrollHeight - 10;
        };
        handleScrollRef.current = handleScroll;
        container.addEventListener('scroll', handleScroll, { passive: true });
        handleScroll();
      } else {
        handleScrollRef.current = null;
      }
    }

    if (isUserAtBottomRef.current && container) {
      // Wait for Framer Motion animation to complete (150ms) before scrolling
      // This ensures scrollHeight includes the full rendered height of the new transcript
      const scrollTimeout = setTimeout(() => {
        const current = transcriptContainerRef.current;
        if (current) {
          current.scrollTo({
            top: current.scrollHeight,
            behavior: 'smooth'
          });
        }
      }, 150);

      return () => clearTimeout(scrollTimeout);
    }
  }, [transcripts]);

  useEffect(() => {
    return () => {
      if (attachedContainerRef.current && handleScrollRef.current) {
        attachedContainerRef.current.removeEventListener('scroll', handleScrollRef.current);
        attachedContainerRef.current = null;
        handleScrollRef.current = null;
      }
    };
  }, []);

  useEffect(() => {
    let unlistenRecordingStarted: (() => void) | undefined;
    let cancelled = false;

    // Storage warmup must not prevent recording lifecycle registration.
    // Each storage operation can retry initialization when it is needed.
    void indexedDBService.init().catch(error => {
      console.warn('Recovery storage initialization failed; a later operation can retry:', error);
    });

    const setupRecordingListeners = async () => {
      try {
        unlistenRecordingStarted = await recordingService.onRecordingStarted(async (payload) => {
          if (cancelled) return;
          try {
            const meetingId = `meeting-${Date.now()}`;
            setCurrentMeetingId(meetingId);

            // Store in sessionStorage as fallback for markMeetingAsSaved
            sessionStorage.setItem('indexeddb_current_meeting_id', meetingId);

            const meetingName = await recordingService.getRecordingMeetingName();

            // Use a better fallback that matches the backend's naming pattern
            const effectiveTitle = meetingName || `Meeting ${new Date().toISOString().slice(0, 19).replace('T', '_').replace(/:/g, '-')}`;

            await indexedDBService.saveMeetingMetadata({
              meetingId,
              title: effectiveTitle,
              startTime: Date.now(),
              lastUpdated: Date.now(),
              transcriptCount: 0,
              savedToSQLite: false,
              // Saved with the record so a crash can never leave it without the folder
              folderPath: payload?.folder_path ?? undefined
            });

            // Synchronize meeting title to state (fixes tray stop title issue)
            setMeetingTitle(effectiveTitle);
          } catch (error) {
            console.error('Failed to initialize meeting in IndexedDB:', error);
          }
        });
        if (cancelled) {
          unlistenRecordingStarted();
        }
      } catch (error) {
        console.error('Failed to setup recording listeners:', error);
      }
    };

    setupRecordingListeners();

    return () => {
      cancelled = true;
      unlistenRecordingStarted?.();
    };
  }, []);

  useEffect(() => {
    let unlistenFn: (() => void) | undefined;
    let transcriptCounter = 0;
    const transcriptBuffer = new Map<number, Transcript>();
    let processingTimer: NodeJS.Timeout | undefined;

    const flushTranscriptBuffer = () => {
      if (transcriptBuffer.size === 0) return;
      const incoming = Array.from(transcriptBuffer.values());
      transcriptBuffer.clear();

      setTranscriptStore(prev => {
        const uniqueNewTranscripts: Transcript[] = [];
        let nextSeen: Set<number> | null = null;
        for (const transcript of incoming) {
          if (transcript.sequence_id === undefined) continue;
          const alreadySeen = nextSeen
            ? nextSeen.has(transcript.sequence_id)
            : prev.seenIds.has(transcript.sequence_id);
          if (!alreadySeen) {
            if (!nextSeen) nextSeen = new Set(prev.seenIds);
            nextSeen.add(transcript.sequence_id);
            uniqueNewTranscripts.push(transcript);
          }
        }

        if (uniqueNewTranscripts.length === 0 || !nextSeen) {
          return prev;
        }

        // O(1) append fast path when incoming segments are already chronologically ordered
        const lastPrev = prev.items.length > 0 ? prev.items[prev.items.length - 1] : null;
        let inOrder = true;
        let prevChunk = lastPrev ? (lastPrev.chunk_start_time || 0) : -Infinity;
        let prevSeq = lastPrev ? (lastPrev.sequence_id || 0) : -Infinity;
        for (const t of uniqueNewTranscripts) {
          const c = t.chunk_start_time || 0;
          const s = t.sequence_id || 0;
          if (c < prevChunk || (c === prevChunk && s < prevSeq)) {
            inOrder = false;
            break;
          }
          prevChunk = c;
          prevSeq = s;
        }

        const combined = [...prev.items, ...uniqueNewTranscripts];
        if (!inOrder) {
          combined.sort((a, b) => {
            const chunkTimeDiff = (a.chunk_start_time || 0) - (b.chunk_start_time || 0);
            if (chunkTimeDiff !== 0) return chunkTimeDiff;
            return (a.sequence_id || 0) - (b.sequence_id || 0);
          });
        }

        return { items: combined, seenIds: nextSeen };
      });
    };

    finalFlushRef.current = flushTranscriptBuffer;

    const setupListener = async () => {
      try {
        unlistenFn = await transcriptService.onTranscriptUpdate((update) => {
          if (transcriptBuffer.has(update.sequence_id)) {
            return;
          }

          transcriptBuffer.set(update.sequence_id, {
            ...update,
            id: `${Date.now()}-${transcriptCounter++}`,
          });

          const activeMeetingId = currentMeetingIdRef.current || sessionStorage.getItem('indexeddb_current_meeting_id');
          if (activeMeetingId) {
            indexedDBService.saveTranscript(activeMeetingId, update)
              .catch(err => console.warn('IndexedDB save failed:', err));
          }

          if (processingTimer) {
            clearTimeout(processingTimer);
          }

          processingTimer = setTimeout(flushTranscriptBuffer, 10);
        });
      } catch (error) {
        console.error('Failed to setup transcript listener:', error);
        alert('Failed to setup transcript listener. Check console for details.');
      }
    };

    setupListener();

    return () => {
      if (processingTimer) {
        clearTimeout(processingTimer);
      }
      unlistenFn?.();
    };
  }, []);

  // Sync transcript history and meeting name from backend on reload
  useEffect(() => {
    const syncFromBackend = async () => {
      if (recordingState.isRecording && transcripts.length === 0) {
        try {
          const history = await transcriptService.getTranscriptHistory();
          const formattedTranscripts: Transcript[] = history.map((segment: any) => ({
            ...segment,
            timestamp: segment.display_time,
            chunk_start_time: segment.audio_start_time,
            is_partial: false,
          }));

          setTranscriptStore({
            items: formattedTranscripts,
            seenIds: new Set(
              formattedTranscripts
                .map(t => t.sequence_id)
                .filter((id): id is number => id !== undefined)
            ),
          });

          const meetingName = await recordingService.getRecordingMeetingName();
          if (meetingName) {
            setMeetingTitle(meetingName);
          }
        } catch (error) {
          console.error('[Reload Sync] Failed to sync from backend:', error);
        }
      }
    };

    syncFromBackend();
  }, [recordingState.isRecording]);

  const copyTranscript = useCallback(async () => {
    const formatTime = (seconds: number | undefined): string => {
      if (seconds === undefined) return '[--:--]';
      const totalSecs = Math.floor(seconds);
      const mins = Math.floor(totalSecs / 60);
      const secs = totalSecs % 60;
      return `[${mins.toString().padStart(2, '0')}:${secs.toString().padStart(2, '0')}]`;
    };

    const fullTranscript = transcripts
      .map(t => {
        const speaker = t.is_overlap
          ? 'Multiple speakers'
          : (t.speaker_label || undefined);
        const speakerPrefix = speaker ? ` ${speaker}:` : '';
        return `${formatTime(t.audio_start_time)}${speakerPrefix} ${t.text}`;
      })
      .join('\n');
    try {
      await navigator.clipboard.writeText(fullTranscript);
      toast.success("Transcript copied to clipboard");
    } catch (error) {
      console.error('Failed to copy transcript:', error);
      toast.error("Failed to copy transcript");
    }
  }, [transcripts]);

  const flushBuffer = useCallback(() => {
    finalFlushRef.current?.();
  }, []);

  const clearTranscripts = useCallback(() => {
    setTranscriptStore(EMPTY_TRANSCRIPT_STORE);
  }, []);

  const markMeetingAsSaved = useCallback(async (savedMeetingId: string | null) => {
    if (!savedMeetingId) {
      console.error('[IndexedDB] Cannot mark meeting as saved: No meeting ID available!');
      return;
    }

    try {
      await indexedDBService.markMeetingSaved(savedMeetingId);

      // A new recording may have started while IndexedDB was being updated.
      setCurrentMeetingId(current => current === savedMeetingId ? null : current);
      if (sessionStorage.getItem('indexeddb_current_meeting_id') === savedMeetingId) {
        sessionStorage.removeItem('indexeddb_current_meeting_id');
      }
    } catch (error) {
      console.error('[IndexedDB] Failed to mark meeting as saved:', error);
    }
  }, []);

  const value = useMemo<TranscriptContextType>(() => ({
    transcripts,
    transcriptsRef,
    copyTranscript,
    flushBuffer,
    transcriptContainerRef,
    meetingTitle,
    setMeetingTitle,
    clearTranscripts,
    currentMeetingId,
    markMeetingAsSaved,
  }), [
    transcripts,
    copyTranscript,
    flushBuffer,
    meetingTitle,
    clearTranscripts,
    currentMeetingId,
    markMeetingAsSaved,
  ]);

  return (
    <TranscriptContext.Provider value={value}>
      {children}
    </TranscriptContext.Provider>
  );
}

export function useTranscripts() {
  const context = useContext(TranscriptContext);
  if (context === undefined) {
    throw new Error('useTranscripts must be used within a TranscriptProvider');
  }
  return context;
}
