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
    console: { log() {}, warn() {}, error() {} }, setTimeout, clearTimeout, ...globals,
  });
  return module.exports;
}

const stub = name => () => React.createElement(name);
const text = node => {
  if (typeof node === 'string') return node;
  if (!node || typeof node !== 'object') return '';
  if (Array.isArray(node)) return node.map(text).join('');
  return text(node.props?.children);
};

test('the summary model manager does not repeat download notices from the global toast', async t => {
  const handlers = new Map();
  const calls = [];
  const toasts = { success: [], error: [], info: [] };
  const models = [
    { name: 'first', display_name: 'First', status: { type: 'not_downloaded' }, size_mb: 100, context_size: 1024, description: '', gguf_file: 'first.gguf' },
  ];
  let downloadError = null;
  const { BuiltInModelManager } = load('components/BuiltInModelManager.tsx', {
    '@tauri-apps/api/core': { invoke: async command => {
      calls.push(command);
      if (command === 'builtin_ai_list_models') return models;
      if (command === 'builtin_ai_download_model' && downloadError) throw downloadError;
      return undefined;
    } },
    '@tauri-apps/api/event': { listen: async (name, handler) => {
      handlers.set(name, handler);
      return () => handlers.delete(name);
    } },
    '@tauri-apps/plugin-dialog': { confirm: async () => true },
    sonner: { toast: {
      success: message => toasts.success.push(message),
      error: message => toasts.error.push(message),
      info: message => toasts.info.push(message),
    } },
    '@/components/ui/button': { Button: ({ children, ...props }) => React.createElement('button', props, children) },
    '@/components/ui/alert': { Alert: stub('alert'), AlertDescription: stub('alert-description') },
    '@/lib/utils': { cn: (...values) => values.filter(Boolean).join(' ') },
    'lucide-react': { Download: stub('download'), RefreshCw: stub('refresh'), BadgeAlert: stub('badge'), Trash2: stub('trash') },
    '@/lib/onboarding-summary-model': { formatSummaryModelSizeLabelFromMb: () => '~100 MiB' },
  });

  let renderer;
  await act(async () => {
    renderer = create(React.createElement(BuiltInModelManager, { selectedModel: 'first', onModelSelect() {} }));
  });
  t.after(() => act(() => renderer.unmount()));

  const button = label => renderer.root.findAllByType('button').find(item => text(item.props.children).includes(label));

  // The global DownloadProgressToast reports the completed event.
  const listCallsBefore = calls.filter(command => command === 'builtin_ai_list_models').length;
  await act(async () => {
    await handlers.get('builtin-ai-download-progress')({ payload: { model: 'first', progress: 100, status: 'completed' } });
  });
  assert.equal(calls.filter(command => command === 'builtin_ai_list_models').length, listCallsBefore + 1);
  assert.deepEqual(toasts.success, [], 'the manager must not add a second completion toast');

  // The global toast also reports the error event that the backend emits.
  downloadError = new Error('network failed');
  await act(async () => { button('Download').props.onClick({ stopPropagation() {} }); });
  assert.deepEqual(toasts.error, [], 'the manager must not add a second error toast');

  // The global toast reports the cancelled event that the backend emits.
  downloadError = null;
  await act(async () => { button('Download').props.onClick({ stopPropagation() {} }); });
  await act(async () => { button('Cancel').props.onClick({ stopPropagation() {} }); });
  assert.deepEqual(toasts.info, [], 'the manager must not add a second cancellation toast');
});
