import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';
import { loadTsModule } from '../helpers/load-ts-module.mjs';

/** Mount the real hook with test event, storage, and status services. */
async function loadHook({
  deferRegistration = false,
  allowSuccess = false,
  save = async () => ({ meeting_id: 'saved-meeting' }),
  markSaved = async () => {},
  refetch = async () => {},
  getMeeting = async () => ({ title: 'Saved meeting' }),
  deferNavigation = false,
  deferDelayMs,
  loadStored = async () => [],
  flushRecovery = async () => {},
  autoEnhance = async () => false,
  acknowledge = async () => {},
  trayNavigation = false,
} = {}) {
  const listeners = new Map();
  const statuses = [];
  const subscriptions = new Map();
  const removals = new Map();
  const pendingRegistrations = [];
  const toasts = [];
  const navigationTimers = [];
  const transcriptsRef = { current: [{ id: 'old-segment', sequence_id: 1, text: 'Keep this transcript', timestamp: '00:00' }] };
  const delayedWaits = [];
  const activeToasts = new Map();
  const showToast = (...args) => {
    toasts.push(args);
    activeToasts.set(args[1]?.id ?? Symbol('toast'), args);
  };
  const calls = { saveAcks: [], saveAckResults: [], save: 0, clear: 0, markSaved: 0, flush: 0, markedIds: [], savedMeetings: [], recoveryReads: [], refreshes: 0, navigation: [], disabled: [], active: [] };
  const storage = new Map([['indexeddb_current_meeting_id', 'old-recording']]);
  let pathname = '/';
  const window = new EventTarget();
  window.location = { assign: () => { throw new Error('Tray navigation must not reload the save context'); } };
  let directStarts = 0;
  window.addEventListener('start-recording-from-sidebar', () => directStarts++);
  const router = { push: path => { calls.navigation.push(path); pathname = path; } };
  const recordingStatus = Object.fromEntries([
    'IDLE', 'STOPPING', 'PROCESSING_TRANSCRIPTS', 'SAVING', 'ERROR', 'COMPLETED', 'RECORDING',
  ].map(value => [value, value]));
  const context = {
    status: 'STOPPING',
    setStatus: status => statuses.push({ status }),
  };
  const require = (name) => {
    if (name === '@/lib/enhancement-preferences') return { startAutoEnhancement: autoEnhance, refineSpeakersAfterRecording: async () => {} };
    if (name === 'react') return React;
    if (name === 'next/navigation') return { useRouter: () => router, usePathname: () => pathname };
    if (name === '@tauri-apps/api/event') return { listen: (event, callback) => {
      subscriptions.set(event, (subscriptions.get(event) || 0) + 1);
      listeners.set(event, callback);
      const unlisten = () => {
        removals.set(event, (removals.get(event) || 0) + 1);
        if (listeners.get(event) === callback) listeners.delete(event);
      };
      return deferRegistration
        ? new Promise(resolve => pendingRegistrations.push(() => resolve(unlisten)))
        : Promise.resolve(unlisten);
    } };
    if (name === 'sonner') return { toast: {
      error: showToast,
      warning: showToast,
      dismiss: id => activeToasts.delete(id),
      success: (...args) => {
        assert.ok(allowSuccess, 'False save success');
        showToast(...args);
      },
    } };
    if (name === '@/contexts/RecordingStateContext') return {
      useRecordingState: () => context, RecordingStatus: recordingStatus,
    };
    if (name === '@/contexts/TranscriptContext') return { useTranscripts: () => ({
      transcriptsRef, currentMeetingId: null,
      flushBuffer: () => calls.flush++,
      clearTranscripts: () => { calls.clear++; transcriptsRef.current = []; },
      markMeetingAsSaved: async id => {
        calls.markSaved++;
        calls.markedIds.push(id);
        return markSaved();
      },
    }) };
    if (name === '@/components/Sidebar/SidebarProvider') return { useSidebar: () => ({
      setIsMeetingActive: active => calls.active.push(active),
      refetchMeetings: async () => { calls.refreshes++; return refetch(); }, setCurrentMeeting() {},
    }) };
    if (name === '@/services/storageService') return { storageService: {
      saveMeeting: async (...args) => { calls.save++; calls.savedMeetings.push(args); return save(...args); },
      getMeeting,
    } };
    if (name === '@/services/indexedDBService') return { indexedDBService: {
      getTranscripts: async id => { calls.recoveryReads.push(id); return loadStored(id); },
      flushPendingTranscripts: rethrow => flushRecovery(rethrow),
    } };
    if (name === '@/lib/summary-language-preferences') return {
      applyPinnedSummaryLanguageToMeeting: async () => true,
    };
    if (name === '@tauri-apps/api/core') return { invoke: async (command, args) => {
      if (command === 'complete_recording_save') {
        calls.saveAcks.push(args.saveToken);
        calls.saveAckResults.push({ saveToken: args.saveToken, saveSucceeded: args.saveSucceeded });
        return acknowledge(args.saveToken, args.saveSucceeded);
      }
      return { enabled: false };
    } };
    return {};
  };
  const source = fs.readFileSync(new URL('../../src/hooks/useRecordingStop.ts', import.meta.url), 'utf8');
  const compiled = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS } });
  const module = { exports: {} };
  const sandbox = vm.createContext({
    module, exports: module.exports, require, window, CustomEvent, console: { log() {}, warn() {}, error() {} },
    sessionStorage: {
      setItem: (key, value) => storage.set(key, value),
      getItem: key => storage.get(key), removeItem: key => storage.delete(key),
    },
    setTimeout: (fn, ms) => {
      if (deferNavigation && ms === 2000) navigationTimers.push(fn);
      else if (deferDelayMs === ms) delayedWaits.push(fn);
      else fn();
    },
  });
  vm.runInContext(compiled.outputText, sandbox);
  let TrayNavigation;
  if (trayNavigation) {
    const traySource = fs.readFileSync(new URL('../../src/components/TrayNavigation.tsx', import.meta.url), 'utf8');
    const trayModule = { exports: {} };
    const trayCompiled = ts.transpileModule(traySource, { compilerOptions: { module: ts.ModuleKind.CommonJS } });
    vm.runInNewContext(trayCompiled.outputText, {
      module: trayModule, exports: trayModule.exports, require, window, CustomEvent,
      sessionStorage: sandbox.sessionStorage,
    });
    TrayNavigation = trayModule.exports.TrayNavigation;
  }
  let hook;
  let renderer;
  function View() {
    // Match callers whose callback props change on every render.
    hook = module.exports.useRecordingStop(
      () => {}, value => calls.disabled.push(value)
    );
    return null;
  }
  const view = () => trayNavigation
    ? React.createElement(React.Fragment, null,
      React.createElement(TrayNavigation), pathname === '/' ? React.createElement(View) : null)
    : React.createElement(View);
  await act(async () => { renderer = create(view()); });
  return {
    get hook() { return hook; },
    listeners, statuses, toasts, activeToasts, calls, storage, transcriptsRef, navigationTimers, delayedWaits, context, subscriptions, removals, pendingRegistrations,
    get directStarts() { return directStarts; },
    runTrayAction: action => act(async () => {
      // Execute the actual native eval scripts, including the navigation bridge.
      const native = fs.readFileSync(new URL('../../src-tauri/src/tray.rs', import.meta.url), 'utf8');
      const section = action === 'settings'
        ? native.slice(native.indexOf('"settings" => {'), native.indexOf('"check_updates" =>'))
        : native.slice(native.indexOf('fn toggle_recording_handler'), native.indexOf('fn pause_recording_handler'));
      const scripts = [...section.matchAll(/window\.eval\(("(?:[^"\\]|\\.)*")\)/g)];
      assert.ok(scripts.length > 0, 'native tray action must reach the webview');
      for (const [, literal] of scripts) vm.runInContext(JSON.parse(literal), sandbox);
      renderer.update(view());
    }),
    render: () => act(async () => { renderer.update(view()); }),
    unmount: () => act(async () => { renderer.unmount(); }),
  };
}

test('a save error shows the recovery folder and keeps the transcript recovery copy', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  const message = 'Recording save failed. Files kept in: /recordings/Meeting. Audio may be incomplete.';
  await state.listeners.get('recording-stopped')({ payload: {
    folder_path: '/recordings/Meeting', meeting_name: 'Meeting', save_error: message,
  } });
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.equal(state.toasts[0][1].description, message);
  assert.equal(state.storage.get('last_recording_folder_path'), '/recordings/Meeting');

  // Main window calls this after the stop command rejects. Tray stops use the event alone.
  await state.hook.handleRecordingStop(false);
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.equal(state.toasts[0][1].description, message);
  assert.equal(state.calls.recoveryReads.length, 0);
  assert.equal(state.calls.save, 0);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.calls.markSaved, 0);
  assert.ok(state.calls.flush > 0);
});

