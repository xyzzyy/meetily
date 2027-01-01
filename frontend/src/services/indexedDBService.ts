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
  confidence?: number;        // Whisper confidence score, when reported
  sequenceId: number;         // Sequence number for ordering
  storedAt: number;           // Unix timestamp when saved
  audio_start_time?: number;  // Recording-relative start time in seconds
  audio_end_time?: number;    // Recording-relative end time in seconds
  duration?: number;          // Duration in seconds
  [key: string]: any;         // Allow additional fields from TranscriptUpdate
}

function requestResult<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

class IndexedDBService {
  private db: IDBDatabase | null = null;
  private readonly DB_NAME = 'MeetilyRecoveryDB';
  private readonly DB_VERSION = 1;
  private initPromise: Promise<void> | null = null;
  /** Accepted rows that no committed transaction holds yet. */
  private pendingTranscripts: StoredTranscript[] = [];
  /** Settles when the last queued operation finishes. */
  private queueTail: Promise<void> = Promise.resolve();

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

  // Operation queue

  /**
   * Run one storage operation at a time, in call order. Each operation starts by
   * writing the pending rows, so it sees every row accepted before it. If that
   * write fails, the rows stay in `pendingTranscripts` and the operation runs.
   */
  private enqueue<T>(operation: () => Promise<T>): Promise<T> {
    const result = this.queueTail.then(async () => {
      await this.writePendingTranscripts();
      return operation();
    });
    this.queueTail = result.then(() => {}, () => {});
    return result;
  }

  /** Run `body` in one transaction. Resolves after the commit, or rejects after the abort. */
  private async transact<T>(
    stores: string[],
    mode: IDBTransactionMode,
    body: (transaction: IDBTransaction) => Promise<T>
  ): Promise<T> {
    await this.init();
    const transaction = this.db!.transaction(stores, mode);
    const committed = new Promise<void>((resolve, reject) => {
      transaction.oncomplete = () => resolve();
      transaction.onabort = () => reject(transaction.error ?? new Error('IndexedDB transaction aborted'));
    });
    committed.catch(() => {}); // The abort can come before the await below.
    let result: T;
    try {
      result = await body(transaction);
    } catch (error) {
      try {
        transaction.abort();
      } catch {
        // A failed request already aborted it.
      }
      await committed.catch(() => {});
      throw error;
    }
    await committed;
    return result;
  }

  private async writePendingTranscripts(): Promise<void> {
    const rows = [...this.pendingTranscripts];
    if (rows.length === 0) return;
    try {
      await this.transact(['transcripts', 'meetings'], 'readwrite', async (transaction) => {
        const transcripts = transaction.objectStore('transcripts');
        await Promise.all(rows.map(async (row) => requestResult(transcripts.add(row))));

        const meetings = transaction.objectStore('meetings');
        for (const meetingId of new Set(rows.map((row) => row.meetingId))) {
          const meeting: MeetingMetadata | undefined = await requestResult(meetings.get(meetingId));
          if (!meeting) continue;
          meeting.lastUpdated = Date.now();
          meeting.transcriptCount += rows.filter((row) => row.meetingId === meetingId).length;
          await requestResult(meetings.put(meeting));
        }
      });
      const written = new Set(rows);
      this.pendingTranscripts = this.pendingTranscripts.filter((row) => !written.has(row));
    } catch (error) {
      console.warn('Failed to write transcripts to IndexedDB; the next operation retries:', error);
    }
  }

  // Meeting operations

  /**
   * Save or update meeting metadata
   */
  async saveMeetingMetadata(metadata: MeetingMetadata): Promise<void> {
    try {
      await this.enqueue(() => this.transact(['meetings'], 'readwrite', (transaction) =>
        requestResult(transaction.objectStore('meetings').put(metadata))
      ));
    } catch (error) {
      console.warn('Failed to save meeting metadata to IndexedDB:', error);
      // Fail silently - don't interrupt recording
    }
  }

  /**
   * Get meeting metadata by ID. Rejects if storage cannot be read.
   */
  async getMeetingMetadata(meetingId: string): Promise<MeetingMetadata | null> {
    const meeting = await this.enqueue(() => this.transact(['meetings'], 'readonly', (transaction) =>
      requestResult(transaction.objectStore('meetings').get(meetingId))
    ));
    return meeting ?? null;
  }

