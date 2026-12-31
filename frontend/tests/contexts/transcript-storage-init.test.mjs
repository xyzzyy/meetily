import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

async function mountProvider({ pendingOpen = false, deferRegistration = false } = {}) {
  const listeners = new Map();
  const requests = [];
  const registrations = [];
  const meetings = new Map();
  const transcripts = [];
  const complete = result => {
    const request = { result };
    queueMicrotask(() => request.onsuccess?.());
    return request;
  };
  const database = { transaction: () => ({ objectStore: name => name === 'meetings' ? {
    put: value => { meetings.set(value.meetingId, { ...value }); return complete(undefined); },
    get: key => complete(meetings.get(key)),
  } : {
    add: value => { transcripts.push(value); return complete(transcripts.length); },
  } }) };
  const quietConsole = { log() {}, warn() {}, error() {} };
  const compile = path => ts.transpileModule(fs.readFileSync(new URL(path, import.meta.url), 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true },
  }).outputText;
  const serviceModule = { exports: {} };
  vm.runInNewContext(compile('../../src/services/indexedDBService.ts'), {
    module: serviceModule, exports: serviceModule.exports, console: quietConsole,
    indexedDB: { open: () => {
      const request = { result: database, error: new Error('Temporary storage failure') };
      requests.push(request);
      if (!pendingOpen) queueMicrotask(() => {
        if (requests.length === 1) request.onerror();
        else request.onsuccess();
      });
      return request;
    } },
  });
  const subscribe = (name, callback) => {
    listeners.set(name, callback);
    const unlisten = () => { if (listeners.get(name) === callback) listeners.delete(name); };
    return deferRegistration && name === 'started'
      ? new Promise(resolve => registrations.push(() => resolve(unlisten)))
      : Promise.resolve(unlisten);
  };
  const require = name => {
    if (name === 'react') return React;
    if (name === 'sonner') return { toast: { success() {} } };
    if (name === './RecordingStateContext') return { useRecordingState: () => ({ isRecording: false }) };
    if (name === '@/services/indexedDBService') return serviceModule.exports;
    if (name === '@/services/recordingService') return { recordingService: {
      onRecordingStarted: callback => subscribe('started', callback),
      getRecordingMeetingName: async () => 'Recovery test',
    } };
    if (name === '@/services/transcriptService') return { transcriptService: {
      onTranscriptUpdate: callback => subscribe('transcript', callback),
    } };
    throw new Error(`Unexpected import: ${name}`);
  };
  const module = { exports: {} };
  vm.runInNewContext(compile('../../src/contexts/TranscriptContext.tsx'), {
    module, exports: module.exports, require, console: quietConsole,
    setTimeout, clearTimeout, alert: assert.fail,
  });
  let renderer;
  await act(async () => { renderer = create(React.createElement(module.exports.TranscriptProvider)); });
  return {
    listeners, requests, registrations, meetings, transcripts,
    unmount: () => act(async () => renderer.unmount()),
  };
}

test('recovery listeners survive an initial storage failure and the next recording retries storage', async t => {
  const state = await mountProvider();
  t.after(state.unmount);
  assert.equal(state.requests.length, 1);
  assert.ok(state.listeners.has('started'), 'storage failure must not disable recording recovery');
  await act(async () => {
    await state.listeners.get('started')({ meeting_id: 'meeting-a', message: 'Started', folder_path: '/recordings/Recovery' });
  });
  const meetingId = 'meeting-a';
  assert.equal(state.requests.length, 2);
  assert.equal(state.meetings.get(meetingId).title, 'Recovery test');
  assert.equal(state.meetings.get(meetingId).folderPath, '/recordings/Recovery');
  await act(async () => {
    state.listeners.get('transcript')({ meeting_id: meetingId, sequence_id: 1, text: 'Keep this speech', timestamp: '00:00' });
    await new Promise(resolve => setTimeout(resolve, 20));
  });
  assert.equal(state.transcripts.length, 1);
  assert.equal(state.transcripts[0].meetingId, meetingId);
  assert.equal(state.meetings.get(meetingId).transcriptCount, 1);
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

test('a segment is stored with the recording that it names', async t => {
  const state = await mountProvider();
  t.after(state.unmount);
  await act(async () => {
    await state.listeners.get('started')({ meeting_id: 'meeting-b', folder_path: '/recordings/B' });
  });
  await act(async () => {
    state.listeners.get('transcript')({ meeting_id: 'meeting-a', sequence_id: 1, text: 'Late speech', timestamp: '00:00' });
    await new Promise(resolve => setTimeout(resolve, 20));
  });
  assert.deepEqual(state.transcripts.map(row => row.meetingId), ['meeting-a']);
});
