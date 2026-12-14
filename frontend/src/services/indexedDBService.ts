/**
 * IndexedDB Service for Transcript Recovery
 * Provides browser-based persistence for meeting transcripts and metadata
 * to enable recovery after app crashes or unexpected closures.
 */

// Database schema interfaces
export interface MeetingMetadata {
  meetingId: string;          // Primary key: "meeting-{timestamp}"
  title: string;              // Meeting title
  startTime: number;          // Unix timestamp (ms)
  lastUpdated: number;        // Unix timestamp (ms)
  transcriptCount: number;    // Number of transcript segments
  savedToSQLite: boolean;     // Flag: saved to backend DB
  folderPath?: string;        // Path to recording folder
}

export interface StoredTranscript {
  id?: number;                // Auto-increment primary key
  meetingId: string;          // Foreign key to meetings store
  text: string;               // Transcript text
  timestamp: string;          // ISO 8601 timestamp
  confidence: number;         // Whisper confidence score
  sequenceId: number;         // Sequence number for ordering
  storedAt: number;           // Unix timestamp when saved
  audio_start_time?: number;  // Recording-relative start time in seconds
  audio_end_time?: number;    // Recording-relative end time in seconds
  duration?: number;          // Duration in seconds
  [key: string]: any;         // Allow additional fields from TranscriptUpdate
}

class IndexedDBService {
  private db: IDBDatabase | null = null;
  private readonly DB_NAME = 'MeetilyRecoveryDB';
  private readonly DB_VERSION = 1;
  private initPromise: Promise<void> | null = null;
  private pendingTranscripts: StoredTranscript[] = [];
  private flushTimer: ReturnType<typeof setTimeout> | null = null;
  private flushInFlight: Promise<void> | null = null;
  private lastFlushAt = 0;
  private readonly BATCH_FLUSH_DELAY_MS = 1000;
  private readonly BATCH_FLUSH_SIZE = 20;

  /**
   * Initialize database connection
   */
  async init(): Promise<void> {
    // Return existing promise if initialization is in progress
    if (this.initPromise) {
      return this.initPromise;
    }

    // Return immediately if already initialized
    if (this.db) {
      return Promise.resolve();
    }

    this.initPromise = new Promise<void>((resolve, reject) => {
      try {
        const request = indexedDB.open(this.DB_NAME, this.DB_VERSION);

        request.onerror = () => {
          console.error('Failed to open IndexedDB:', request.error);
          reject(request.error);
        };

        request.onsuccess = () => {
          this.db = request.result;
          resolve();
        };

        request.onupgradeneeded = (event) => {
          const db = (event.target as IDBOpenDBRequest).result;

          // Create meetings store
          if (!db.objectStoreNames.contains('meetings')) {
            const meetingsStore = db.createObjectStore('meetings', { keyPath: 'meetingId' });
            meetingsStore.createIndex('lastUpdated', 'lastUpdated', { unique: false });
            meetingsStore.createIndex('savedToSQLite', 'savedToSQLite', { unique: false });
          }

          // Create transcripts store
          if (!db.objectStoreNames.contains('transcripts')) {
            const transcriptsStore = db.createObjectStore('transcripts', {
              keyPath: 'id',
              autoIncrement: true
            });
            transcriptsStore.createIndex('meetingId', 'meetingId', { unique: false });
            transcriptsStore.createIndex('storedAt', 'storedAt', { unique: false });
          }
        };
      } catch (error) {
        console.error('Exception during IndexedDB initialization:', error);
        reject(error);
      }
    }).catch((error) => {
      // Share an open attempt, but let a later call retry after failure.
      this.initPromise = null;
      throw error;
    });

    return this.initPromise;
  }

  // Meeting operations

  /**
   * Save or update meeting metadata
   */
  async saveMeetingMetadata(metadata: MeetingMetadata): Promise<void> {
    try {
      if (!this.db) await this.init();

      const transaction = this.db!.transaction(['meetings'], 'readwrite');
      const store = transaction.objectStore('meetings');

      await new Promise<void>((resolve, reject) => {
        const request = store.put(metadata);
        request.onsuccess = () => resolve();
        request.onerror = () => reject(request.error);
      });
    } catch (error) {
      console.warn('Failed to save meeting metadata to IndexedDB:', error);
      // Fail silently - don't interrupt recording
    }
  }

