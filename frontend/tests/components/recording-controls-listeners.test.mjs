import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import * as jsxRuntime from 'react/jsx-runtime';
import { act, create } from 'react-test-renderer';
import { loadTsModule } from '../helpers/load-ts-module.mjs';

/** Mount the real RecordingControls and its real useTauriEvent hook with a fake Tauri `listen`. */
function load() {
  const live = new Map();
  const registered = [];
  const calls = { stopped: [] };
  const listen = async (event, handler) => {
    registered.push(event);
    live.set(event, handler);
    return () => live.delete(event);
  };
  const hook = loadTsModule(
    new URL('../../src/hooks/useTauriEvent.ts', import.meta.url),
    name => (name === 'react' ? React : { listen }),
    { console },
  );
  const passthrough = ({ children }) => children ?? null;
  const { RecordingControls } = loadTsModule(
    new URL('../../src/components/RecordingControls.tsx', import.meta.url),
    name => {
      if (name === 'react') return React;
      if (name === 'react/jsx-runtime') return jsxRuntime;
      if (name === '@/hooks/useTauriEvent') return hook;
      if (name === '@tauri-apps/api/core') return { invoke: async () => undefined };
      if (name === '@tauri-apps/api/path') return { appDataDir: async () => '/tmp' };
      if (name === 'lucide-react') return new Proxy({}, { get: () => () => null });
      if (name === '@/components/ui/alert') return { Alert: passthrough, AlertDescription: passthrough, AlertTitle: passthrough };
      if (name === '@/components/ui/tooltip') {
        return { Tooltip: passthrough, TooltipContent: () => null, TooltipProvider: passthrough, TooltipTrigger: passthrough };
      }
      if (name === '@/contexts/RecordingStateContext') {
        return { useRecordingState: () => ({ isPaused: false, isStartingRecording: false, isRecording: false }) };
      }
      return {};
    },
    { console: { log() {}, warn() {}, error() {} }, setTimeout, clearTimeout, setInterval, clearInterval },
  );
  const props = () => ({
    isRecording: true, barHeights: [], onRecordingStart() {}, onTranscriptReceived() {},
    isRecordingDisabled: false, isParentProcessing: false, onRecordingStop: value => calls.stopped.push(value),
  });
  const flush = () => act(async () => { await new Promise(resolve => setImmediate(resolve)); });
  return { live, registered, calls, props, flush, Controls: RecordingControls };
}

async function mount() {
  const app = load();
  let renderer;
  await act(async () => { renderer = create(React.createElement(app.Controls, app.props())); });
  await app.flush();
  return { ...app, rerender: () => act(async () => renderer.update(React.createElement(app.Controls, app.props()))), unmount: () => act(async () => renderer.unmount()) };
}

test('listens once for transcription errors, however often the parent renders', async () => {
  const app = await mount();
  for (let render = 0; render < 5; render++) await app.rerender();
  await app.flush();
  assert.deepEqual([...app.registered], ['transcription-error']);
  await app.unmount();
  assert.equal(app.live.size, 0, 'unmounting removes the listener');
});

test('a worker error waits for native stop completion before post-processing', async () => {
  const app = await mount();
  await act(async () => app.live.get('transcription-error')({ payload: {
    phase: 'active', actionable: true, error: 'Engine initialization failed',
    userMessage: 'Speech recognition failed. Recording is stopping.',
  } }));
  assert.deepEqual(app.calls.stopped, []);
  await app.unmount();
});