test('a later successful stop clears the prior save error', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Write failed' } });
  await state.listeners.get('recording-stopped')({ payload: { save_error: null } });
  await state.hook.handleRecordingStop(false);
  assert.equal(state.calls.recoveryReads.length, 0);
  assert.equal(state.statuses.at(-1).status, 'IDLE');
});

test('a save error that arrives during post-processing prevents a success result', async t => {
  let finishRead;
  const state = await loadHook({ loadStored: () => new Promise(resolve => { finishRead = resolve; }) });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  assert.equal(typeof finishRead, 'function');
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Final audio write failed' } });
  finishRead([]);
  await stopping;
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.equal(state.toasts.at(-1)[1].description, 'Final audio write failed');
  assert.equal(state.calls.save, 0);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.calls.markSaved, 0);
});

test('subscriptions stay active across renders and use the latest callbacks', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  const latestStatuses = [];
  for (let i = 0; i < 20; i++) {
    state.context.setStatus = status => latestStatuses.push({ status });
    await state.render();
    assert.equal(state.subscriptions.get('recording-stopped'), 1);
    assert.equal(state.subscriptions.get('recording-started'), 1);
    assert.equal(state.removals.size, 0);
  }
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Current write failed' } });
  assert.equal(latestStatuses.at(-1).status, 'ERROR');
  assert.equal(state.statuses.length, 0);
});