  /**
   * Get meeting metadata by ID
   */
  async getMeetingMetadata(meetingId: string): Promise<MeetingMetadata | null> {
    try {
      if (!this.db) await this.init();

      const transaction = this.db!.transaction(['meetings'], 'readonly');
      const store = transaction.objectStore('meetings');

      return new Promise((resolve, reject) => {
        const request = store.get(meetingId);
        request.onsuccess = () => resolve(request.result || null);
        request.onerror = () => reject(request.error);
      });
    } catch (error) {
      console.error('Failed to get meeting metadata from IndexedDB:', error);
      return null;
    }
  }

  /**
   * Get all unsaved meetings (savedToSQLite = false)
   */
  async getAllMeetings(): Promise<MeetingMetadata[]> {
    try {
      await this.flushPendingTranscripts();
      if (!this.db) await this.init();

      const transaction = this.db!.transaction(['meetings'], 'readonly');
      const store = transaction.objectStore('meetings');

      return new Promise((resolve, reject) => {
        const request = store.getAll();
        request.onsuccess = () => {
          const allMeetings = request.result as MeetingMetadata[];
          // Filter for unsaved meetings (savedToSQLite = false)
          const unsavedMeetings = allMeetings.filter(m => m.savedToSQLite === false);

          // Sort by most recent first
          unsavedMeetings.sort((a, b) => b.lastUpdated - a.lastUpdated);
          resolve(unsavedMeetings);
        };
        request.onerror = () => reject(request.error);
      });
    } catch (error) {
      console.error('Failed to get meetings from IndexedDB:', error);
      return [];
    }
  }

  /**
   * Mark meeting as saved to SQLite
   */
  async markMeetingSaved(meetingId: string): Promise<void> {
    try {
      await this.flushPendingTranscripts(true);
      if (!this.db) await this.init();

      const transaction = this.db!.transaction(['meetings'], 'readwrite');
      const store = transaction.objectStore('meetings');

      return new Promise((resolve, reject) => {
        const getRequest = store.get(meetingId);
        getRequest.onsuccess = () => {
          const meeting = getRequest.result;
          if (meeting) {
            meeting.savedToSQLite = true;
            meeting.lastUpdated = Date.now();
            const putRequest = store.put(meeting);
            putRequest.onsuccess = () => resolve();
            putRequest.onerror = () => reject(putRequest.error);
          } else {
            resolve();
          }
        };
        getRequest.onerror = () => reject(getRequest.error);
      });
    } catch (error) {
      console.warn('Failed to mark meeting as saved:', error);
    }
  }

  /**
   * Delete meeting and all its transcripts
   */
  async deleteMeeting(meetingId: string): Promise<void> {
    try {
      await this.flushPendingTranscripts();
      if (!this.db) await this.init();

      const transaction = this.db!.transaction(['meetings', 'transcripts'], 'readwrite');
      const meetingsStore = transaction.objectStore('meetings');
      const transcriptsStore = transaction.objectStore('transcripts');

      // Delete transcripts
      await this.deleteTranscriptsForMeetingInternal(transcriptsStore, meetingId);

      // Delete meeting
      await new Promise<void>((resolve, reject) => {
        const request = meetingsStore.delete(meetingId);
        request.onsuccess = () => resolve();
        request.onerror = () => reject(request.error);
      });
    } catch (error) {
      console.error('Failed to delete meeting from IndexedDB:', error);
      throw error;
    }
  }

  // Transcript operations

