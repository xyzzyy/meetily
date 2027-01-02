// Runs the summary view against a real BlockNote editor, so that a change of
// summary data must change the editor document.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import test from 'node:test';
import vm from 'node:vm';
import { Window } from 'happy-dom';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

const window = new Window();
for (const name of [
  'window', 'document', 'navigator', 'Node', 'Element', 'HTMLElement',
  'DocumentFragment', 'DOMParser', 'MutationObserver', 'getComputedStyle',
]) {
  Object.defineProperty(globalThis, name, {
    configurable: true, writable: true, value: name === 'window' ? window : window[name],
  });
}
const { BlockNoteEditor } = createRequire(import.meta.url)('@blocknote/core');
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function load(path, modules) {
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
    console: { log() {}, warn() {}, error: console.error }, setTimeout: callback => callback(), clearTimeout() {},
  });
  return module.exports;
}

let view;
const { BlockNoteSummaryView } = load('components/AISummary/BlockNoteSummaryView.tsx', {
  // Like the real hook, the editor reads its options only at mount.
  '@blocknote/react': { useCreateBlockNote: ({ initialContent }) =>
    React.useState(() => BlockNoteEditor.create({ initialContent }))[0] },
  '@blocknote/shadcn': { BlockNoteView: props => { view = props; return null; } },
  '@blocknote/shadcn/style.css': {},
  '@blocknote/core/fonts/inter.css': {},
  '@/lib/blocknote-markdown': { blocksToMarkdownSafely: async (editor, blocks) =>
    ({ ok: true, markdown: await editor.blocksToMarkdownLossy(blocks) }) },
  '@/lib/transcript-reference-plugin': { TranscriptReferenceExtension: {} },
  '@/contexts/ThemeContext': { useTheme: () => ({ resolvedTheme: 'light' }) },
  './index': { AISummary: () => null },
});

const blocks = text => ({ summary_json: [{ id: text, type: 'paragraph', content: text }] });
const shown = () => view.editor.document
  .flatMap(block => block.content.map(part => part.text)).join(' ').trim();
const settle = () => act(() => new Promise(resolve => setImmediate(resolve)));

async function edit(text) {
  await act(async () => {
    view.editor.replaceBlocks(view.editor.document, blocks(text).summary_json);
    view.onChange();
  });
}

async function mount(t, summaryData, onSave = async () => {}, ref = React.createRef()) {
  const dirty = [];
  const element = data => React.createElement(BlockNoteSummaryView, {
    ref, summaryData: data, onSave, onDirtyChange: value => dirty.push(value),
  });
  let renderer;
  await act(async () => { renderer = create(element(summaryData)); });
  await settle();
  t.after(() => act(() => renderer.unmount()));
  return {
    ref, dirty,
    async replace(data) {
      await act(async () => { renderer.update(element(data)); });
      await settle();
    },
  };
}

for (const [name, before, after] of [
  ['Markdown to stored blocks', { markdown: 'old' }, blocks('new')],
  ['stored blocks to stored blocks', blocks('old'), blocks('new')],
  ['stored blocks to Markdown', blocks('old'), { markdown: 'new' }],
  ['Markdown to Markdown', { markdown: 'old' }, { markdown: 'new' }],
]) {
  test(`a change from ${name} shows and copies only the new content`, async t => {
    const summary = await mount(t, before);
    assert.equal(shown(), 'old');
    await edit('unsaved');

    await summary.replace(after);

    assert.equal(shown(), 'new');
    assert.equal((await summary.ref.current.getMarkdown()).trim(), 'new');
    assert.equal(summary.ref.current.isDirty, false);
    assert.equal(summary.dirty.at(-1), false);
  });
}

test('an edit made during a save stays dirty and is saved next', async t => {
  const saved = [];
  let finishSave;
  const summary = await mount(t, blocks('old'), data => {
    saved.push(data.markdown.trim());
    return new Promise(resolve => { finishSave = resolve; });
  });
  await edit('first');
  let saving;
  await act(async () => { saving = summary.ref.current.saveSummary(); });
  await edit('second');
  await act(async () => { finishSave(); await saving; });

  assert.equal(summary.ref.current.isDirty, true);
  assert.equal(summary.dirty.at(-1), true);
  await act(async () => { saving = summary.ref.current.saveSummary(); });
  await act(async () => { finishSave(); await saving; });
  assert.deepEqual(saved, ['first', 'second']);
  assert.equal(summary.ref.current.isDirty, false);
});

function loadMeetingData(invoke = async () => {}) {
  return load('hooks/meeting-details/useMeetingData.ts', {
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => ({ meetings: [] }) },
    '@tauri-apps/api/core': { invoke },
    sonner: { toast: { success() {}, error() {} } },
    '@/lib/summary-content': { hasVisibleSummaryContent: () => true },
  }).useMeetingData;
}

