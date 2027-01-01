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

const { BlockComponent } = load('components/AISummary/Block.tsx', {});

async function mount(t, content) {
  const state = { content, type: 'text' };
  function Harness() {
    const [block, setBlock] = React.useState({ id: 'a', color: 'default', ...state });
    const update = patch => { Object.assign(state, patch); setBlock(old => ({ ...old, ...patch })); };
    return React.createElement(BlockComponent, {
      block, isSelected: false, onChange: value => update({ content: value }),
      onTypeChange: type => update({ type }), onMouseDown() {}, onMouseEnter() {},
      onMouseUp() {}, onKeyDown() {}, onContextMenu() {},
    });
  }
  let renderer;
  await act(async () => {
    renderer = create(React.createElement(Harness), {
      createNodeMock: () => ({ style: {}, children: [], focus() {}, setSelectionRange() {} }),
    });
  });
  t.after(() => act(() => renderer.unmount()));
  const textarea = () => renderer.root.findByType('textarea');
  return {
    state,
    type: value => act(async () => textarea().props.onChange({ target: { value, style: {} } })),
    press: key => act(async () => textarea().props.onKeyDown({ key, preventDefault() {} })),
    menuButtons: () => renderer.root.findAllByType('button').length,
  };
}

test('a typed slash stays in the text when the menu is closed with Escape', async t => {
  const block = await mount(t, 'and');
  await block.type('and/');
  assert.equal(block.state.content, 'and/');
  assert.equal(block.menuButtons(), 4);
  await block.press('Escape');
  assert.equal(block.state.content, 'and/');
  assert.equal(block.menuButtons(), 0);
});

test('a command removes only its own slash text and keeps the block content', async t => {
  const block = await mount(t, 'Keep this');
  await block.type('Keep this /');
  await block.type('Keep this /bul');
  await block.press('Enter');
  assert.equal(block.state.content, 'Keep this');
  assert.equal(block.state.type, 'bullet');
});
