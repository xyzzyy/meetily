import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

async function mountProvider(writeText) {
  const toasts = [];
  const quietConsole = { log() {}, warn() {}, error() {} };
  const compile = path => ts.transpileModule(fs.readFileSync(new URL(path, import.meta.url), 'utf8'), {
    compilerOptions: { target: ts.ScriptTarget.ES2017, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true },
  }).outputText;
  const require = name => {
    if (name === 'react') return React;
    if (name === 'sonner') return { toast: {
      success: message => toasts.push({ kind: 'success', message }),
      error: message => toasts.push({ kind: 'error', message }),
    } };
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
      onTranscriptUpdate: async () => () => {},
    } };
    throw new Error(`Unexpected import: ${name}`);
  };
  const module = { exports: {} };
  vm.runInNewContext(compile('../../src/contexts/TranscriptContext.tsx'), {
    module, exports: module.exports, require, console: quietConsole,
    setTimeout, clearTimeout, alert: assert.fail,
    navigator: { clipboard: { writeText } },
  });
  let value;
  function Probe() {
    value = module.exports.useTranscripts();
    return null;
  }
  let renderer;
  await act(async () => {
    renderer = create(React.createElement(module.exports.TranscriptProvider, null, React.createElement(Probe)));
  });
  return {
    toasts,
    get value() { return value; },
    unmount: () => act(async () => renderer.unmount()),
  };
}

test('a clipboard failure shows an error toast and not a success toast', async t => {
  const state = await mountProvider(() => ({
    then(_resolve, reject) { reject(new Error('Clipboard access denied')); },
  }));
  t.after(state.unmount);
  await act(async () => { await state.value.copyTranscript(); });
  assert.deepEqual(state.toasts, [{ kind: 'error', message: 'Failed to copy transcript' }]);
});

test('a successful clipboard write shows the success toast', async t => {
  const state = await mountProvider(async () => {});
  t.after(state.unmount);
  await act(async () => { await state.value.copyTranscript(); });
  assert.deepEqual(state.toasts, [{ kind: 'success', message: 'Transcript copied to clipboard' }]);
});
