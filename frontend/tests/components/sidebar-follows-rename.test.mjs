import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function load(path, modules, globals = {}) {
  const source = fs.readFileSync(new URL(`../../src/${path}`, import.meta.url), 'utf8');
  const compiled = ts.transpileModule(source, { compilerOptions: {
    module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true,
  } });
  const require = name => {
    if (name === 'react') return React;
    if (name in modules) return modules[name];
    throw new Error(`Unexpected import: ${name}`);
  };
  const module = { exports: {} };
  vm.runInNewContext(compiled.outputText, {
    module, exports: module.exports, require, React,
    console: { log() {}, warn() {}, error: console.error }, setTimeout, clearTimeout, ...globals,
  });
  return module.exports;
}

test('the meeting page title follows a later sidebar rename but not an older sidebar list', async t => {
  let sidebarMeetings = [{ id: 'm', title: 'Older sidebar title' }];
  const { useMeetingData } = load('hooks/meeting-details/useMeetingData.ts', {
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => ({
      meetings: sidebarMeetings, setMeetings() {}, setCurrentMeeting() {},
    }) },
    '@tauri-apps/api/core': { invoke: async () => {} },
    sonner: { toast: { success() {}, error() {} } },
    '@/lib/summary-content': { hasVisibleSummaryContent: () => true },
  });
  const meeting = { id: 'm', title: 'Synthetic', transcripts: [] };
  let data;
  function Probe() {
    data = useMeetingData({ meeting, summaryData: null });
    return null;
  }
  let renderer;
  await act(async () => { renderer = create(React.createElement(Probe)); });
  t.after(() => act(() => renderer.unmount()));

  assert.equal(data.meetingTitle, 'Synthetic', 'an older sidebar list must not replace the meeting title');

  sidebarMeetings = [{ id: 'm', title: 'Renamed in sidebar' }];
  await act(async () => { renderer.update(React.createElement(Probe)); });
  assert.equal(data.meetingTitle, 'Renamed in sidebar');
});
