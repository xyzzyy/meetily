import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

async function mountCopyOperations(writeText) {
  const toasts = [];
  const compiled = ts.transpileModule(
    fs.readFileSync(new URL('../../src/hooks/meeting-details/useCopyOperations.ts', import.meta.url), 'utf8'),
    { compilerOptions: {
      module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true,
    } },
  ).outputText;
  const require = name => {
    if (name === 'react') return React;
    if (name === 'sonner') return { toast: {
      success: message => toasts.push({ kind: 'success', message }),
      error: message => toasts.push({ kind: 'error', message }),
    } };
    if (name === '@/services/transcriptService') return { transcriptService: {
      getAllTranscripts: async () => [{
        id: 't1', text: 'Synthetic transcript', timestamp: '00:00', audio_start_time: 65,
      }],
    } };
    if (name === '@/lib/summary-content') return { hasVisibleSummaryContent: () => false };
    if (name === './useSummaryGeneration') return { formatMmSs: seconds => {
      const totalSecs = Math.floor(seconds);
      return `${Math.floor(totalSecs / 60).toString().padStart(2, '0')}:${(totalSecs % 60).toString().padStart(2, '0')}`;
    } };
    throw new Error(`Unexpected import: ${name}`);
  };
  const module = { exports: {} };
  vm.runInNewContext(compiled, {
    module, exports: module.exports, require, React,
    console: { log() {}, warn() {}, error() {} },
    navigator: { clipboard: { writeText } },
    setTimeout, clearTimeout,
  });
  let value;
  function Probe() {
    value = module.exports.useCopyOperations({
      meeting: { id: 'm1', title: 'Synthetic meeting', created_at: '2026-01-01T00:00:00Z' },
      meetingTitle: 'Synthetic meeting',
      aiSummary: null,
      blockNoteSummaryRef: { current: null },
    });
    return null;
  }
  let renderer;
  await act(async () => { renderer = create(React.createElement(Probe)); });
  return {
    toasts,
    get value() { return value; },
    unmount: () => act(async () => renderer.unmount()),
  };
}

test('a clipboard failure shows an error toast and not a success toast', async t => {
  const state = await mountCopyOperations(() => ({
    then(_resolve, reject) { reject(new Error('Clipboard access denied')); },
  }));
  t.after(state.unmount);
  await act(async () => { await state.value.handleCopyTranscript(); });
  assert.deepEqual(state.toasts, [{ kind: 'error', message: 'Failed to copy transcript' }]);
});

test('a successful clipboard write shows the success toast', async t => {
  let copied = '';
  const state = await mountCopyOperations(async text => { copied = text; });
  t.after(state.unmount);
  await act(async () => { await state.value.handleCopyTranscript(); });
  assert.match(copied, /\[01:05\] Synthetic transcript/);
  assert.deepEqual(state.toasts, [{ kind: 'success', message: 'Transcript copied to clipboard' }]);
});