test('a new recording clears the prior error before its stop event arrives', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Previous write failed' } });
  state.listeners.get('recording-started')({ payload: {} });
  // A transcription error can call this before the next recording-stopped event.
  await state.hook.handleRecordingStop(false);
  assert.equal(state.calls.recoveryReads.length, 0);
  assert.equal(state.statuses.at(-1).status, 'IDLE');
});

test('duplicate post-processing cannot erase a failed save in the same recording', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Current write failed' } });
  await state.hook.handleRecordingStop(false);
  await state.hook.handleRecordingStop(true);
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.equal(state.calls.save, 0);
  assert.equal(state.calls.markSaved, 0);
});

test('late listener registration is removed after unmount', async () => {
  const state = await loadHook({ deferRegistration: true });
  await state.unmount();
  await act(async () => { state.pendingRegistrations.forEach(complete => complete()); });
  assert.equal(state.listeners.size, 0);
  assert.equal(state.removals.get('recording-stopped'), 1);
  assert.equal(state.removals.get('recording-started'), 1);
});

const transcriptWarning = 'The final transcript may be incomplete. Transcribe saved audio again to recover missing text.';

test('a final transcript warning permits meeting save and replaces the success toast', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: {
    folder_path: '/recordings/Meeting', meeting_name: 'Meeting',
    save_error: null, transcript_warning: transcriptWarning,
  } });
  // Both a UI stop and a tray stop run this same post-processing handler.
  await state.hook.handleRecordingStop(true);
  assert.equal(state.calls.save, 1);
  assert.equal(state.calls.markSaved, 1);
  assert.equal(state.calls.clear, 1);
  assert.equal(state.toasts.at(-1)[0], 'Meeting saved. Transcript may be incomplete');
  assert.equal(state.toasts.at(-1)[1].description, transcriptWarning);
  assert.equal(state.toasts.at(-1)[1].action.label, 'View Meeting');
  assert.equal(state.statuses.at(-1).status, 'IDLE');
});

test('a late transcript warning replaces success without preventing meeting save', async t => {
  let finishRead;
  const state = await loadHook({ loadStored: () => new Promise(resolve => { finishRead = resolve; }) });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  await state.listeners.get('recording-stopped')({ payload: { transcript_warning: transcriptWarning } });
  finishRead([]);
  await stopping;
  assert.equal(state.calls.save, 1);
  assert.equal(state.toasts.at(-1)[1].description, transcriptWarning);
});

test('audio save failure remains an error when the final transcript also fails', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: {
    transcript_warning: transcriptWarning, save_error: 'Audio save failed',
  } });
  await state.hook.handleRecordingStop(false);
  assert.equal(state.calls.save, 0);
  assert.equal(state.calls.markSaved, 0);
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.equal(state.toasts.at(-1)[0], 'Recording save failed');
});

test('a new recording clears the transcript warning before a successful stop', async t => {
  const state = await loadHook({ allowSuccess: true });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { transcript_warning: transcriptWarning } });
  assert.equal(state.activeToasts.get('recording-transcript-incomplete')[1].description, transcriptWarning);
  state.listeners.get('recording-started')({ payload: {} });
  assert.equal(state.activeToasts.has('recording-transcript-incomplete'), false);
  await state.hook.handleRecordingStop(true);
  assert.equal(state.calls.save, 1);
  assert.equal(state.activeToasts.size, 1);
  assert.equal(state.toasts.at(-1)[0], 'Recording saved successfully!');
});


for (const pendingStep of ['recovery read', 'meeting save', 'recovery update', 'meeting list', 'meeting fetch']) {
  test(`a new recording during ${pendingStep} cancels the previous stop UI work`, async t => {
    let finishStep;
    const pending = () => new Promise(resolve => { finishStep = resolve; });
    const options = {
      'recovery read': { loadStored: pending }, 'meeting save': { save: pending },
      'recovery update': { markSaved: pending }, 'meeting list': { refetch: pending },
      'meeting fetch': { getMeeting: pending },
    };
    const state = await loadHook(options[pendingStep]);
    t.after(state.unmount);
    await state.listeners.get('recording-stopped')({ payload: { transcript_warning: transcriptWarning } });
    const stopping = state.hook.handleRecordingStop(true);
    await new Promise(setImmediate);
    assert.equal(typeof finishStep, 'function');
    state.listeners.get('recording-started')({ payload: {} });
    state.transcriptsRef.current = [{ text: 'New recording transcript' }];
    state.storage.set('indexeddb_current_meeting_id', 'new-recording');
    state.statuses.push({ status: 'RECORDING' });
    const changes = { statuses: state.statuses.length, active: state.calls.active.length, disabled: state.calls.disabled.length };
    finishStep(pendingStep === 'recovery read' ? []
      : { meeting_id: 'saved-meeting', title: 'Saved meeting' });
    await stopping;
    assert.equal(state.calls.save, 1);
    assert.equal(state.calls.markSaved, 1);
    assert.deepEqual(state.calls.markedIds, ['old-recording']);
    assert.equal(state.calls.clear, 0);
    assert.equal(state.calls.navigation.length, 0);
    assert.equal(state.activeToasts.has('recording-transcript-incomplete'), false);
    assert.equal(state.transcriptsRef.current[0].text, 'New recording transcript');
    assert.equal(state.storage.get('indexeddb_current_meeting_id'), 'new-recording');
    assert.equal(state.statuses.length, changes.statuses);
    assert.equal(state.calls.active.length, changes.active);
    assert.equal(state.calls.disabled.length, changes.disabled);
  });
}

