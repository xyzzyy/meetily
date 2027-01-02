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

test('a completed download does not replace the selected summary model', async t => {
  const handlers = new Map();
  const selections = [];
  const models = [
    { name: 'first', display_name: 'First', status: { type: 'available' }, size_mb: 100, context_size: 1024, description: '', gguf_file: 'first.gguf' },
    { name: 'second', display_name: 'Second', status: { type: 'available' }, size_mb: 100, context_size: 1024, description: '', gguf_file: 'second.gguf' },
  ];
  const { BuiltInModelManager } = load('components/BuiltInModelManager.tsx', {
    '@tauri-apps/api/core': { invoke: async command => command === 'builtin_ai_list_models' ? models : undefined },
    '@tauri-apps/api/event': { listen: async (name, handler) => {
      handlers.set(name, handler);
      return () => handlers.delete(name);
    } },
    '@tauri-apps/plugin-dialog': { confirm: async () => true },
    sonner: { toast: { success() {}, error() {}, info() {} } },
    '@/components/ui/button': { Button: ({ children, ...props }) => React.createElement('button', props, children) },
    '@/components/ui/alert': { Alert: stub('alert'), AlertDescription: stub('alert-description') },
    '@/lib/utils': { cn: (...values) => values.filter(Boolean).join(' ') },
    'lucide-react': { Download: stub('download'), RefreshCw: stub('refresh'), BadgeAlert: stub('badge'), Trash2: stub('trash') },
    '@/lib/onboarding-summary-model': { formatSummaryModelSizeLabelFromMb: () => '~100 MiB' },
  });

  let renderer;
  await act(async () => {
    renderer = create(React.createElement(BuiltInModelManager, {
      selectedModel: '', onModelSelect: name => selections.push(name),
    }));
  });
  t.after(() => act(() => renderer.unmount()));

  // The mount-time fetch selects the first available model.
  assert.deepEqual(selections, ['first']);

  // The user selects another model after the listener was registered.
  await act(async () => {
    renderer.update(React.createElement(BuiltInModelManager, {
      selectedModel: 'second', onModelSelect: name => selections.push(name),
    }));
  });
  await act(async () => {
    await handlers.get('builtin-ai-download-progress')({ payload: {
      model: 'second', progress: 100, status: 'completed',
    } });
  });

  assert.deepEqual(selections, ['first'], 'the completed download must keep the user selection');
});
