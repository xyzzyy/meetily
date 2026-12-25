import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import * as jsxRuntime from 'react/jsx-runtime';
import { act, create } from 'react-test-renderer';
import { loadTsModule } from '../helpers/load-ts-module.mjs';

async function mountProvider({ pendingOpen = false, deferRegistration = false } = {}) {
  const listeners = new Map();
  const requests = [];
  const registrations = [];
  const meetings = new Map();
  const meetingWrites = [];
  const transcripts = [];
  const storage = new Map();
  const complete = result => {
    const request = { result };
    queueMicrotask(() => request.onsuccess?.());
    return request;
  };
  const database = { transaction: () => ({ objectStore: name => name === 'meetings' ? {
    put: value => {
      meetingWrites.push({ ...value });
      meetings.set(value.meetingId, { ...value });
      return complete(undefined);
    },
    get: key => complete(meetings.get(key)),
  } : {
    add: value => { transcripts.push(value); return complete(transcripts.length); },
  } }) };
  const quietConsole = { log() {}, warn() {}, error() {} };
  const serviceModule = loadTsModule(
    new URL('../../src/services/indexedDBService.ts', import.meta.url),
    () => { throw new Error('Unexpected import in indexedDBService'); },
    {
      console: quietConsole,
      indexedDB: { open: () => {
        const request = { result: database, error: new Error('Temporary storage failure') };
        requests.push(request);
        if (!pendingOpen) queueMicrotask(() => {
          if (requests.length === 1) request.onerror();
          else request.onsuccess();
        });
        return request;
      } },
    },
  );
  const subscribe = (name, callback) => {
    listeners.set(name, callback);
    const unlisten = () => { if (listeners.get(name) === callback) listeners.delete(name); };
    return deferRegistration && name === 'started'
      ? new Promise(resolve => registrations.push(() => resolve(unlisten)))
      : Promise.resolve(unlisten);
  };
  const requireFn = name => {
    if (name === 'react') return React;
    if (name === 'react/jsx-runtime') return jsxRuntime;
    if (name === 'sonner') return { toast: { success() {} } };
    if (name === './RecordingStateContext') return { useRecordingState: () => ({ isRecording: false }) };
    if (name === '@/services/indexedDBService') return serviceModule;
    if (name === '@/services/recordingService') return { recordingService: {
      onRecordingStarted: callback => subscribe('started', callback),
      getRecordingMeetingName: async () => 'Recovery test',
    } };
    if (name === '@/services/transcriptService') return { transcriptService: {
      onTranscriptUpdate: callback => subscribe('transcript', callback),
    } };
    throw new Error(`Unexpected import: ${name}`);
  };
  const { TranscriptProvider } = loadTsModule(
    new URL('../../src/contexts/TranscriptContext.tsx', import.meta.url),
    requireFn,
    {
      console: quietConsole,
      setTimeout, clearTimeout, alert: assert.fail,
      sessionStorage: {
        setItem: (key, value) => storage.set(key, value),
        getItem: key => storage.get(key), removeItem: key => storage.delete(key),
      },
    },
  );
  let renderer;
  await act(async () => { renderer = create(React.createElement(TranscriptProvider)); });
  return {
    listeners, requests, registrations, meetings, meetingWrites, transcripts, storage,
    unmount: () => act(async () => renderer.unmount()),
  };
}

test('recovery listeners survive an initial storage failure and the first write holds the folder', async t => {
  const state = await mountProvider();
  t.after(state.unmount);
  assert.equal(state.requests.length, 1);
  assert.ok(state.listeners.has('started'), 'storage failure must not disable recording recovery');
  await act(async () => {
    await state.listeners.get('started')({ message: 'Started', folder_path: '/recordings/Recovery' });
  });
  const meetingId = state.storage.get('indexeddb_current_meeting_id');
  assert.equal(state.requests.length, 2);
  assert.ok(meetingId);
  // A crash after the first write leaves only this record for recovery.
  assert.equal(state.meetingWrites[0].folderPath, '/recordings/Recovery');
  assert.equal(state.meetingWrites[0].title, 'Recovery test');
  assert.equal(state.meetings.get(meetingId).folderPath, '/recordings/Recovery');
  await act(async () => {
    state.listeners.get('transcript')({ sequence_id: 1, text: 'Keep this speech', timestamp: '00:00' });
    await new Promise(resolve => setTimeout(resolve, 20));
  });
  assert.equal(state.transcripts.length, 1);
  assert.equal(state.transcripts[0].meetingId, meetingId);
  assert.equal(state.meetings.get(meetingId).transcriptCount, 1);
});

test('a start event without a folder saves a record without one', async t => {
  const state = await mountProvider();
  t.after(state.unmount);
  await act(async () => {
    await state.listeners.get('started')({ message: 'Started', folder_path: null });
  });
  assert.equal(state.meetingWrites[0].folderPath, undefined);
});

test('a pending storage open does not delay registration of recording listeners', async t => {
  const state = await mountProvider({ pendingOpen: true });
  t.after(state.unmount);
  assert.ok(state.listeners.has('started'));
  await act(async () => state.requests[0].onerror());
});

test('recording listener registration completed after unmount is released', async () => {
  const state = await mountProvider({ deferRegistration: true });
  assert.equal(state.registrations.length, 1);
  await state.unmount();
  await act(async () => state.registrations.forEach(finish => finish()));
  assert.equal(state.listeners.size, 0);
});