test('a late save error cannot become success when a new recording starts', async t => {
  let finishRead;
  const state = await loadHook({ loadStored: () => new Promise(resolve => { finishRead = resolve; }) });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Previous save failed' } });
  state.listeners.get('recording-started')({ payload: {} });
  state.statuses.push({ status: 'RECORDING' });
  finishRead([]);
  await stopping;
  assert.equal(state.calls.save, 0);
  assert.equal(state.calls.markSaved, 0);
  assert.equal(state.statuses.at(-1).status, 'RECORDING');
});

test('a new recording cancels the prior stop delayed navigation', async t => {
  const state = await loadHook({ allowSuccess: true, deferNavigation: true });
  t.after(state.unmount);
  await state.hook.handleRecordingStop(true);
  assert.equal(state.navigationTimers.length, 1);
  state.listeners.get('recording-started')({ payload: {} });
  state.transcriptsRef.current = [{ text: 'New recording transcript' }];
  state.storage.set('indexeddb_current_meeting_id', 'new-recording');
  state.statuses.push({ status: 'RECORDING' });
  state.navigationTimers[0]();
  assert.equal(state.calls.clear, 0);
  assert.equal(state.calls.navigation.length, 0);
  assert.equal(state.transcriptsRef.current[0].text, 'New recording transcript');
  assert.equal(state.storage.get('indexeddb_current_meeting_id'), 'new-recording');
  assert.equal(state.statuses.at(-1).status, 'RECORDING');
});

test('a successful stop dismisses an earlier transcript warning', async t => {
  const state = await loadHook({ allowSuccess: true });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { transcript_warning: transcriptWarning } });
  await state.listeners.get('recording-stopped')({ payload: { transcript_warning: null } });
  await state.hook.handleRecordingStop(true);
  assert.equal(state.activeToasts.has('recording-transcript-incomplete'), false);
  assert.equal(state.toasts.at(-1)[0], 'Recording saved successfully!');
});

test('an older stop cannot block or release the newer stop guard', async t => {
  const finishSaves = [];
  const state = await loadHook({ allowSuccess: true, save: () => new Promise(resolve => finishSaves.push(resolve)) });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { transcript_warning: transcriptWarning, save_token: 'old-token' } });
  const first = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  state.listeners.get('recording-started')({ payload: {} });
  await state.listeners.get('recording-stopped')({ payload: { save_token: 'new-token' } });
  const second = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  assert.equal(finishSaves.length, 2);
  assert.deepEqual(state.calls.saveAcks, []);
  finishSaves[0]({ meeting_id: 'first-meeting' });
  await first;
  assert.deepEqual(state.calls.saveAcks, ['old-token']);
  await state.hook.handleRecordingStop(true);
  assert.equal(state.calls.save, 2);
  finishSaves[1]({ meeting_id: 'second-meeting' });
  await second;
  assert.deepEqual(state.calls.saveAcks, ['old-token', 'new-token']);
  assert.equal(state.activeToasts.has('recording-transcript-incomplete'), false);
});

test('a rejected old meeting save cannot set the new recording to error', async t => {
  let rejectSave;
  const state = await loadHook({ save: () => new Promise((_, reject) => { rejectSave = reject; }) });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  state.listeners.get('recording-started')({ payload: {} });
  state.statuses.push({ status: 'RECORDING' });
  rejectSave(new Error('Previous database save failed'));
  await stopping;
  assert.equal(state.statuses.at(-1).status, 'RECORDING');
  // The user still learns that the earlier meeting was not saved.
  assert.equal(state.toasts.length, 1);
  assert.equal(state.toasts[0][0], 'Failed to save the previous meeting');
  assert.match(state.toasts[0][1].description, /Previous database save failed/);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.calls.markSaved, 0);
});

