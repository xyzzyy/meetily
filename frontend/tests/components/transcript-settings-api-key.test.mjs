import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';
import * as jsxRuntime from 'react/jsx-runtime';

const source = fs.readFileSync(new URL('../../src/components/TranscriptSettings.tsx', import.meta.url), 'utf8');
const compiled = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020, jsx: ts.JsxEmit.ReactJSX },
});
const passthrough = ({ children }) => children ?? null;
const icons = new Proxy({}, { get: () => () => null });

async function mount() {
  const require = name => {
    if (name === 'react') return React;
    if (name === 'react/jsx-runtime') return jsxRuntime;
    if (name === '@tauri-apps/api/core') return { invoke: async () => '' };
    if (name === 'lucide-react') return icons;
    if (name === './ui/button') return { Button: props => React.createElement('button', props) };
    if (name === './ui/input') return { Input: props => React.createElement('input', props) };
    if (name === './ui/label') return { Label: props => React.createElement('label', props) };
    if (name === './ui/select') {
      return { Select: passthrough, SelectContent: passthrough, SelectItem: passthrough, SelectTrigger: passthrough, SelectValue: passthrough };
    }
    if (name.startsWith('./')) return new Proxy({}, { get: () => passthrough });
    throw new Error(`Unexpected import: ${name}`);
  };
  const module = { exports: {} };
  vm.runInNewContext(compiled.outputText, {
    module, exports: module.exports, require, URL, setTimeout, clearTimeout, Set, Map,
    console: { log() {}, warn() {}, error() {} },
  });
  const config = { provider: 'openai', model: 'gpt-4o', apiKey: 'test-key' };
  let renderer;
  await act(async () => {
    renderer = create(React.createElement(module.exports.TranscriptSettings, {
      transcriptModelConfig: config, setTranscriptModelConfig: () => {},
    }));
  });
  return { renderer, unmount: () => act(async () => renderer.unmount()) };
}

test('API key lock and visibility buttons change action names without a pressed state', async () => {
  const view = await mount();
  try {
    const button = label => view.renderer.root.findAll(node => node.type === 'button' && node.props['aria-label'] === label)[0];
    assert.ok(button('Unlock API key'));
    assert.equal(button('Unlock API key').props['aria-pressed'], undefined);
    assert.ok(button('Show API key'));
    assert.equal(button('Show API key').props['aria-pressed'], undefined);
    await act(async () => button('Unlock API key').props.onClick());
    assert.ok(button('Lock API key'));
    assert.equal(button('Lock API key').props['aria-pressed'], undefined);
    await act(async () => button('Show API key').props.onClick());
    assert.ok(button('Hide API key'));
    assert.equal(button('Hide API key').props['aria-pressed'], undefined);
  } finally { await view.unmount(); }
});
