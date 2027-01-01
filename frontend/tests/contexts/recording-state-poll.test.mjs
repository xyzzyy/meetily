import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

async function mountState() {
  const listeners = new Map();
  const polls = [];
  const intervals = new Map();
  let timerId = 0;
  const recordingService = new Proxy({}, { get: (_, method) => {
    if (method === 'getRecordingState') return () => new Promise(resolve => polls.push(resolve));
    return async callback => {
      listeners.set(method, callback);
      return () => listeners.delete(method);
    };
  } });
  let now = 5000;
  const load = relativePath => {
    const source = fs.readFileSync(new URL(relativePath, import.meta.url), 'utf8');
    const compiled = ts.transpileModule(source, {
      compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true },
    }).outputText;
    const module = { exports: {} };
    vm.runInNewContext(compiled, {
      module, exports: module.exports,
      require: name => {
        if (name === 'react') return React;
        if (name === '@/services/recordingService') return { recordingService };
        if (name === 'sonner') return { toast: {} };
        if (name === '@tauri-apps/api/event') return { listen: async () => () => {} };
        if (name === '@/lib/audioDevices') return { resolveDeviceLabel: async id => id };
        if (name === '@/lib/active-clock') return load('../../src/lib/active-clock.ts');
        throw new Error(`Unexpected import: ${name}`);
      },
      console: { log() {}, error() {} },
      setInterval: callback => { const id = ++timerId; intervals.set(id, callback); return id; },
      clearInterval: id => intervals.delete(id),
      performance: { now: () => now },
    });
    return module.exports;
  };
  const module = { exports: load('../../src/contexts/RecordingStateContext.tsx') };
  let state;
  let renderer;
  function View() { state = module.exports.useRecordingState(); return null; }
  await act(async () => {
    renderer = create(React.createElement(module.exports.RecordingStateProvider, null, React.createElement(View)));
  });
  return {
    listeners, polls, intervals,
    get state() { return state; },
    setNow: value => { now = value; },
    unmount: () => act(async () => renderer.unmount()),
  };
}

const active = {
  is_recording: true, is_active: true, is_paused: false,
  recording_duration: 10, active_duration: 10,
};

test('a poll that finishes after fatal shutdown cannot restore recording controls', async t => {
  const app = await mountState();
  t.after(app.unmount);
  await act(async () => app.listeners.get('onRecordingStarted')());
  // Begin a periodic poll while recording is active.
  app.intervals.values().next().value();
  await act(async () => app.listeners.get('onRecordingStopped')({ save_error: null }));
  await act(async () => app.polls.forEach(resolve => resolve(active)));
  assert.equal(app.state.isRecording, false);
  assert.equal(app.state.activeClock, null);
  assert.equal(app.state.isActive, false);
  assert.equal(app.intervals.size, 0);
});

test('a poll from the prior recording cannot clear a new recording', async t => {
  const app = await mountState();
  t.after(app.unmount);
  await act(async () => app.listeners.get('onRecordingStarted')());
  await act(async () => app.polls[0]({ ...active, is_recording: false, is_active: false }));
  assert.equal(app.state.isRecording, true);
});

test('the mount snapshot restores the state and the clock, and keeps syncing', async t => {
  const app = await mountState();
  t.after(app.unmount);
  await act(async () => app.polls[0](active));
  assert.equal(app.state.isRecording, true);
  assert.deepEqual({ ...app.state.activeClock }, { seconds: 10, running: true, sampledAt: 5000 });
  assert.equal(app.intervals.size, 1);
});

for (const [event, snapshot] of [
  ['onRecordingPaused', { ...active, is_paused: true, is_active: false, active_duration: 12 }],
  ['onRecordingResumed', { ...active, active_duration: 12 }],
]) {
  test(`${event} requests a new snapshot and ignores the older one`, async t => {
    const app = await mountState();
    t.after(app.unmount);
    // The event arrives while the mount snapshot is still in flight.
    await act(async () => app.listeners.get(event)());
    assert.equal(app.state.isPaused, snapshot.is_paused);
    assert.equal(app.polls.length, 2);
    await act(async () => app.polls[1](snapshot));
    await act(async () => app.polls[0]({ ...active, is_paused: !snapshot.is_paused, active_duration: 3 }));
    assert.equal(app.state.isRecording, true);
    assert.equal(app.state.isPaused, snapshot.is_paused);
    assert.deepEqual({ ...app.state.activeClock },
      { seconds: 12, running: snapshot.is_active, sampledAt: 5000 });
  });
}

const stopping = {
  is_recording: true, is_active: false, is_paused: false,
  recording_duration: null, active_duration: null,
};

test('a poll during a stop freezes the running clock', async t => {
  const app = await mountState();
  t.after(app.unmount);
  await act(async () => app.polls[0](active));
  app.setNow(8000);
  app.intervals.values().next().value();
  await act(async () => app.polls[1](stopping));
  assert.equal(app.state.isRecording, true);
  assert.equal(app.state.isPaused, false);
  assert.equal(app.state.isActive, false);
  assert.deepEqual({ ...app.state.activeClock },
    { seconds: 13, running: false, sampledAt: 8000 });
});

test('a poll during a stop keeps the pause label of a paused recording', async t => {
  const app = await mountState();
  t.after(app.unmount);
  await act(async () => app.polls[0](active));
  await act(async () => app.listeners.get('onRecordingPaused')());
  await act(async () => app.polls[1]({ ...active, is_paused: true, is_active: false, active_duration: 10 }));
  app.setNow(8000);
  app.intervals.values().next().value();
  await act(async () => app.polls[2](stopping));
  assert.equal(app.state.isRecording, true);
  assert.equal(app.state.isPaused, true);
  assert.equal(app.state.isActive, false);
  assert.deepEqual({ ...app.state.activeClock },
    { seconds: 10, running: false, sampledAt: 8000 });
});

test('a mount snapshot during a stop has no clock information', async t => {
  const app = await mountState();
  t.after(app.unmount);
  await act(async () => app.polls[0](stopping));
  assert.equal(app.state.isRecording, true);
  assert.equal(app.state.isPaused, false);
  assert.equal(app.state.isActive, false);
  assert.equal(app.state.activeClock, null);
});