for (const pendingStep of ['recovery read', 'meeting save']) {
  test(`page unmount during ${pendingStep} keeps the recording save active`, async t => {
    let finishStep;
    const pending = () => new Promise(resolve => { finishStep = resolve; });
    const state = await loadHook(pendingStep === 'meeting save' ? { save: pending } : { loadStored: pending });
    t.after(state.unmount);
    const stopping = state.hook.handleRecordingStop(true);
    await new Promise(setImmediate);
    await state.unmount();
    assert.equal(typeof state.listeners.get('recording-started'), 'function');
    finishStep(pendingStep === 'meeting save'
      ? { meeting_id: 'saved-meeting' }
      : []);
    await stopping;
    assert.equal(state.calls.save, 1);
    assert.equal(state.calls.markSaved, 1);
    assert.deepEqual(state.calls.markedIds, ['old-recording']);
    // The saved meeting's transcript is cleared, but the user is not navigated away.
    assert.equal(state.calls.clear, 1);
    assert.equal(state.calls.navigation.length, 0);
    assert.equal(state.toasts.length, 0);
    assert.equal(state.statuses.at(-1).status, 'IDLE');
    assert.equal(state.calls.active.at(-1), false);
    assert.equal(state.listeners.size, 0);
  });
}

test('page unmount before a requested stop returns keeps its save error and start events', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  // The Stop button marks the stop before stop_recording returns.
  state.hook.setIsStopping(true);
  await state.unmount();
  assert.equal(typeof state.listeners.get('recording-stopped'), 'function');
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Audio save failed' } });
  await state.hook.handleRecordingStop(false);
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.equal(state.calls.recoveryReads.length, 0);
  assert.equal(state.listeners.size, 0);
});

test('a new recording after an unmounted requested stop cancels the old stop UI work', async t => {
  let finishRead;
  const state = await loadHook({ loadStored: () => new Promise(resolve => { finishRead = resolve; }) });
  t.after(state.unmount);
  state.hook.setIsStopping(true);
  await state.unmount();
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  state.listeners.get('recording-started')({ payload: {} });
  state.statuses.push({ status: 'RECORDING' });
  const changes = { statuses: state.statuses.length, active: state.calls.active.length };
  finishRead([]);
  await stopping;
  assert.equal(state.calls.save, 1);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.statuses.length, changes.statuses);
  assert.equal(state.calls.active.length, changes.active);
  assert.equal(state.listeners.size, 0);
});

test('a requested stop that never reaches the handler releases listeners at the next start', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  state.hook.setIsStopping(true);
  await state.unmount();
  assert.equal(state.listeners.size, 2);
  state.listeners.get('recording-started')({ payload: {} });
  assert.equal(state.listeners.size, 0);
});

test('a finished stop request without post-processing releases listeners after unmount', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  state.hook.setIsStopping(true);
  await state.unmount();
  assert.equal(state.listeners.size, 2);
  state.statuses.push({ status: 'SAVING' });
  state.hook.setIsStopping(false);
  assert.equal(state.listeners.size, 0);
  assert.equal(state.statuses.at(-1).status, 'SAVING');
});

test('a finished request keeps an unmounted handler listening until its save ends', async t => {
  let finishSave;
  const state = await loadHook({ save: () => new Promise(resolve => { finishSave = resolve; }) });
  t.after(state.unmount);
  state.hook.setIsStopping(true);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  await state.unmount();
  state.hook.setIsStopping(false);
  assert.equal(typeof state.listeners.get('recording-stopped'), 'function');
  finishSave({ meeting_id: 'saved-meeting' });
  await stopping;
  assert.equal(state.calls.save, 1);
  assert.equal(state.listeners.size, 0);
});

test('an unsaved stop after unmount still ends the meeting', async t => {
  const state = await loadHook();
  t.after(state.unmount);
  state.hook.setIsStopping(true);
  await state.unmount();
  await state.hook.handleRecordingStop(false);
  assert.equal(state.statuses.at(-1).status, 'IDLE');
  assert.equal(state.calls.active.at(-1), false);
  assert.equal(state.calls.save, 0);
});

test('unmount before delayed navigation still resets the saved recording', async t => {
  const state = await loadHook({ allowSuccess: true, deferNavigation: true });
  t.after(state.unmount);
  await state.hook.handleRecordingStop(true);
  assert.equal(state.navigationTimers.length, 1);
  await state.unmount();
  state.navigationTimers[0]();
  assert.equal(state.calls.navigation.length, 0);
  assert.equal(state.calls.clear, 1);
  assert.equal(state.statuses.at(-1).status, 'IDLE');
  assert.equal(state.listeners.size, 0);
});

test('a new recording after unmount is protected from the old navigation timer', async t => {
  const state = await loadHook({ allowSuccess: true, deferNavigation: true });
  t.after(state.unmount);
  await state.hook.handleRecordingStop(true);
  await state.unmount();
  // The sidebar can open Home and start a new recording without reloading the app.
  assert.equal(typeof state.listeners.get('recording-started'), 'function');
  state.listeners.get('recording-started')({ payload: {} });
  state.storage.set('indexeddb_current_meeting_id', 'new-recording');
  state.transcriptsRef.current = [{ id: 'new-segment', text: 'New recording transcript' }];
  state.statuses.push({ status: 'RECORDING' });
  state.navigationTimers[0]();
  assert.equal(state.calls.clear, 0);
  assert.equal(state.calls.navigation.length, 0);
  assert.equal(state.transcriptsRef.current[0].text, 'New recording transcript');
  assert.equal(state.storage.get('indexeddb_current_meeting_id'), 'new-recording');
  assert.equal(state.statuses.at(-1).status, 'RECORDING');
  assert.equal(state.listeners.size, 0);
});

