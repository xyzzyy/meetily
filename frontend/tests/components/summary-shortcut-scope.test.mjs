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

const { AISummary } = load('components/AISummary/index.tsx', {
  './Section': { Section: () => null },
  'lucide-react': { AlertTriangle: () => null },
}, {
  document: {
    activeElement: null,
    addEventListener: (name, listener) => { if (name === 'keydown') keydown = listener; },
    removeEventListener() {},
  },
  navigator: { clipboard: { writeText: text => copies.push(text) } },
  window: { innerWidth: 800, innerHeight: 600 },
});
let keydown;
const copies = [];

test('undo and copy shortcuts outside the summary keep their usual effect', async t => {
  const changes = [];
  const block = content => ({ Agenda: { title: 'Agenda', blocks: [{ id: 'Agenda-a', type: 'text', color: 'default', content }] } });
  const element = summary => React.createElement(AISummary, {
    summary, status: 'idle', error: null, onSummaryChange: value => changes.push(value),
    onRegenerateSummary() {},
  });
  const container = { contains: node => node === 'inside' };
  let renderer;
  await act(async () => {
    renderer = create(element(block('first')), { createNodeMock: () => container });
  });
  t.after(() => act(() => renderer.unmount()));
  await act(async () => { renderer.update(element(block('second'))); });

  const press = async (key, target) => {
    let prevented = false;
    await act(async () => { keydown({ key, target, metaKey: true, preventDefault() { prevented = true; } }); });
    return prevented;
  };
  assert.equal(await press('z', 'outside'), false);
  assert.equal(await press('c', 'outside'), false);
  assert.deepEqual(changes, []);
  // Copy of the text selected in one block stays with the browser.
  assert.equal(await press('c', 'inside'), false);
  assert.deepEqual(copies, []);

  assert.equal(await press('z', 'inside'), true);
  assert.equal(changes.length, 1);
  assert.equal(changes[0].Agenda.blocks[0].content, 'first');
});
