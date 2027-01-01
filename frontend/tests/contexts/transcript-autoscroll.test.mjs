import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

async function waitFor(condition, timeout = 2000) {
  const deadline = Date.now() + timeout;
  while (!condition() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 5));
}

function fakeContainer() {
  const listeners = new Set();
  const scrolled = [];
  return {
    scrollTop: 900,
    scrollHeight: 1000,
    clientHeight: 100,
    scrolled,
    addEventListener(type, listener) {
      if (type === 'scroll') listeners.add(listener);
    },
    removeEventListener(type, listener) {
      if (type === 'scroll') listeners.delete(listener);
    },
    dispatchScroll() {
      for (const listener of listeners) listener();
    },
    scrollTo(options) {
      scrolled.push(options);
    },
    listenerCount() {
      return listeners.size;
    },
  };
}

async function mountProvider() {
  const listeners = new Map();
  const quietConsole = { log() {}, warn() {}, error() {} };
  const compile = path => ts.transpileModule(fs.readFileSync(new URL(path, import.meta.url), 'utf8'), {
    compilerOptions: { target: ts.ScriptTarget.ES2017, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true },
  }).outputText;
  const require = name => {
    if (name === 'react') return React;
    if (name === 'sonner') return { toast: { success() {}, error() {} } };
    if (name === './RecordingStateContext') return { useRecordingState: () => ({ isRecording: false }) };
    if (name === '@/services/indexedDBService') return { indexedDBService: {
      init: async () => {},
      saveMeetingMetadata: async () => {},
      saveTranscript: async () => {},
    } };
    if (name === '@/services/recordingService') return { recordingService: {
      onRecordingStarted: async () => () => {},
      getRecordingMeetingName: async () => 'Test',
    } };
    if (name === '@/services/transcriptService') return { transcriptService: {
      onTranscriptUpdate: async callback => {
        listeners.set('transcript', callback);
        return () => listeners.delete('transcript');
      },
    } };
    throw new Error(`Unexpected import: ${name}`);
  };
  const module = { exports: {} };
  vm.runInNewContext(compile('../../src/contexts/TranscriptContext.tsx'), {
    module, exports: module.exports, require, console: quietConsole,
    setTimeout, clearTimeout, alert: assert.fail,
  });
  let renderer;
  await act(async () => { renderer = create(React.createElement(module.exports.TranscriptProvider, null, null)); });
  const setChild = async child => {
    await act(async () => { renderer.update(React.createElement(module.exports.TranscriptProvider, null, child)); });
  };
  return {
    listeners,
    useTranscripts: module.exports.useTranscripts,
    setChild,
    unmount: () => act(async () => renderer.unmount()),
  };
}

test('a scroll container mounted after the provider still stops auto-scroll when the user scrolls up', async t => {
  const state = await mountProvider();
  t.after(state.unmount);
  const container = fakeContainer();
  let value;
  function Panel() {
    value = state.useTranscripts();
    React.useEffect(() => {
      value.transcriptContainerRef.current = container;
      return () => { value.transcriptContainerRef.current = null; };
    }, []);
    return null;
  }

  // The layout hides the main page until onboarding status resolves, so the provider mounts first.
  await state.setChild(React.createElement(Panel));

  const sendTranscript = async (sequenceId, text) => {
    await act(async () => {
      state.listeners.get('transcript')({
        meeting_id: 'meeting-a', sequence_id: sequenceId, text, timestamp: '00:00',
      });
      await waitFor(() => value.transcripts.some(transcript => transcript.sequence_id === sequenceId));
    });
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 180)); });
  };

  await sendTranscript(1, 'First line');
  assert.equal(container.listenerCount(), 1, 'the scroll listener must attach when the container mounts');
  assert.ok(container.scrolled.length >= 1, 'the provider scrolls to the bottom while the user is at the bottom');

  container.scrollTop = 0;
  container.dispatchScroll();
  const scrolledAfterUserLeftBottom = container.scrolled.length;
  await sendTranscript(2, 'Second line');
  assert.equal(container.scrolled.length, scrolledAfterUserLeftBottom,
    'new transcripts must not scroll the view after the user scrolls up');
});