test('a cleared context before the final snapshot keeps the stop transcript', async t => {
  const state = await loadHook({ deferDelayMs: 500 });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  assert.equal(state.delayedWaits.length, 1);
  // A new start can clear the context before its recording-started event arrives.
  state.transcriptsRef.current = [];
  state.delayedWaits[0]();
  await stopping;
  assert.equal(state.calls.savedMeetings[0][1].map(t => t.text).join('|'), 'Keep this transcript');
});

test('a new recording after page unmount preserves the old save and the new recovery ID', async t => {
  let finishRead;
  const state = await loadHook({ loadStored: () => new Promise(resolve => { finishRead = resolve; }) });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  await state.unmount();
  state.listeners.get('recording-started')({ payload: {} });
  state.storage.set('indexeddb_current_meeting_id', 'new-recording');
  finishRead([]);
  await stopping;
  assert.equal(state.calls.save, 1);
  assert.equal(state.calls.markSaved, 1);
  assert.deepEqual(state.calls.markedIds, ['old-recording']);
  assert.equal(state.storage.get('indexeddb_current_meeting_id'), 'new-recording');
  assert.equal(state.listeners.size, 0);
});

test('a database save failure after unmount keeps recovery and reports an error', async t => {
  let rejectSave;
  const state = await loadHook({ save: () => new Promise((_, reject) => { rejectSave = reject; }) });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  await state.unmount();
  rejectSave(new Error('Database write failed'));
  await stopping;
  assert.equal(state.calls.markSaved, 0);
  assert.equal(state.storage.get('indexeddb_current_meeting_id'), 'old-recording');
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.match(state.toasts.at(-1)[1].description, /Database write failed/);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.listeners.size, 0);
});

test('a late audio save error after unmount still prevents recovery cleanup', async t => {
  let finishRead;
  const state = await loadHook({ loadStored: () => new Promise(resolve => { finishRead = resolve; }) });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  await state.unmount();
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Final audio write failed' } });
  finishRead([]);
  await stopping;
  assert.equal(state.calls.save, 0);
  assert.equal(state.calls.markSaved, 0);
  assert.equal(state.storage.get('indexeddb_current_meeting_id'), 'old-recording');
  assert.equal(state.statuses.at(-1).status, 'ERROR');
  assert.equal(state.listeners.size, 0);
});

test('a new recording during the wait saves the old transcript, final segments, and folder', async t => {
  const state = await loadHook({
    deferDelayMs: 500,
    loadStored: async () => [
      { id: 1, meetingId: 'old-recording', sequence_id: 1, text: 'Keep this transcript', timestamp: '00:00', speaker_label: 'You' },
      { id: 2, meetingId: 'old-recording', sequence_id: 2, text: 'Old final segment', timestamp: '00:01',
        audio_start_time: 1, audio_end_time: 2, duration: 1, speaker_label: 'Guest',
        candidate_speaker_ids: ['guest'], diarization_status: 'provisional' },
    ],
  });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: {
    folder_path: '/recordings/Old', meeting_name: 'Old meeting', transcript_warning: transcriptWarning,
  } });
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  assert.equal(state.delayedWaits.length, 1);
  state.listeners.get('recording-started')({ payload: {} });
  state.transcriptsRef.current = [{ id: 'new-segment', sequence_id: 1, text: 'New recording text' }];
  state.storage.set('indexeddb_current_meeting_id', 'new-recording');
  await state.listeners.get('recording-stopped')({ payload: {
    folder_path: '/recordings/New', meeting_name: 'New meeting',
  } });
  state.delayedWaits[0]();
  await stopping;
  const [title, transcripts, folder] = state.calls.savedMeetings[0];
  assert.equal(title, 'Old meeting');
  assert.equal(folder, '/recordings/Old');
  assert.deepEqual(Array.from(transcripts, t => t.text), ['Keep this transcript', 'Old final segment']);
  assert.equal(transcripts[0].speaker_label, 'You');
  assert.equal(transcripts[1].audio_start_time, 1);
  assert.equal(transcripts[1].audio_end_time, 2);
  assert.equal(transcripts[1].speaker_label, 'Guest');
  assert.equal(transcripts[1].candidate_speaker_ids[0], 'guest');
  assert.equal(transcripts[1].diarization_status, 'provisional');
  assert.deepEqual(state.calls.recoveryReads, ['old-recording']);
  assert.deepEqual(state.calls.markedIds, ['old-recording']);
  assert.equal(state.calls.refreshes, 1);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.calls.navigation.length, 0);
  assert.equal(state.storage.get('indexeddb_current_meeting_id'), 'new-recording');
  assert.equal(state.storage.get('last_recording_folder_path'), '/recordings/New');
});

