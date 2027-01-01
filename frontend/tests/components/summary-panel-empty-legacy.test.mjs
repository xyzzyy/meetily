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

const stub = name => () => React.createElement(name);
const { SummaryPanel } = load('components/MeetingDetails/SummaryPanel.tsx', {
  '@/components/AISummary/BlockNoteSummaryView': { BlockNoteSummaryView: stub('editor') },
  '@/components/EmptyStateSummary': { EmptyStateSummary: ({ hasModel }) => React.createElement('empty', { hasModel }) },
  './SummaryGeneratorButtonGroup': { SummaryGeneratorButtonGroup: () => null },
  './SummaryUpdaterButtonGroup': { SummaryUpdaterButtonGroup: stub('save-buttons') },
  '@/components/LanguagePickerPopover': { LanguagePickerPopover: () => null },
  '@/components/ui/popover': { Popover: () => null, PopoverContent: () => null, PopoverTrigger: () => null },
  '@/components/ui/button': { Button: () => null },
  'lucide-react': { ChevronDown: () => null, Languages: () => null },
  sonner: { toast: { error() {}, success() {} } },
  '@/hooks/useRecentLanguages': { useRecentLanguages: () => ({ addRecent() {} }) },
  '@/lib/summary-language-preferences': new Proxy({}, { get: () => async () => ({ language: null, storage: 'metadata' }) }),
  '@/lib/summary-languages': { labelFor: code => code },
  '@/lib/summary-content': { hasVisibleSummaryContent: () => false },
});

async function render(t, props) {
  const base = {
    meeting: { id: 'm', title: 'Synthetic', created_at: '2026-01-01' }, transcripts: [],
    aiSummary: null, isSummaryDirty: false, summaryStatus: 'idle', summaryError: null,
    modelConfig: { provider: 'builtin-ai', model: 'gemma3:1b' }, customPrompt: '',
    availableTemplates: [], getSummaryStatusMessage: () => '',
  };
  let renderer;
  await act(async () => { renderer = create(React.createElement(SummaryPanel, { ...base, ...props })); });
  t.after(() => act(() => renderer.unmount()));
  return renderer.root;
}

test('a legacy summary keeps its editor while its last block is empty', async t => {
  const aiSummary = { Agenda: { title: 'Agenda', blocks: [] } };
  const root = await render(t, { aiSummary, isSummaryDirty: true });
  assert.equal(root.findAllByType('editor').length, 1);
  assert.equal(root.findAllByType('save-buttons').length, 1);
  assert.equal(root.findAllByType('empty').length, 0);
});

test('an empty summary without edits still shows the empty state', async t => {
  const root = await render(t, { aiSummary: { Agenda: { title: 'Agenda', blocks: [] } } });
  assert.equal(root.findAllByType('empty').length, 1);
});
