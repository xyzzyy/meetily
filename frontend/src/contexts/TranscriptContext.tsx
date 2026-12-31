'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback, useMemo, ReactNode, MutableRefObject } from 'react';
import { Transcript, TranscriptUpdate } from '@/types';
import { toast } from 'sonner';
import { useRecordingState } from './RecordingStateContext';
import { transcriptService } from '@/services/transcriptService';
import { recordingService } from '@/services/recordingService';
import { indexedDBService } from '@/services/indexedDBService';

interface TranscriptContextType {
  transcripts: Transcript[];
  transcriptsRef: MutableRefObject<Transcript[]>
  addTranscript: (update: TranscriptUpdate) => void;
  copyTranscript: () => void;
  flushBuffer: () => void;
  transcriptContainerRef: React.RefObject<HTMLDivElement>;
  meetingTitle: string;
  setMeetingTitle: (title: string) => void;
  clearTranscripts: () => void;
  currentMeetingId: string | null;
  markMeetingAsSaved: (savedMeetingId?: string | null) => Promise<void>;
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

  // Recording state context - provides backend-synced state
  const recordingState = useRecordingState();

  // Refs for transcript management
  const transcriptsRef = useRef<Transcript[]>(transcripts);
  const currentMeetingIdRef = useRef<string | null>(currentMeetingId);
  const isUserAtBottomRef = useRef<boolean>(true);
  const transcriptContainerRef = useRef<HTMLDivElement>(null);
  const finalFlushRef = useRef<(() => void) | null>(null);

  // Keep refs updated with current state
  useEffect(() => {
    transcriptsRef.current = transcripts;
  }, [transcripts]);

  useEffect(() => {
    currentMeetingIdRef.current = currentMeetingId;
  }, [currentMeetingId]);

  // Smart auto-scroll: Track user scroll position
  useEffect(() => {
    const handleScroll = () => {
      const container = transcriptContainerRef.current;
      if (!container) return;

      const { scrollTop, scrollHeight, clientHeight } = container;
      const isAtBottom = scrollTop + clientHeight >= scrollHeight - 10; // 10px tolerance
      isUserAtBottomRef.current = isAtBottom;
    };

    const container = transcriptContainerRef.current;
    if (container) {
      container.addEventListener('scroll', handleScroll);
      return () => container.removeEventListener('scroll', handleScroll);
    }
  }, []);

  // Auto-scroll when transcripts change (only if user is at bottom)
  useEffect(() => {
    // Only auto-scroll if user was at the bottom before new content
    if (isUserAtBottomRef.current && transcriptContainerRef.current) {
      // Wait for Framer Motion animation to complete (150ms) before scrolling
      // This ensures scrollHeight includes the full rendered height of the new transcript
      const scrollTimeout = setTimeout(() => {
        const container = transcriptContainerRef.current;
        if (container) {
          container.scrollTo({
            top: container.scrollHeight,
            behavior: 'smooth'
          });
        }
      }, 150); // Match Framer Motion transition duration

      return () => clearTimeout(scrollTimeout);
    }
  }, [transcripts]);