test('a new recording during the 500 ms wait does not skip the old save', async t => {
  const state = await loadHook({ deferDelayMs: 500 });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  assert.equal(state.delayedWaits.length, 1);
  state.listeners.get('recording-started')({ payload: {} });
  state.transcriptsRef.current = [{ text: 'New recording text' }];
  state.storage.set('indexeddb_current_meeting_id', 'new-recording');
  state.delayedWaits[0]();
  await stopping;
  assert.equal(state.calls.save, 1);
  assert.equal(state.calls.savedMeetings[0][1][0].text, 'Keep this transcript');
  assert.deepEqual(state.calls.markedIds, ['old-recording']);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.calls.navigation.length, 0);
});

test('starting a new recording dismisses the old audio save-error notification', async t => {
  const state = await loadHook({ allowSuccess: true });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Previous audio save failed' } });
  assert.equal(state.activeToasts.has('recording-save-failed'), true);
  state.listeners.get('recording-started')({ payload: {} });
  await state.listeners.get('recording-stopped')({ payload: {} });
  await state.hook.handleRecordingStop(true);
  assert.equal(state.activeToasts.has('recording-save-failed'), false);
  assert.equal(state.toasts.at(-1)[0], 'Recording saved successfully!');
});

test('a recovery read failure keeps the original transcript snapshot for saving', async t => {
  const state = await loadHook({
    deferDelayMs: 500,
    loadStored: async () => { throw new Error('IndexedDB read failed'); },
  });
  t.after(state.unmount);
  const stopping = state.hook.handleRecordingStop(true);
  await new Promise(setImmediate);
  state.transcriptsRef.current = [];
  state.listeners.get('recording-started')({ payload: {} });
  state.delayedWaits[0]();
  await stopping;
  assert.equal(state.calls.save, 1);
  assert.equal(state.calls.savedMeetings[0][1][0].text, 'Keep this transcript');
});

test('auto enhancement starts with the saved meeting ID and audio folder after SQLite commit', async t => {
  const enhanced = [];
  const state = await loadHook({ allowSuccess: true, autoEnhance: async (...args) => {
    assert.equal(state.calls.save, 1);
    assert.equal(state.calls.markSaved, 1);
    enhanced.push(args);
    return true;
  } });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { folder_path: '/recordings/Meeting', meeting_name: 'Meeting' } });
  await state.hook.handleRecordingStop(true);
  assert.deepEqual(enhanced, [['saved-meeting', '/recordings/Meeting']]);
});

test('a reported save failure releases only its own exit token after keeping recovery data', async t => {
  const state = await loadHook({ save: async () => { throw new Error('Database unavailable'); } });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_token: 'failed-token' } });
  assert.deepEqual(state.calls.saveAcks, []);
  await state.hook.handleRecordingStop(true);
  assert.deepEqual(state.calls.saveAcks, ['failed-token']);
  assert.deepEqual(state.calls.saveAckResults, [{ saveToken: 'failed-token', saveSucceeded: false }]);
  assert.equal(state.calls.markSaved, 0);
  assert.equal(state.calls.clear, 0);
  assert.equal(state.statuses.at(-1).status, 'ERROR');
});

test('a failed save acknowledgement keeps a persistent retry until it succeeds', async t => {
  let attempts = 0;
  const state = await loadHook({ allowSuccess: true, acknowledge: async () => {
    if (++attempts === 1) throw new Error('Temporary IPC failure');
  } });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_token: 'retry-token' } });
  await state.hook.handleRecordingStop(true);
  const options = state.toasts.find(([title]) => title === 'Could not finish the recording save status')[1];
  assert.equal(options.duration, Infinity);
  assert.equal(options.dismissible, false);
  assert.equal(options.closeButton, false);
  assert.equal(state.activeToasts.has(options.id), true);
  options.action.onClick({ preventDefault() {} });
  await new Promise(setImmediate);
  assert.equal(attempts, 2);
  assert.equal(state.activeToasts.has(options.id), false);
});

for (const action of ['settings', 'start']) {
  test(`tray ${action} during a pending save keeps its handler and acknowledges its token`, async t => {
    let finishRead;
    const state = await loadHook({
      trayNavigation: true,
      allowSuccess: true,
      loadStored: () => new Promise(resolve => { finishRead = resolve; }),
    });
    t.after(state.unmount);
    await state.listeners.get('recording-stopped')({ payload: { save_token: 'pending-token' } });
    const stopping = state.hook.handleRecordingStop(true);
    await new Promise(setImmediate);
    assert.equal(typeof finishRead, 'function');
    await state.runTrayAction(action);
    assert.deepEqual(state.calls.saveAcks, []);
    if (action === 'settings') assert.equal(state.calls.navigation.at(-1), '/settings');
    else assert.equal(state.directStarts, 1, 'Start on the home page reaches the existing recording control');
    finishRead([]);
    await stopping;
    assert.equal(state.calls.save, 1);
    assert.deepEqual(state.calls.saveAcks, ['pending-token']);
  });
}