  /**
   * Get all unsaved meetings (savedToSQLite = false)
   */
  async getAllMeetings(): Promise<MeetingMetadata[]> {
    try {
      const meetings: MeetingMetadata[] = await this.enqueue(() =>
        this.transact(['meetings'], 'readonly', (transaction) =>
          requestResult(transaction.objectStore('meetings').getAll())
        )
      );
      return meetings
        .filter((meeting) => meeting.savedToSQLite === false)
        .sort((a, b) => b.lastUpdated - a.lastUpdated);
    } catch (error) {
      console.error('Failed to get meetings from IndexedDB:', error);
      return [];
    }
  }

  /**
   * Mark meeting as saved to SQLite. Rejects if the meeting stays unsaved.
   */
  async markMeetingSaved(meetingId: string): Promise<void> {
    await this.enqueue(async () => {
      if (this.pendingTranscripts.some((row) => row.meetingId === meetingId)) {
        throw new Error('Meeting still has transcripts that are not in IndexedDB');
      }
      await this.transact(['meetings'], 'readwrite', async (transaction) => {
        const store = transaction.objectStore('meetings');
        const meeting: MeetingMetadata | undefined = await requestResult(store.get(meetingId));
        if (!meeting) return;
        meeting.savedToSQLite = true;
        meeting.lastUpdated = Date.now();
        await requestResult(store.put(meeting));
      });
    });
  }

  /**
   * Delete meeting and all its transcripts
   */
  async deleteMeeting(meetingId: string): Promise<void> {
    try {
      await this.enqueue(() => this.deleteMeetings(async () => [meetingId]));
    } catch (error) {
      console.error('Failed to delete meeting from IndexedDB:', error);
      throw error;
    }
  }

  // Transcript operations

  /**
   * Accept a transcript segment and write it. Segments that arrive while another
   * operation runs share the next transaction.
   */
  async saveTranscript(meetingId: string, transcript: any): Promise<void> {
    this.pendingTranscripts.push({ ...transcript, meetingId, storedAt: Date.now() });
    await this.flushPendingTranscripts();
  }

  /**
   * Wait until each accepted segment had a write attempt.
   */
  async flushPendingTranscripts(): Promise<void> {
    // Each queued operation writes the pending rows first.
    await this.enqueue(async () => {});
  }

  /**
   * Get all transcripts for a meeting. Rejects if storage cannot be read, so that
   * a caller cannot mistake a failure for a meeting without transcripts.
   */
  async getTranscripts(meetingId: string): Promise<StoredTranscript[]> {
    return this.enqueue(async () => {
      const stored: StoredTranscript[] = await this.transact(['transcripts'], 'readonly', (transaction) =>
        requestResult(transaction.objectStore('transcripts').index('meetingId').getAll(meetingId))
      );
      const pending = this.pendingTranscripts.filter((row) => row.meetingId === meetingId);
      const sequence = (row: StoredTranscript) => row.sequenceId ?? row.sequence_id ?? 0;
      return [...stored, ...pending].sort((a, b) => sequence(a) - sequence(b));
    });
  }

  // Cleanup operations

  /**
   * Delete the selected meetings and their rows in one transaction. Pending rows
   * are dropped only after the commit, so a failed delete loses nothing.
   */
  private async deleteMeetings(
    select: (meetings: IDBObjectStore) => Promise<string[]>
  ): Promise<number> {
    const deleted = await this.transact(['meetings', 'transcripts'], 'readwrite', async (transaction) => {
      const meetings = transaction.objectStore('meetings');
      const transcripts = transaction.objectStore('transcripts');
      const meetingIds = await select(meetings);
      for (const meetingId of meetingIds) {
        const keys = await requestResult(transcripts.index('meetingId').getAllKeys(meetingId));
        await Promise.all(keys.map((key) => requestResult(transcripts.delete(key))));
        await requestResult(meetings.delete(meetingId));
      }
      return new Set(meetingIds);
    });
    this.pendingTranscripts = this.pendingTranscripts.filter((row) => !deleted.has(row.meetingId));
    return deleted.size;
  }

  /**
   * Delete meetings older than cutoffTime using the lastUpdated index.
   */
  private deleteMeetingsOlderThan(cutoffTime: number, savedOnly: boolean): Promise<number> {
    return this.enqueue(() => this.deleteMeetings(async (meetings) => {
      const stale: MeetingMetadata[] = await requestResult(
        meetings.index('lastUpdated').getAll(IDBKeyRange.upperBound(cutoffTime, true))
      );
      return stale
        .filter((meeting) => !savedOnly || meeting.savedToSQLite === true)
        .map((meeting) => meeting.meetingId);
    }));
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
}

// Export singleton instance
export const indexedDBService = new IndexedDBService();