  // Initialize IndexedDB and listen for recording-started/stopped events
  useEffect(() => {
    let unlistenRecordingStarted: (() => void) | undefined;
    let unlistenRecordingStopped: (() => void) | undefined;
    let cancelled = false;

    // Storage warmup must not prevent recording lifecycle registration.
    // Each storage operation can retry initialization when it is needed.
    void indexedDBService.init().catch(error => {
      console.warn('Recovery storage initialization failed; a later operation can retry:', error);
    });

    const setupRecordingListeners = async () => {
      try {
        // Listen for recording-started event
        unlistenRecordingStarted = await recordingService.onRecordingStarted(async (payload) => {
          if (cancelled) return;
          try {
            // Generate unique meeting ID and update the ref synchronously so
            // transcript events arriving before React commits use the new ID.
            const meetingId = `meeting-${Date.now()}`;
            currentMeetingIdRef.current = meetingId;
            setCurrentMeetingId(meetingId);

            // Store in sessionStorage as fallback for markMeetingAsSaved
            sessionStorage.setItem('indexeddb_current_meeting_id', meetingId);
            console.log('[Recording Started] 💾 IndexedDB meeting ID stored:', meetingId);

            // Get meeting name
            const meetingName = await recordingService.getRecordingMeetingName();

            // Use a better fallback that matches the backend's naming pattern
            const effectiveTitle = meetingName || `Meeting ${new Date().toISOString().slice(0, 19).replace('T', '_').replace(/:/g, '-')}`;

            // Initialize meeting metadata in IndexedDB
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
          return;
        }

        // Listen for recording-stopped event
        unlistenRecordingStopped = await recordingService.onRecordingStopped(async (payload) => {
          if (cancelled) return;
          try {
            if (typeof indexedDBService.flushPendingTranscripts === 'function') {
              await indexedDBService.flushPendingTranscripts();
            }
            const activeMeetingId = currentMeetingId || sessionStorage.getItem('indexeddb_current_meeting_id');
            if (activeMeetingId) {
              // Update folder path in IndexedDB
              const metadata = await indexedDBService.getMeetingMetadata(activeMeetingId);

              if (metadata && payload.folder_path) {
                metadata.folderPath = payload.folder_path;
                await indexedDBService.saveMeetingMetadata(metadata);
              }
            }
          } catch (error) {
            console.error('Failed to update meeting metadata on stop:', error);
          }
        });
        if (cancelled) unlistenRecordingStopped();
      } catch (error) {
        console.error('Failed to setup recording listeners:', error);
      }
    };

    setupRecordingListeners();

    return () => {
      cancelled = true;
      if (unlistenRecordingStarted) {
        unlistenRecordingStarted();
      }
      if (unlistenRecordingStopped) {
        unlistenRecordingStopped();
      }
    };
  }, []);

  // Main transcript buffering logic with sequence_id ordering
  useEffect(() => {
    let unlistenFn: (() => void) | undefined;
    let transcriptCounter = 0;
    let transcriptBuffer = new Map<number, Transcript>();
    let lastProcessedSequence = 0;
    let processingTimer: NodeJS.Timeout | undefined;

    const processBufferedTranscripts = (forceFlush = false) => {
      const sortedTranscripts: Transcript[] = [];

      // Process all available sequential transcripts
      let nextSequence = lastProcessedSequence + 1;
      while (transcriptBuffer.has(nextSequence)) {
        const bufferedTranscript = transcriptBuffer.get(nextSequence)!;
        sortedTranscripts.push(bufferedTranscript);
        transcriptBuffer.delete(nextSequence);
        lastProcessedSequence = nextSequence;
        nextSequence++;
      }

      // Add any buffered transcripts that might be out of order
      const now = Date.now();
      const staleThreshold = 100;  // 100ms safety net only (serial workers = sequential order)
      const recentThreshold = 0;    // Show immediately - no delay needed with serial processing
      const staleTranscripts: Transcript[] = [];
      const recentTranscripts: Transcript[] = [];
      const forceFlushTranscripts: Transcript[] = [];

      for (const [sequenceId, transcript] of transcriptBuffer.entries()) {
        if (forceFlush) {
          // Force flush mode: process ALL remaining transcripts regardless of timing
          forceFlushTranscripts.push(transcript);
          transcriptBuffer.delete(sequenceId);
          console.log(`Force flush: processing transcript with sequence_id ${sequenceId}`);
        } else {
          const transcriptAge = now - parseInt(transcript.id.split('-')[0]);
          if (transcriptAge > staleThreshold) {
            // Process stale transcripts (>100ms old - safety net)
            staleTranscripts.push(transcript);
            transcriptBuffer.delete(sequenceId);
          } else if (transcriptAge >= recentThreshold) {
            // Process immediately (0ms threshold with serial workers)
            recentTranscripts.push(transcript);
            transcriptBuffer.delete(sequenceId);
            console.log(`Processing transcript with sequence_id ${sequenceId}, age: ${transcriptAge}ms`);
          }
        }
      }

      // Sort both stale and recent transcripts by chunk_start_time, then by sequence_id
      const sortTranscripts = (transcripts: Transcript[]) => {
        return transcripts.sort((a, b) => {
          const chunkTimeDiff = (a.chunk_start_time || 0) - (b.chunk_start_time || 0);
          if (chunkTimeDiff !== 0) return chunkTimeDiff;
          return (a.sequence_id || 0) - (b.sequence_id || 0);
        });
      };

      const sortedStaleTranscripts = sortTranscripts(staleTranscripts);
      const sortedRecentTranscripts = sortTranscripts(recentTranscripts);
      const sortedForceFlushTranscripts = sortTranscripts(forceFlushTranscripts);

      const allNewTranscripts = [...sortedTranscripts, ...sortedRecentTranscripts, ...sortedStaleTranscripts, ...sortedForceFlushTranscripts];

      if (allNewTranscripts.length > 0) {
        setTranscriptStore(prev => {
          const uniqueNewTranscripts: Transcript[] = [];
          let nextSeen: Set<number> | null = null;
          for (const transcript of allNewTranscripts) {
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
      }
    };

    // Assign final flush function to ref for external access
    finalFlushRef.current = () => processBufferedTranscripts(true);

    const setupListener = async () => {
      try {
        console.log('🔥 Setting up MAIN transcript listener during component initialization...');
        unlistenFn = await transcriptService.onTranscriptUpdate((update) => {
          const now = Date.now();
          console.log('🎯 MAIN LISTENER: Received transcript update:', {
            sequence_id: update.sequence_id,
            text: update.text.substring(0, 50) + '...',
            timestamp: update.timestamp,
            is_partial: update.is_partial,
            received_at: new Date(now).toISOString(),
            buffer_size_before: transcriptBuffer.size
          });

          // Check for duplicate sequence_id before processing
          if (transcriptBuffer.has(update.sequence_id)) {
            console.log('🚫 MAIN LISTENER: Duplicate sequence_id, skipping buffer:', update.sequence_id);
            return;
          }

          // Create transcript for buffer with NEW timestamp fields
          const newTranscript: Transcript = {
            id: `${Date.now()}-${transcriptCounter++}`,
            text: update.text,
            timestamp: update.timestamp,
            sequence_id: update.sequence_id,
            chunk_start_time: update.chunk_start_time,
            is_partial: update.is_partial,
            confidence: update.confidence,
            // NEW: Recording-relative timestamps for playback sync
            audio_start_time: update.audio_start_time,
            audio_end_time: update.audio_end_time,
            duration: update.duration,
            speaker_id: update.speaker_id,
            speaker_label: update.speaker_label,
            speaker_profile_id: update.speaker_profile_id,
            speaker_source: update.speaker_source,
            speaker_color: update.speaker_color,
            is_overlap: update.is_overlap,
            candidate_speaker_ids: update.candidate_speaker_ids,
            diarization_status: update.diarization_status,
            diarization_method: update.diarization_method,
            diarization_confidence: update.diarization_confidence,
          };

          // Add to buffer
          transcriptBuffer.set(update.sequence_id, newTranscript);
          console.log(`✅ MAIN LISTENER: Buffered transcript with sequence_id ${update.sequence_id}. Buffer size: ${transcriptBuffer.size}, Last processed: ${lastProcessedSequence}`);

          // Save to IndexedDB (non-blocking, batched)
          const activeMeetingId = currentMeetingIdRef.current || sessionStorage.getItem('indexeddb_current_meeting_id');
          if (activeMeetingId) {
            indexedDBService.saveTranscript(activeMeetingId, update)
              .catch(err => console.warn('IndexedDB save failed:', err));
          }

          // Clear any existing timer and set a new one
          if (processingTimer) {
            clearTimeout(processingTimer);
          }

          // Process buffer with minimal delay for immediate UI updates (serial workers = sequential order)
          processingTimer = setTimeout(processBufferedTranscripts, 10);
        });
        console.log('✅ MAIN transcript listener setup complete');
      } catch (error) {
        console.error('❌ Failed to setup MAIN transcript listener:', error);
        alert('Failed to setup transcript listener. Check console for details.');
      }
    };

    setupListener();
    console.log('Started enhanced listener setup');

    return () => {
      console.log('🧹 CLEANUP: Cleaning up MAIN transcript listener...');
      if (processingTimer) {
        clearTimeout(processingTimer);
        console.log('🧹 CLEANUP: Cleared processing timer');
      }
      if (unlistenFn) {
        unlistenFn();
      }
    };
  }, []);

  // Sync transcript history and meeting name from backend on reload
  // This fixes the issue where reloading during active recording causes state desync
  useEffect(() => {
    const syncFromBackend = async () => {
      // If recording is active and we have no local transcripts, sync from backend
      if (recordingState.isRecording && transcripts.length === 0) {
        try {
          console.log('[Reload Sync] Recording active after reload, syncing transcript history...');

          // Fetch transcript history from backend
          const history = await transcriptService.getTranscriptHistory();
          console.log(`[Reload Sync] Retrieved ${history.length} transcript segments from backend`);

          // Convert backend format to frontend Transcript format
          const formattedTranscripts: Transcript[] = history.map((segment: any) => ({
            id: segment.id,
            text: segment.text,
            timestamp: segment.display_time, // Use display_time for UI
            sequence_id: segment.sequence_id,
            chunk_start_time: segment.audio_start_time,
            is_partial: false, // History segments are always final
            confidence: segment.confidence,
            audio_start_time: segment.audio_start_time,
            audio_end_time: segment.audio_end_time,
            duration: segment.duration,
            speaker_id: segment.speaker_id,
            speaker_label: segment.speaker_label,
            speaker_profile_id: segment.speaker_profile_id,
            speaker_source: segment.speaker_source,
            speaker_color: segment.speaker_color,
            is_overlap: segment.is_overlap,
            candidate_speaker_ids: segment.candidate_speaker_ids,
            diarization_status: segment.diarization_status,
            diarization_method: segment.diarization_method,
            diarization_confidence: segment.diarization_confidence,
          }));

          setTranscriptStore({
            items: formattedTranscripts,
            seenIds: new Set(
              formattedTranscripts
                .map(t => t.sequence_id)
                .filter((id): id is number => id !== undefined)
            ),
          });
          console.log('[Reload Sync] ✅ Transcript history synced successfully');

          // Fetch meeting name from backend
          const meetingName = await recordingService.getRecordingMeetingName();
          if (meetingName) {
            console.log('[Reload Sync] Retrieved meeting name:', meetingName);
            setMeetingTitle(meetingName);
            console.log('[Reload Sync] ✅ Meeting title synced successfully');
          }
        } catch (error) {
          console.error('[Reload Sync] Failed to sync from backend:', error);
        }
      }
    };

    syncFromBackend();
  }, [recordingState.isRecording]); // Run when recording state changes

  // Manual transcript update handler (for RecordingControls component)
  const addTranscript = useCallback((update: TranscriptUpdate) => {
    console.log('🎯 addTranscript called with:', {
      sequence_id: update.sequence_id,
      text: update.text.substring(0, 50) + '...',
      timestamp: update.timestamp,
      is_partial: update.is_partial
    });

    const newTranscript: Transcript = {
      id: update.sequence_id ? update.sequence_id.toString() : Date.now().toString(),
      text: update.text,
      timestamp: update.timestamp,
      sequence_id: update.sequence_id || 0,
      chunk_start_time: update.chunk_start_time,
      is_partial: update.is_partial,
      confidence: update.confidence,
      audio_start_time: update.audio_start_time,
      audio_end_time: update.audio_end_time,
      duration: update.duration,
      speaker_id: update.speaker_id,
      speaker_label: update.speaker_label,
      speaker_profile_id: update.speaker_profile_id,
      speaker_source: update.speaker_source,
      speaker_color: update.speaker_color,
      is_overlap: update.is_overlap,
      candidate_speaker_ids: update.candidate_speaker_ids,
      diarization_status: update.diarization_status,
      diarization_method: update.diarization_method,
      diarization_confidence: update.diarization_confidence,
    };

    setTranscriptStore(prev => {
      // Check if this transcript already exists
      const exists = prev.items.some(
        t => t.text === update.text && t.timestamp === update.timestamp
      );
      if (exists) {
        return prev;
      }

      const updated = [...prev.items, newTranscript];
      updated.sort((a, b) => (a.sequence_id || 0) - (b.sequence_id || 0));
      const nextSeen = new Set(prev.seenIds);
      if (newTranscript.sequence_id !== undefined) {
        nextSeen.add(newTranscript.sequence_id);
      }

      return { items: updated, seenIds: nextSeen };
    });
  }, []);

  // Copy transcript to clipboard with recording-relative timestamps
  const copyTranscript = useCallback(() => {
    // Format timestamps as recording-relative [MM:SS] instead of wall-clock time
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
    navigator.clipboard.writeText(fullTranscript);

    toast.success("Transcript copied to clipboard");
  }, [transcripts]);

  // Force flush buffer (for final transcript processing)
  const flushBuffer = useCallback(() => {
    if (finalFlushRef.current) {
      console.log('🔄 Flushing transcript buffer...');
      finalFlushRef.current();
    }
  }, []);

  // Clear transcripts (used when starting new recording)
  const clearTranscripts = useCallback(() => {
    setTranscriptStore(EMPTY_TRANSCRIPT_STORE);
    // Don't clear currentMeetingId here - it will be set by recording-started event
  }, []);

  // Mark current meeting as saved in IndexedDB
  const markMeetingAsSaved = useCallback(async (savedMeetingId?: string | null) => {
    // A stop can name its original recording after another one has started.
    const meetingId = savedMeetingId === undefined
      ? currentMeetingId || sessionStorage.getItem('indexeddb_current_meeting_id')
      : savedMeetingId;

    if (!meetingId) {
      console.error('[IndexedDB] ❌ Cannot mark meeting as saved: No meeting ID available!');
      return;
    }

    try {
      await indexedDBService.markMeetingSaved(meetingId);

      // A new recording may have started while IndexedDB was being updated.
      if (currentMeetingIdRef.current === meetingId) {
        currentMeetingIdRef.current = null;
      }
      setCurrentMeetingId(current => current === meetingId ? null : current);
      if (sessionStorage.getItem('indexeddb_current_meeting_id') === meetingId) {
        sessionStorage.removeItem('indexeddb_current_meeting_id');
      }
    } catch (error) {
      console.error('[IndexedDB] ❌ Failed to mark meeting as saved:', error);
    }
  }, [currentMeetingId]);

  const value = useMemo<TranscriptContextType>(() => ({
    transcripts,
    transcriptsRef,
    addTranscript,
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
    addTranscript,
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