test('tray Settings then Start preserves the save-status Retry after an acknowledgement failure', async t => {
  let attempts = 0;
  const state = await loadHook({ trayNavigation: true, allowSuccess: true, acknowledge: async () => {
    if (++attempts === 1) throw new Error('Temporary IPC failure');
  } });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_token: 'retry-token' } });
  await state.hook.handleRecordingStop(true);
  const options = state.toasts.find(([title]) => title === 'Could not finish the recording save status')[1];
  await state.runTrayAction('settings');
  assert.equal(state.activeToasts.has(options.id), true);
  await state.runTrayAction('start');
  assert.equal(state.calls.navigation.at(-1), '/');
  assert.equal(state.storage.get('autoStartRecording'), 'true', 'Start from Settings is handed to the home page');
  assert.equal(state.activeToasts.has(options.id), true);
  options.action.onClick({ preventDefault() {} });
  await new Promise(setImmediate);
  assert.equal(attempts, 2);
  assert.deepEqual(state.calls.saveAcks, ['retry-token', 'retry-token']);
  assert.deepEqual(state.calls.saveAckResults, [
    { saveToken: 'retry-token', saveSucceeded: true },
    { saveToken: 'retry-token', saveSucceeded: true },
  ]);
  assert.equal(state.activeToasts.has(options.id), false);
});

/** Load the real recovery service with one segment still waiting for the batch timer. */
async function recoveryWithPendingSegment() {
  const stored = [];
  const state = { stored, failWrites: false };
  const complete = result => {
    const request = { result };
    queueMicrotask(() => request.onsuccess?.());
    return request;
  };
  const database = { transaction: () => {
    if (state.failWrites) throw new Error('Storage is full');
    return { objectStore: name => name === 'transcripts'
      ? { add: value => { stored.push(value.text); return complete(stored.length); } }
      : { get: () => complete(undefined) } };
  } };
  const { indexedDBService } = loadTsModule(
    new URL('../../src/services/indexedDBService.ts', import.meta.url),
    name => { throw new Error(`Unexpected import: ${name}`); },
    {
      console: { log() {}, warn() {}, error() {} },
      indexedDB: { open: () => complete(database) },
      // The app closes before the batch timer can run.
      setTimeout: () => 1, clearTimeout() {},
    },
  );
  await indexedDBService.saveTranscript('old-recording', { sequence_id: 1, text: 'First segment' });
  await indexedDBService.saveTranscript('old-recording', { sequence_id: 2, text: 'Last segment' });
  assert.deepEqual(stored, ['First segment'], 'the last segment must still be in the batch');
  state.flush = rethrow => indexedDBService.flushPendingTranscripts(rethrow);
  return state;
}

const failedStops = {
  'an audio save error before post-processing': { payload: { save_error: 'Audio save failed' }, callApi: false },
  'an audio save error during post-processing': { payload: {}, lateError: 'Late audio failure', callApi: true },
  'a database save error': { payload: {}, save: async () => { throw new Error('Database is locked'); }, callApi: true },
  'a stop without a database save': { payload: {}, callApi: false },
};

for (const [name, { payload, lateError, save, callApi }] of Object.entries(failedStops)) {
  test(`${name} stores the last segment before it releases the save token`, async t => {
    const recovery = await recoveryWithPendingSegment();
    let storedAtRelease;
    const state = await loadHook({
      save,
      flushRecovery: recovery.flush,
      loadStored: async () => {
        if (lateError) state.listeners.get('recording-stopped')({ payload: { save_error: lateError, save_token: 'stop-1' } });
        return [];
      },
      acknowledge: async () => { storedAtRelease = [...recovery.stored]; },
    });
    t.after(state.unmount);
    await state.listeners.get('recording-stopped')({ payload: { ...payload, save_token: 'stop-1' } });
    await state.hook.handleRecordingStop(callApi);
    assert.deepEqual(storedAtRelease, ['First segment', 'Last segment']);
    assert.deepEqual(state.calls.saveAckResults, [{ saveToken: 'stop-1', saveSucceeded: false }]);
    assert.equal(state.calls.markSaved, 0);
    assert.equal(state.activeToasts.has('recording-recovery-write-failed'), false);
  });
}

test('a failed recovery write is reported, releases the save token, and clears after a retry', async t => {
  const recovery = await recoveryWithPendingSegment();
  recovery.failWrites = true;
  const state = await loadHook({ flushRecovery: recovery.flush });
  t.after(state.unmount);
  await state.listeners.get('recording-stopped')({ payload: { save_error: 'Audio save failed', save_token: 'stop-1' } });
  await state.hook.handleRecordingStop(false);
  assert.equal(state.activeToasts.get('recording-recovery-write-failed')[0], 'Could not save the full transcript for recovery');
  assert.ok(state.activeToasts.has('recording-save-failed'), 'the audio error must stay visible');
  assert.deepEqual(state.calls.saveAckResults, [{ saveToken: 'stop-1', saveSucceeded: false }]);
  assert.equal(state.statuses.at(-1).status, 'ERROR');

  // The page and the global provider can both process one failed stop.
  recovery.failWrites = false;
  await state.hook.handleRecordingStop(false);
  assert.deepEqual(recovery.stored, ['First segment', 'Last segment']);
  assert.equal(state.activeToasts.has('recording-recovery-write-failed'), false);
});