  /**
   * Queue a transcript segment for batched persistence in IndexedDB.
   * Flushes immediately when idle (>1s since last flush) or batch reaches 20 items,
   * and batches rapid bursts within a 1s window into a single IndexedDB transaction.
   */
  async saveTranscript(meetingId: string, transcript: any): Promise<void> {
    const now = Date.now();
    this.pendingTranscripts.push({
      ...transcript,
      meetingId,
      storedAt: now,
    });

    const canDefer = typeof setTimeout === 'function';
    const shouldFlushNow =
      !canDefer ||
      this.pendingTranscripts.length >= this.BATCH_FLUSH_SIZE ||
      (!this.flushTimer && !this.flushInFlight && now - this.lastFlushAt >= this.BATCH_FLUSH_DELAY_MS);

    if (shouldFlushNow) {
      await this.flushPendingTranscripts();
      return;
    }

    if (!this.flushTimer) {
      this.flushTimer = setTimeout(() => {
        this.flushTimer = null;
        void this.flushPendingTranscripts();
      }, this.BATCH_FLUSH_DELAY_MS);
    }
  }

  /**
   * Commit all queued transcript segments in a single IndexedDB transaction.
   * Retains the batch for retry if the transaction aborts or errors.
   */
  async flushPendingTranscripts(rethrow = false): Promise<void> {
    if (this.flushTimer && typeof clearTimeout === 'function') {
      clearTimeout(this.flushTimer);
      this.flushTimer = null;
    }
    while (this.flushInFlight) {
      await this.flushInFlight;
    }
    if (this.pendingTranscripts.length === 0) {
      return;
    }

    const batch = this.pendingTranscripts;
    this.pendingTranscripts = [];

    let flushError: unknown = null;
    const run = async () => {
      try {
        if (!this.db) await this.init();

        const countsByMeeting = new Map<string, number>();
        for (const item of batch) {
          countsByMeeting.set(item.meetingId, (countsByMeeting.get(item.meetingId) ?? 0) + 1);
        }

        const transaction = this.db!.transaction(['transcripts', 'meetings'], 'readwrite');
        const transcriptsStore = transaction.objectStore('transcripts');
        const meetingsStore = transaction.objectStore('meetings');
        const supportsTxLifecycle =
          'oncomplete' in transaction || typeof (transaction as any).addEventListener === 'function';

        const txDone = supportsTxLifecycle
          ? new Promise<void>((resolve, reject) => {
              transaction.oncomplete = () => resolve();
              transaction.onerror = () => reject(transaction.error ?? new Error('IndexedDB transaction error'));
              transaction.onabort = () => reject(transaction.error ?? new Error('IndexedDB transaction aborted'));
            })
          : null;

        const addPromises = batch.map((storedTranscript) =>
          new Promise<void>((resolve, reject) => {
            const request = transcriptsStore.add(storedTranscript);
            request.onsuccess = () => resolve();
            request.onerror = () => reject(request.error);
          })
        );

        const now = Date.now();
        const metadataPromises = Array.from(countsByMeeting.entries()).map(([meetingId, addedCount]) =>
          new Promise<void>((resolve, reject) => {
            const getReq = meetingsStore.get(meetingId);
            getReq.onsuccess = () => {
              const meeting = getReq.result as MeetingMetadata | undefined;
              if (!meeting) {
                resolve();
                return;
              }
              meeting.lastUpdated = now;
              meeting.transcriptCount += addedCount;
              const putReq = meetingsStore.put(meeting);
              putReq.onsuccess = () => resolve();
              putReq.onerror = () => reject(putReq.error);
            };
            getReq.onerror = () => reject(getReq.error);
          })
        );

        const allPromises = txDone
          ? [...addPromises, ...metadataPromises, txDone]
          : [...addPromises, ...metadataPromises];
        await Promise.all(allPromises);
        this.lastFlushAt = Date.now();
      } catch (error) {
        // Restore uncommitted batch at the front of the queue so a later flush can retry.
        this.pendingTranscripts = [...batch, ...this.pendingTranscripts];
        flushError = error;
        console.warn('Failed to flush transcript batch to IndexedDB:', error);
      }
    };

    this.flushInFlight = run().finally(() => {
      this.flushInFlight = null;
    });
    await this.flushInFlight;
    if (rethrow && flushError) {
      throw flushError;
    }
  }

