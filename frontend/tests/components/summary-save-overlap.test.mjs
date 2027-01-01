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

test('a second Save during a save does not start an overlapping write', async t => {
  const writes = [];
  const { useMeetingData } = load('hooks/meeting-details/useMeetingData.ts', {
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => ({ meetings: [] }) },
    '@tauri-apps/api/core': { invoke: () => new Promise(resolve => writes.push(resolve)) },
    sonner: { toast: { success() {}, error() {} } },
    '@/lib/summary-content': { hasVisibleSummaryContent: () => true },
  });
  const meeting = { id: 'm', title: 'Synthetic', transcripts: [] };
  const summaryData = { markdown: 'text' };
  let data;
  function Probe() {
    data = useMeetingData({ meeting, summaryData });
    return null;
  }
  let renderer;
  await act(async () => { renderer = create(React.createElement(Probe)); });
  t.after(() => act(() => renderer.unmount()));
  await act(async () => { data.handleSummaryChange({ markdown: 'edited' }); });

  let first, second;
  await act(async () => { first = data.saveAllChanges(); second = data.saveAllChanges(); });
  assert.equal(writes.length, 1);
  await act(async () => { writes.forEach(resolve => resolve()); await first; await second; });

  // The guard opens again after the save ends.
  await act(async () => { data.handleSummaryChange({ markdown: 'edited again' }); });
  await act(async () => { first = data.saveAllChanges(); });
  assert.equal(writes.length, 2);
  await act(async () => { writes[1](); await first; });
});
