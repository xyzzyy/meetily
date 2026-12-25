// Run with: node --test frontend/tests/components/model-deletion.test.mjs
// Tauri calls are mocked. No installed models or app data are accessed.
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { createFakeHooks, extractUseStateNames, loadTsModule, nodes, settle } from '../helpers/load-ts-module.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
// Transcription managers keep the selected model: it must be changed before deletion.
const cases = [
  ['BuiltInModelManager', 'BuiltInModelManager', 'summary', 'builtin_ai_delete_model', false],
  ['WhisperModelManager', 'ModelManager', 'small', 'whisper', true],
  ['ParakeetModelManager', 'ParakeetModelManager', 'parakeet-tdt-0.6b-v3-int8', 'parakeet', true],
];

function manager([file, component, name, command], options = {}) {
  const sourcePath = path.join(root, `src/components/${file}.tsx`);
  const stateNames = extractUseStateNames(sourcePath, `${file}.tsx`);
  const model = {
    name, display_name: name, size_mb: 100, context_size: 100,
    status: file === 'BuiltInModelManager' ? { type: 'available' } : 'Available',
  };
  const fakeHooks = createFakeHooks(stateNames, {
    models: [model], loading: false, isLoading: false, initialized: true, hasFetched: true,
  });
  const calls = [];
  const notices = [];
  const selections = [];
  const dialogs = [];
  const jsx = (type, props) => ({ type, props: props || {} });
  const remove = async modelName => {
    calls.push({ command, modelName });
    await options.remove?.();
  };
  const api = { deleteCorruptedModel: remove, getAvailableModels: async () => [] };
  const mockRequire = id => {
    if (id === 'react') return fakeHooks.hooks;
    if (id === 'react/jsx-runtime') return { jsx, jsxs: jsx, Fragment: 'Fragment' };
    if (id === '@tauri-apps/api/core') return { invoke: async (cmd, args) => {
      if (cmd === command) return remove(args.modelName);
      return [];
    } };
    if (id === '@tauri-apps/plugin-dialog') return { confirm: async (...args) => {
      dialogs.push(args);
      return options.confirm ? options.confirm() : true;
    } };
    if (id === 'sonner') return { toast: new Proxy({}, {
      get: (_, kind) => (...args) => notices.push({ kind, args }),
    }) };
    return new Proxy({ WhisperAPI: api, ParakeetAPI: api }, {
      get: (target, key) => target[key] || (() => ''),
    });
  };
  const loaded = loadTsModule(sourcePath, mockRequire, {
    console: { error() {} }, Set, Map, Date,
  });
  const render = () => {
    fakeHooks.reset();
    return loaded[component]({
      selectedModel: options.unselected ? 'another-model' : name,
      onModelSelect: value => selections.push(value),
    });
  };
  const click = () => {
    const control = nodes(render()).find(node => node.props.onDelete
      || node.props.title === `Delete ${name}`);
    assert.ok(control, `${component}: selected model must have a delete control`);
    return control.props.onDelete?.() ?? control.props.onClick?.({ stopPropagation() {} });
  };
  return { click, calls, notices, selections, dialogs };
}

for (const fixture of cases) {
  const protectsSelection = fixture[4];
  // Deleting the selected model clears it only where that is allowed.
  const cleared = protectsSelection ? [] : [''];
  const target = protectsSelection ? { unselected: true } : {};
  test(`${fixture[0]}: cancel keeps the model and selection`, async () => {
    const app = manager(fixture, { ...target, confirm: async () => false });
    app.click(); await settle();
    assert.equal(app.calls.length, 0);
    assert.deepEqual(app.selections, []);
    assert.equal(app.dialogs[0][1].okLabel, 'Delete');
  });
  test(`${fixture[0]}: confirm deletes once and clears only the selected model`, async () => {
    for (const unselected of protectsSelection ? [true] : [false, true]) {
      const app = manager(fixture, { unselected });
      app.click(); await settle();
      assert.deepEqual(app.calls, [{ command: fixture[3], modelName: fixture[2] }]);
      assert.deepEqual(app.selections, unselected ? [] : ['']);
    }
  });
  test(`${fixture[0]}: dialog and delete failures show an error and allow retry`, async () => {
    for (const phase of ['confirm', 'remove']) {
      let fail = true;
      const app = manager(fixture, { ...target, [phase]: async () => {
        if (fail) throw new Error('Test failure');
        return true;
      } });
      app.click(); await settle();
      assert.equal(app.notices.filter(n => n.kind === 'error').length, 1);
      assert.deepEqual(app.selections, []);
      if (phase === 'confirm') assert.equal(app.calls.length, 0);
      fail = false;
      app.click(); await settle();
      assert.equal(app.calls.length, phase === 'confirm' ? 1 : 2);
      assert.deepEqual(app.selections, cleared);
    }
  });
  test(`${fixture[0]}: repeated clicks cannot queue dialogs or deletes`, async () => {
    let confirm, remove;
    const app = manager(fixture, {
      ...target,
      confirm: () => new Promise(resolve => { confirm = resolve; }),
      remove: () => new Promise(resolve => { remove = resolve; }),
    });
    app.click(); app.click();
    assert.equal(app.dialogs.length, 1);
    confirm(true); await settle();
    app.click();
    assert.equal(app.dialogs.length, 1);
    assert.equal(app.calls.length, 1);
    remove(); await settle();
    assert.deepEqual(app.selections, cleared);
  });
}