  /**
   * Get all transcripts for a meeting
   */
  async getTranscripts(meetingId: string): Promise<StoredTranscript[]> {
    try {
      await this.flushPendingTranscripts();
      if (!this.db) await this.init();

      const transaction = this.db!.transaction(['transcripts'], 'readonly');
      const store = transaction.objectStore('transcripts');
      const index = store.index('meetingId');

      return new Promise((resolve, reject) => {
        const request = index.getAll(meetingId);
        request.onsuccess = () => {
          const transcripts = request.result as StoredTranscript[];
          // Sort by sequence ID
          transcripts.sort((a, b) => a.sequenceId - b.sequenceId);
          resolve(transcripts);
        };
        request.onerror = () => reject(request.error);
      });
    } catch (error) {
      console.error('Failed to get transcripts from IndexedDB:', error);
      return [];
    }
  }

  /**
   * Get transcript count for a meeting
   */
  async getTranscriptCount(meetingId: string): Promise<number> {
    try {
      await this.flushPendingTranscripts();
      if (!this.db) await this.init();

      const transaction = this.db!.transaction(['transcripts'], 'readonly');
      const store = transaction.objectStore('transcripts');
      const index = store.index('meetingId');

      return new Promise((resolve, reject) => {
        const request = index.count(meetingId);
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
    } catch (error) {
      console.error('Failed to get transcript count from IndexedDB:', error);
      return 0;
    }
  }

  // Cleanup operations

  /**
   * Delete meetings older than cutoffTime using the lastUpdated index.
   */
  private async deleteMeetingsOlderThan(cutoffTime: number, savedOnly: boolean): Promise<number> {
    if (!this.db) await this.init();

    const transaction = this.db!.transaction(['meetings', 'transcripts'], 'readwrite');
    const meetingsStore = transaction.objectStore('meetings');
    const transcriptsStore = transaction.objectStore('transcripts');
    const lastUpdatedIndex = meetingsStore.index('lastUpdated');

    const staleMeetings = await new Promise<MeetingMetadata[]>((resolve, reject) => {
      const request = lastUpdatedIndex.getAll(IDBKeyRange.upperBound(cutoffTime, true));
      request.onsuccess = () => resolve(request.result as MeetingMetadata[]);
      request.onerror = () => reject(request.error);
    });

    let deletedCount = 0;
    for (const meeting of staleMeetings) {
      if (savedOnly && meeting.savedToSQLite !== true) continue;
      await this.deleteTranscriptsForMeetingInternal(transcriptsStore, meeting.meetingId);
      await new Promise<void>((resolve, reject) => {
        const request = meetingsStore.delete(meeting.meetingId);
        request.onsuccess = () => resolve();
        request.onerror = () => reject(request.error);
      });
      deletedCount++;
    }
    return deletedCount;
  }

  /**
   * Delete meetings older than specified days
   */
  async deleteOldMeetings(daysOld: number): Promise<number> {
    try {
      const cutoffTime = Date.now() - (daysOld * 24 * 60 * 60 * 1000);
      return await this.deleteMeetingsOlderThan(cutoffTime, false);
    } catch (error) {
      console.error('Failed to delete old meetings:', error);
      return 0;
    }
  }

  /**
   * Delete saved meetings older than specified hours
   */
  async deleteSavedMeetings(hoursOld: number): Promise<number> {
    try {
      const cutoffTime = Date.now() - (hoursOld * 60 * 60 * 1000);
      return await this.deleteMeetingsOlderThan(cutoffTime, true);
    } catch (error) {
      console.error('Failed to delete saved meetings:', error);
      return 0;
    }
  }

  /**
   * Helper to delete all transcripts for a meeting
   */
  private async deleteTranscriptsForMeetingInternal(
    transcriptsStore: IDBObjectStore,
    meetingId: string
  ): Promise<void> {
    const index = transcriptsStore.index('meetingId');

    return new Promise((resolve, reject) => {
      const request = index.openCursor(IDBKeyRange.only(meetingId));

      request.onsuccess = (event) => {
        const cursor = (event.target as IDBRequest<IDBCursorWithValue>).result;
        if (cursor) {
          cursor.delete();
          cursor.continue();
        } else {
          resolve();
        }
      };

      request.onerror = () => reject(request.error);
    });
  }
}

// Export singleton instance
export const indexedDBService = new IndexedDBService();
