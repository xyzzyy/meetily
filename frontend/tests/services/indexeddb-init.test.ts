import { afterEach, expect, test } from 'bun:test';

const originalIndexedDB = Object.getOwnPropertyDescriptor(globalThis, 'indexedDB');
afterEach(() => {
  if (originalIndexedDB) Object.defineProperty(globalThis, 'indexedDB', originalIndexedDB);
  else Reflect.deleteProperty(globalThis, 'indexedDB');
});

async function service() {
  return (await import(`../../src/services/indexedDBService.ts?test=${Math.random()}`)).indexedDBService;
}

test('concurrent callers share a failed open and a later call can retry', async () => {
  const requests: any[] = [];
  Object.defineProperty(globalThis, 'indexedDB', { configurable: true, value: {
    open() { const request = {}; requests.push(request); return request; },
  } });
  const db = await service();
  const first = db.init();
  const second = db.init();
  const failed = Promise.allSettled([first, second]);
  expect(requests).toHaveLength(1);
  requests[0].error = new Error('temporary failure');
  requests[0].onerror();
  expect((await failed).map(r => r.status)).toEqual(['rejected', 'rejected']);

  const retry = db.init();
  const concurrentRetry = db.init();
  expect(requests).toHaveLength(2);
  requests[1].result = {};
  requests[1].onsuccess();
  await Promise.all([retry, concurrentRetry]);
  await db.init();
  expect(requests).toHaveLength(2);
});

test('a synchronous open error does not prevent a later attempt', async () => {
  let attempts = 0;
  Object.defineProperty(globalThis, 'indexedDB', { configurable: true, value: {
    open() {
      attempts++;
      throw new Error('storage unavailable');
    },
  } });
  const db = await service();
  await expect(db.init()).rejects.toThrow('storage unavailable');
  await expect(db.init()).rejects.toThrow('storage unavailable');
  expect(attempts).toBe(2);
});

test('concurrent flush waits for chained flush and retains aborted batch without marking saved', async () => {
  const meetings = new Map<string, any>([
    ['m1', { meetingId: 'm1', title: 'Test', startTime: 1, lastUpdated: 1, transcriptCount: 0, savedToSQLite: false }],
  ]);
  const committed: any[] = [];
  const txs: Array<{ finish: () => void; abort: () => void; added: any[]; stores: string[] }> = [];

  const mockDb = {
    transaction(stores: string[]) {
      const added: any[] = [];
      const tx: any = {
        oncomplete: null as (() => void) | null,
        onerror: null as (() => void) | null,
        onabort: null as (() => void) | null,
        error: new Error('tx aborted'),
        objectStore(name: string) {
          if (name === 'transcripts') {
            return {
              add(value: any) {
                added.push(value);
                const req: any = {};
                queueMicrotask(() => req.onsuccess?.());
                return req;
              },
            };
          }
          return {
            get(key: string) {
              const req: any = { result: meetings.get(key) ? { ...meetings.get(key) } : undefined };
              queueMicrotask(() => req.onsuccess?.());
              return req;
            },
            put(value: any) {
              meetings.set(value.meetingId, { ...value });
              const req: any = {};
              queueMicrotask(() => req.onsuccess?.());
              return req;
            },
          };
        },
      };
      txs.push({
        stores,
        added,
        finish: () => {
          committed.push(...added);
          tx.oncomplete?.();
        },
        abort: () => {
          tx.onabort?.();
        },
      });
      return tx;
    },
  };

  Object.defineProperty(globalThis, 'indexedDB', {
    configurable: true,
    value: {
      open() {
        const req: any = { result: mockDb };
        queueMicrotask(() => req.onsuccess?.());
        return req;
      },
    },
  });

  const db = await service();
  // First segment starts Transaction 0 immediately.
  const firstFlush = db.saveTranscript('m1', { sequence_id: 1, text: 'first', timestamp: '00:00' });
  await new Promise(r => setTimeout(r, 0));
  expect(txs).toHaveLength(1);

  // Queue a second segment while Transaction 0 is still in-flight, and start two concurrent flush callers.
  await db.saveTranscript('m1', { sequence_id: 2, text: 'second', timestamp: '00:01' });
  const caller1 = db.flushPendingTranscripts();
  const markSaved = db.markMeetingSaved('m1');

  // Complete Transaction 0 -> caller1 starts Transaction 1 for segment 2.
  txs[0].finish();
  await firstFlush;
  await new Promise(r => setTimeout(r, 0));
  expect(txs).toHaveLength(2);

  // Abort Transaction 1 -> markSaved must wait for it and retry Transaction 2; abort that too.
  txs[1].abort();
  await caller1;
  await new Promise(r => setTimeout(r, 0));
  expect(txs).toHaveLength(3);
  txs[2].abort();
  await markSaved;

  // Meeting must NOT be marked saved because the second batch aborted and remains queued for retry.
  expect(meetings.get('m1').savedToSQLite).toBe(false);
  expect(committed).toHaveLength(1);

  // A subsequent flush succeeds and commits the retained second segment.
  const retryFlush = db.flushPendingTranscripts();
  await new Promise(r => setTimeout(r, 0));
  expect(txs).toHaveLength(4);
  txs[3].finish();
  await retryFlush;
  expect(committed).toHaveLength(2);
});
