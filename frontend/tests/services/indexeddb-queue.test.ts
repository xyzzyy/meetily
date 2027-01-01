import { afterEach, beforeEach, expect, test } from 'bun:test';
import { createFakeDatabase } from '../helpers/fake-indexeddb.mjs';

const names = ['indexedDB', 'IDBKeyRange'] as const;
const originals = names.map((name) => Object.getOwnPropertyDescriptor(globalThis, name));
let fake: ReturnType<typeof createFakeDatabase>;
let db: any;

const meeting = (meetingId: string, extra = {}) => ({
  meetingId, title: meetingId, startTime: 1, lastUpdated: 1, transcriptCount: 0, savedToSQLite: false, ...extra,
});
const segment = (sequence_id: number) => ({ sequence_id, text: `segment ${sequence_id}`, timestamp: '00:00' });
const read = async (meetingId: string) => (await db.getTranscripts(meetingId)).map((row: any) => row.sequence_id);
const stored = () => [...fake.transcripts.values()].map((row: any) => `${row.meetingId}:${row.sequence_id}`);

beforeEach(async () => {
  fake = createFakeDatabase();
  Object.defineProperty(globalThis, 'indexedDB', { configurable: true, value: {
    open() {
      const request: any = { result: fake.database };
      queueMicrotask(() => request.onsuccess());
      return request;
    },
  } });
  Object.defineProperty(globalThis, 'IDBKeyRange', { configurable: true, value: {
    upperBound: (upper: number, open: boolean) => ({ upper, open }),
  } });
  db = (await import(`../../src/services/indexedDBService.ts?test=${Math.random()}`)).indexedDBService;
  await db.saveMeetingMetadata(meeting('m1'));
  await db.saveMeetingMetadata(meeting('m2'));
});
afterEach(() => names.forEach((name, i) => {
  if (originals[i]) Object.defineProperty(globalThis, name, originals[i]!);
  else Reflect.deleteProperty(globalThis, name);
}));

test('segments that arrive during a write share the next transaction', async () => {
  const before = fake.stats.transactions;
  const first = db.saveTranscript('m1', segment(1));
  await new Promise((resolve) => setTimeout(resolve, 0));
  await Promise.all([first, ...[2, 3, 4, 5].map((id) => db.saveTranscript('m1', segment(id)))]);
  expect(fake.stats.transactions - before).toBe(2);
  expect(stored()).toHaveLength(5);
  expect(fake.meetings.get('m1').transcriptCount).toBe(5);
});

test('writes, reads and deletes never overlap and run in call order', async () => {
  const save = db.saveTranscript('m1', segment(1));
  const readBefore = read('m1');
  const remove = db.deleteMeeting('m1');
  const readAfter = read('m1');
  await Promise.all([save, remove, db.saveTranscript('m2', segment(1))]);
  expect(await readBefore).toEqual([1]);
  expect(await readAfter).toEqual([]);
  expect(stored()).toEqual(['m2:1']);
  expect(fake.meetings.has('m1')).toBe(false);
  expect(fake.stats.maxActive).toBe(1);
});

test('a delete during a slow write also removes the rows of that write', async () => {
  let release!: () => void;
  fake.faults.push(new Promise<void>((resolve) => { release = resolve; }));
  const save = db.saveTranscript('m1', segment(1));
  await new Promise((resolve) => setTimeout(resolve, 5));
  const remove = db.deleteMeeting('m1');
  release();
  await Promise.all([save, remove]);
  expect(stored()).toEqual([]);
});

for (const fault of ['abort-commit', 'fail-request']) {
  test(`${fault}: a failed write keeps its rows for reads and later writes`, async () => {
    fake.faults.push(fault);
    await db.saveTranscript('m1', segment(1));
    expect(stored()).toEqual([]);

    // The read cannot write the row either, but it must still return it, once.
    fake.faults.push(fault);
    expect(await read('m1')).toEqual([1]);
    expect(await read('m1')).toEqual([1]);
    expect(stored()).toEqual(['m1:1']);
    expect(fake.meetings.get('m1').transcriptCount).toBe(1);
  });

  test(`${fault}: a meeting with unwritten rows is not marked saved`, async () => {
    fake.faults.push(fault, fault);
    await db.saveTranscript('m1', segment(1));
    await expect(db.markMeetingSaved('m1')).rejects.toThrow('not in IndexedDB');
    expect(fake.meetings.get('m1').savedToSQLite).toBe(false);
    await db.markMeetingSaved('m1');
    expect(fake.meetings.get('m1').savedToSQLite).toBe(true);
  });

  test(`${fault}: a delete drops unwritten rows of its meeting only`, async () => {
    fake.faults.push(fault, fault, fault);
    await db.saveTranscript('m1', segment(1));
    await db.saveTranscript('m2', segment(1));
    await db.deleteMeeting('m1');
    await db.flushPendingTranscripts();
    expect(stored()).toEqual(['m2:1']);
  });

  test(`${fault}: a failed delete loses neither stored nor unwritten rows`, async () => {
    await db.saveTranscript('m1', segment(1));
    // The save fails, the retry inside the delete fails, and the delete fails.
    fake.faults.push(fault, fault, fault);
    await db.saveTranscript('m1', segment(2));
    await expect(db.deleteMeeting('m1')).rejects.toThrow();
    expect(await read('m1')).toEqual([1, 2]);
    expect(stored()).toEqual(['m1:1', 'm1:2']);
    expect(fake.meetings.has('m1')).toBe(true);
  });
}

test('a row that cannot be stored does not commit the rest of its batch', async () => {
  await db.saveTranscript('m1', segment(1));
  const save = Promise.all([
    db.saveTranscript('m1', segment(2)),
    db.saveTranscript('m1', { ...segment(3), broken: () => {} }),
  ]);
  await save;
  expect(stored()).toEqual(['m1:1']);
  expect(await read('m1')).toEqual([1, 2, 3]);
});

test('cleanup deletes only old saved meetings with their rows', async () => {
  await db.saveTranscript('m1', segment(1));
  await db.saveTranscript('m2', segment(1));
  await db.saveMeetingMetadata(meeting('m1', { savedToSQLite: true }));
  await db.saveMeetingMetadata(meeting('m2'));
  expect(await db.deleteSavedMeetings(24)).toBe(1);
  expect(stored()).toEqual(['m2:1']);
  expect(await db.deleteOldMeetings(7)).toBe(1);
  expect(stored()).toEqual([]);
});