test('a second Save keeps the saved edit and the editor', async t => {
  const saved = [];
  let fail = false;
  const useMeetingData = loadMeetingData(async (_command, { summary }) => {
    if (fail) throw new Error('disk full');
    saved.push(summary.summary_json[0].content[0]?.text ?? summary.summary_json[0].content);
  });
  const meeting = { id: 'm', title: 'Synthetic', transcripts: [] };
  const summaryData = blocks('old');
  let data;
  function Probe() {
    data = useMeetingData({ meeting, summaryData });
    return null;
  }
  let renderer;
  await act(async () => { renderer = create(React.createElement(Probe)); });
  t.after(() => act(() => renderer.unmount()));
  await mount(t, data.aiSummary, data.handleSaveSummary, data.blockNoteSummaryRef);
  const editor = view.editor;

  await edit('new');
  fail = true;
  await act(() => data.saveAllChanges());
  assert.equal(data.blockNoteSummaryRef.current.isDirty, true);
  fail = false;
  await act(() => data.saveAllChanges());
  await act(() => data.saveAllChanges());

  assert.deepEqual(saved, ['new']);
  assert.equal(view.editor, editor);
  assert.equal(data.aiSummary.markdown.trim(), 'new', 'the page keeps what was saved');
  assert.equal(shown(), 'new');
});

test('a saved edit is still shown when the view mounts again', async t => {
  const useMeetingData = loadMeetingData();
  const meeting = { id: 'm', title: 'Synthetic', transcripts: [] };
  const stored = blocks('old');
  let data;
  function Probe({ visible }) {
    data = useMeetingData({ meeting, summaryData: stored });
    return visible ? React.createElement(BlockNoteSummaryView, {
      ref: data.blockNoteSummaryRef, summaryData: data.aiSummary, onSave: data.handleSaveSummary,
    }) : null;
  }
  let renderer;
  await act(async () => { renderer = create(React.createElement(Probe, { visible: true })); });
  await settle();
  t.after(() => act(() => renderer.unmount()));
  await edit('saved edit');
  const editor = view.editor;
  await act(() => data.saveAllChanges());
  await settle();
  assert.equal(view.editor, editor, 'the save must not replace the editor');

  await act(async () => { renderer.update(React.createElement(Probe, { visible: false })); });
  await act(async () => { renderer.update(React.createElement(Probe, { visible: true })); });
  await settle();

  assert.equal(shown(), 'saved edit');
});

test('the meeting stays dirty only if the editor is still dirty after a save', async t => {
  const useMeetingData = loadMeetingData();
  let data;
  const meeting = { id: 'm', title: 'Synthetic', transcripts: [] };
  function Probe() {
    data = useMeetingData({ meeting, summaryData: null });
    return null;
  }
  let renderer;
  await act(async () => { renderer = create(React.createElement(Probe)); });
  t.after(() => act(() => renderer.unmount()));

  for (const stillDirty of [true, false]) {
    data.blockNoteSummaryRef.current = { isDirty: true, saveSummary: async () => {
      data.blockNoteSummaryRef.current.isDirty = stillDirty;
    } };
    await act(async () => { data.setIsSummaryDirty(true); });
    await act(() => data.saveAllChanges());
    assert.equal(data.isSummaryDirty, stillDirty);
  }
});

test('the saved summary stays current, and a second Save does not write it again', async t => {
  const saved = [];
  const { useMeetingData } = load('hooks/meeting-details/useMeetingData.ts', {
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => ({ meetings: [] }) },
    '@tauri-apps/api/core': { invoke: async (_command, { summary }) => { saved.push(summary.markdown.trim()); } },
    sonner: { toast: { success() {}, error() {} } },
    '@/lib/summary-content': { hasVisibleSummaryContent: () => true },
  });
  let data;
  const meeting = { id: 'm', title: 'Synthetic', transcripts: [] };
  const summaryData = { markdown: 'old' };
  function Page() {
    data = useMeetingData({ meeting, summaryData });
    return React.createElement(BlockNoteSummaryView, {
      ref: data.blockNoteSummaryRef, summaryData: data.aiSummary, onSave: data.handleSaveSummary,
    });
  }
  let renderer;
  await act(async () => { renderer = create(React.createElement(Page)); });
  await settle();
  t.after(() => act(() => renderer.unmount()));
  const editor = view.editor;

  await edit('new');
  await act(() => data.saveAllChanges());
  await act(() => data.saveAllChanges());

  assert.deepEqual(saved, ['new']);
  assert.equal(data.aiSummary.markdown.trim(), 'new');
  assert.equal(view.editor, editor, 'a save must not mount a new editor');
  assert.equal(shown(), 'new');
});
