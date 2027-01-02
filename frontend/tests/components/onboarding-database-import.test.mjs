import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

const source = fs.readFileSync(new URL('../../src/contexts/OnboardingContext.tsx', import.meta.url), 'utf8');
const code = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true },
}).outputText;

for (const oldDatabase of ['Homebrew', 'app data folder']) {
  test(`a failed import from the ${oldDatabase} is shown and no empty database is created`, async () => {
    const commands = [];
    const errors = [];
    const invoke = async command => {
      commands.push(command);
      if (command === 'check_first_launch') return true;
      if (command === 'check_homebrew_database') return oldDatabase === 'Homebrew' ? { exists: true } : null;
      if (command === 'check_default_legacy_database') return '/synthetic/meeting_minutes.db';
      if (command === 'import_and_initialize_database') throw 'synthetic import failure';
      return null;
    };
    const dependencies = {
      react: React,
      sonner: { toast: { error: (title, options) => errors.push(options.description) } },
      '@tauri-apps/api/core': { invoke },
      '@tauri-apps/api/event': { listen: async () => () => {} },
      '@/lib/onboarding-summary-model': { resolveOnboardingSummaryModelStatus: () => ({}) },
    };
    const module = { exports: {} };
    vm.runInNewContext(code, {
      module,
      exports: module.exports,
      require: name => {
        assert.ok(name in dependencies, `Unexpected import: ${name}`);
        return dependencies[name];
      },
      console: { log() {}, warn() {}, error() {} },
      navigator: { platform: 'MacIntel' },
      setTimeout,
      clearTimeout,
    });

    let renderer;
    await act(async () => {
      renderer = create(React.createElement(module.exports.OnboardingProvider));
    });
    assert.equal(commands.filter(name => name === 'import_and_initialize_database').length, 1);
    assert.ok(!commands.includes('initialize_fresh_database'));
    assert.deepEqual(errors, ['synthetic import failure']);
    act(() => renderer.unmount());
  });
}

test('an already initialized error during import is treated as success', async () => {
  const commands = [];
  const errors = [];
  let databaseExists = null;
  const invoke = async command => {
    commands.push(command);
    if (command === 'check_first_launch') return true;
    if (command === 'check_homebrew_database') return null;
    if (command === 'check_default_legacy_database') return '/synthetic/meeting_minutes.db';
    if (command === 'import_and_initialize_database') throw 'The database is already initialized.';
    return null;
  };
  const dependencies = {
    react: React,
    sonner: { toast: { error: (title, options) => errors.push(options.description) } },
    '@tauri-apps/api/core': { invoke },
    '@tauri-apps/api/event': { listen: async () => () => {} },
    '@/lib/onboarding-summary-model': { resolveOnboardingSummaryModelStatus: () => ({}) },
  };
  const module = { exports: {} };
  vm.runInNewContext(code, {
    module,
    exports: module.exports,
    require: name => {
      assert.ok(name in dependencies, `Unexpected import: ${name}`);
      return dependencies[name];
    },
    console: { log() {}, warn() {}, error() {} },
    navigator: { platform: 'MacIntel' },
    setTimeout,
    clearTimeout,
  });

  function Probe() {
    databaseExists = module.exports.useOnboarding().databaseExists;
    return null;
  }

  let renderer;
  await act(async () => {
    renderer = create(React.createElement(module.exports.OnboardingProvider, null, React.createElement(Probe)));
  });
  assert.equal(commands.filter(name => name === 'import_and_initialize_database').length, 1);
  assert.ok(!commands.includes('initialize_fresh_database'));
  assert.deepEqual(errors, []);
  assert.equal(databaseExists, true);
  act(() => renderer.unmount());
});
