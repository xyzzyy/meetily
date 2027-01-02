import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

const source = fs.readFileSync(new URL('../../src/components/ModelSettingsModal.tsx', import.meta.url), 'utf8');
const compiled = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true },
}).outputText;

const commands = { openai: 'get_openai_models', claude: 'get_anthropic_models', groq: 'get_groq_models' };

// Discovery requests stay pending so each test can choose the response order.
async function mount({ provider, keys, staleKey = keys[provider], model = '', storedModelMap = null, openRouterModels = [] }) {
  const requests = [];
  const passthrough = ({ children }) => children ?? null;
  const module = { exports: {} };
  let renderer;
  let change;
  let setKey;
  let setOpen;
  vm.runInNewContext(compiled, {
    module, exports: module.exports, React, URL, Map, Set, setTimeout, clearTimeout,
    console: { log() {}, error() {} },
    localStorage: {
      getItem: key => (key === 'providerModelMap' && storedModelMap ? JSON.stringify(storedModelMap) : null),
      setItem() {},
    },
    require: name => {
      if (name === 'react') return React;
      if (name === '@tauri-apps/api/core') return { invoke: (command, args) => {
        if (command === 'get_openrouter_models') return Promise.resolve(openRouterModels.map(id => ({ id })));
        if (!Object.values(commands).includes(command)) return Promise.resolve(undefined);
        return new Promise((resolve, reject) => requests.push({
          command,
          apiKey: args.apiKey,
          reply: (ids, { isFallback = false } = {}) => act(async () => resolve({
            models: ids.map(id => ({ id })),
            is_fallback: isFallback,
          })),
          fail: error => act(async () => reject(error)),
        }));
      } };
      if (name === './Sidebar/SidebarProvider') return { useSidebar: () => ({ serverAddress: '' }) };
      if (name === '@/contexts/ConfigContext') return { useConfig: () => context };
      if (name === '@/contexts/OllamaDownloadContext') return { useOllamaDownload: () => ({
        isDownloading: () => false, getProgress: () => 0, downloadingModels: new Set(),
      }) };
      if (name === '@/lib/utils') return {
        cn: (...values) => values.filter(Boolean).join(' '), isOllamaNotInstalledError: () => false,
      };
      if (name === 'sonner') return { toast: { error() {} } };
      if (name === '@tauri-apps/plugin-dialog') return { confirm: async () => true };
      if (name === 'lucide-react') return new Proxy({}, { get: () => () => null });
      if (name === '@/components/ui/button') return { Button: props => React.createElement('button', props) };
      if (name === '@/components/ui/input') return { Input: props => React.createElement('input', props) };
      return new Proxy({}, { get: () => passthrough });
    },
  });
  let context;
  const saved = [];
  function View() {
    const [modelConfig, setModelConfig] = React.useState({ provider, model, whisperModel: 'small', apiKey: staleKey });
    const [providerApiKeys, setKeys] = React.useState(keys);
    // The config context stays mounted when the settings dialog closes.
    const [removedKeyProviders, setRemovedKeyProviders] = React.useState(() => new Set());
    const [open, setDialogOpen] = React.useState(true);
    setOpen = setDialogOpen;
    change = next => setModelConfig(previous => ({ ...previous, provider: next }));
    setKey = (name, value) => setKeys(previous => ({ ...previous, [name]: value }));
    context = { modelConfig, setModelConfig, providerApiKeys, isModelSettingsBusy: false,
      removedKeyProviders, setRemovedKeyProviders,
      updateProviderApiKey: (name, value) => setKeys(previous => ({ ...previous, [name]: value })),
      getProviderApiKeyChange: () => ({ version: 0, value: null }),
      runModelSettingsOperation: async operation => { await operation(); return true; } };
    return open && React.createElement(module.exports.ModelSettingsModal, {
      modelConfig, setModelConfig, onSave: config => saved.push(config), skipInitialFetch: true,
    });
  }
  await act(async () => { renderer = create(React.createElement(View)); });
  const keyInput = () => renderer.root.findAllByType('input')
    .find(node => node.props.placeholder === 'Enter your API key');
  return {
    requests,
    saved,
    saveButton: () => renderer.root.findAll(node => node.props.children === 'Save' && node.props.onClick)[0],
    removeButton: () => renderer.root.findAll(node => node.props.children === 'Remove saved API key' && node.props.onClick)[0],
    selected: () => renderer.root.findByProps({ role: 'combobox' }).findByType('span').props.children,
    choose: id => act(async () => renderer.root
      .find(node => typeof node.props.onSelect === 'function' && node.props.value === id).props.onSelect(id)),
    models: () => renderer.root.findAll(node => typeof node.props.onSelect === 'function').map(node => node.props.value),
    checked: () => renderer.root.findAll(node => typeof node.props.onSelect === 'function')
      .filter(node => node.findAll(child => typeof child.props.className === 'string' && child.props.className.includes('opacity-100')).length > 0)
      .map(node => node.props.value),
    change: next => act(async () => change(next)),
    setKey: (name, value) => act(async () => setKey(name, value)),
    keyInput,
    reopen: async () => {
      await act(async () => setOpen(false));
      await act(async () => setOpen(true));
    },
    type: value => act(async () => keyInput().props.onChange({ target: { value } })),
    unmount: () => act(async () => renderer.unmount()),
  };
}

const keys = { openai: 'openai-test-key', claude: 'claude-test-key', groq: 'groq-test-key' };
const fallbackModels = {
  openai: 'gpt-4o',
  claude: 'claude-sonnet-4-5-20250929',
  groq: 'llama-3.3-70b-versatile',
};
// Saved models that are valid on the provider but absent from the Rust fallback lists.
const unlistedSavedModels = {
  openai: 'gpt-4o-mini',
  claude: 'claude-3-5-sonnet-latest',
  groq: 'llama-3.1-70b-versatile',
};
const nativeFallbackLists = {
  openai: ['gpt-5', 'gpt-4o', 'gpt-4o-mini-2024-07-18'],
  claude: ['claude-sonnet-4-5-20250929', 'claude-haiku-4-5-20251001'],
  groq: ['llama-3.3-70b-versatile'],
};

test('a provider change never sends the previous key to the new provider', async t => {
  const app = await mount({ provider: 'openai', keys });
  t.after(app.unmount);
  for (const provider of ['claude', 'groq', 'openai']) await app.change(provider);
  for (const { command, apiKey } of app.requests) {
    const provider = Object.keys(commands).find(name => commands[name] === command);
    assert.equal(apiKey, keys[provider], `${command} got the key of another provider`);
  }
  assert.equal(app.requests.length, 4);
});

test('a provider without a saved key gets no key from the previous provider', async t => {
  // A reopened view can still hold the key of the previous provider in the model settings.
  const app = await mount({ provider: 'claude', keys: { ...keys, claude: null }, staleKey: keys.openai });
  t.after(app.unmount);
  assert.deepEqual(app.requests, []);
  await app.change('openai');
  await app.change('claude');
  assert.deepEqual(app.requests.map(request => request.command), ['get_openai_models']);
});

test('a saved key opens locked when the model settings hold no key', async t => {
  const app = await mount({ provider: 'openai', keys, staleKey: null });
  t.after(app.unmount);
  assert.equal(app.keyInput().props.value, keys.openai);
  assert.equal(app.keyInput().props.disabled, true);
});

test('a return to a provider does not send the unsaved key', async t => {
  const app = await mount({ provider: 'openai', keys });
  t.after(app.unmount);
  await app.type('unsaved-test-key');
  await app.change('custom-openai');
  const sent = app.requests.length;
  await app.change('openai');
  assert.deepEqual(app.requests.slice(sent).map(request => request.apiKey), [keys.openai]);
});

for (const provider of Object.keys(commands)) {
  const id = name => `${provider}-${name}`;

  test(`${provider}: a late response does not replace the current account's models`, async t => {
    const app = await mount({ provider, keys });
    t.after(app.unmount);
    await app.type('second-test-key');
    const [first, second] = app.requests;
    await second.reply([id('second')]);
    await first.reply([id('first')]);
    assert.deepEqual(app.models(), [id('second')]);
  });

  test(`${provider}: a changed or cleared key removes the previous account's models`, async t => {
    const app = await mount({ provider, keys });
    t.after(app.unmount);
    await app.requests[0].reply([id('private')]);
    assert.deepEqual(app.models(), [id('private')]);
    await app.type('second-test-key');
    assert.ok(!app.models().includes(id('private')));
    await app.type(keys[provider]);
    await app.requests.at(-1).reply([id('private')]);
    await app.type('');
    assert.ok(!app.models().includes(id('private')));
    await app.setKey(provider, null);
    assert.ok(!app.models().includes(id('private')));
  });
}

for (const provider of Object.keys(commands)) {
  test(`${provider}: Save refuses the previous account's model after a key change`, async t => {
    const app = await mount({ provider, keys, model: 'old-account-model' });
    t.after(app.unmount);
    await app.requests[0].reply(['old-account-model']);
    assert.equal(app.saveButton().props.disabled, false);

    await app.type('second-test-key');
    const assertRefused = async () => {
      assert.equal(app.selected(), 'Select model...');
      assert.equal(app.saveButton().props.disabled, true);
      await act(async () => app.saveButton().props.onClick());
      assert.deepEqual(app.saved, []);
    };
    await assertRefused(); // The list for the new key is not here yet.
    await app.requests.at(-1).reply(['new-account-model']);
    await assertRefused();

    await app.choose('new-account-model');
    assert.equal(app.saveButton().props.disabled, false);
    await act(async () => app.saveButton().props.onClick());
    assert.deepEqual(app.saved.map(config => [config.apiKey, config.model]), [['second-test-key', 'new-account-model']]);
  });

  test(`${provider}: restoring the saved key validates the selection against its returned list`, async t => {
    const app = await mount({ provider, keys, model: 'account-a-model' });
    t.after(app.unmount);
    await app.requests[0].reply(['account-a-model']);
    assert.equal(app.saveButton().props.disabled, false);

    await app.type('second-test-key');
    await app.requests.at(-1).reply(['account-b-model']);
    await app.choose('account-b-model');
    assert.equal(app.selected(), 'account-b-model');
    assert.equal(app.saveButton().props.disabled, false);

    await app.type(keys[provider]);
    const assertRefused = async () => {
      assert.equal(app.selected(), 'Select model...');
      assert.equal(app.saveButton().props.disabled, true);
      await act(async () => app.saveButton().props.onClick());
      assert.deepEqual(app.saved, []);
    };
    await assertRefused(); // Discovery for the restored key is still pending.
    await app.requests.at(-1).reply(['account-a-model']);
    await assertRefused();

    await app.choose('account-a-model');
    assert.equal(app.selected(), 'account-a-model');
    assert.equal(app.saveButton().props.disabled, false);
    await act(async () => app.saveButton().props.onClick());
    assert.deepEqual(app.saved.map(config => [config.apiKey, config.model]), [[keys[provider], 'account-a-model']]);
  });

  test(`${provider}: Save blocks a fallback model while discovery for a new key is pending`, async t => {
    const fallbackModel = fallbackModels[provider];
    const app = await mount({ provider, keys, model: fallbackModel });
    t.after(app.unmount);
    assert.equal(app.saveButton().props.disabled, true);
    await act(async () => app.saveButton().props.onClick());
    assert.deepEqual(app.saved, []);

    await app.requests[0].reply([fallbackModel]);
    assert.equal(app.saveButton().props.disabled, false);

    await app.type('second-test-key');
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);
    await act(async () => app.saveButton().props.onClick());
    assert.deepEqual(app.saved, []);

    await app.requests.at(-1).reply(['new-account-model']);
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);
    await act(async () => app.saveButton().props.onClick());
    assert.deepEqual(app.saved, []);

    await app.type('third-test-key');
    assert.equal(app.saveButton().props.disabled, true);
    await app.requests.at(-1).reply([fallbackModel]);
    assert.equal(app.selected(), fallbackModel);
    assert.equal(app.saveButton().props.disabled, false);
    await act(async () => app.saveButton().props.onClick());
    assert.deepEqual(app.saved.map(config => [config.apiKey, config.model]), [['third-test-key', fallbackModel]]);
  });

  test(`${provider}: Save allows a model after discovery finishes without a list`, async t => {
    const fallbackModel = fallbackModels[provider];
    const app = await mount({ provider, keys, model: fallbackModel });
    t.after(app.unmount);
    await app.requests[0].reply([fallbackModel]);

    await app.type('offline-test-key');
    assert.equal(app.saveButton().props.disabled, true);
    await app.requests.at(-1).fail(new Error('offline'));
    assert.equal(app.selected(), fallbackModel);
    assert.equal(app.saveButton().props.disabled, false);
    await act(async () => app.saveButton().props.onClick());

    await app.type('empty-list-test-key');
    assert.equal(app.saveButton().props.disabled, true);
    await app.requests.at(-1).reply([]);
    assert.equal(app.selected(), fallbackModel);
    assert.equal(app.saveButton().props.disabled, false);
    await act(async () => app.saveButton().props.onClick());

    assert.deepEqual(app.saved.map(config => [config.apiKey, config.model]), [
      ['offline-test-key', fallbackModel],
      ['empty-list-test-key', fallbackModel],
    ]);
  });

  test(`${provider}: offline native fallback response keeps a valid saved model selectable and saveable`, async t => {
    const savedModel = unlistedSavedModels[provider];
    const nativeFallback = nativeFallbackLists[provider];
    assert.ok(!nativeFallback.includes(savedModel));
    const app = await mount({
      provider,
      keys,
      model: savedModel,
      storedModelMap: { [provider]: nativeFallback[0] },
    });
    t.after(app.unmount);

    // Discovery is still pending: block Save and hide unverified selection.
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);

    // Native command resolves with a non-empty fallback list after a network error.
    await app.requests[0].reply(nativeFallback, { isFallback: true });
    assert.equal(app.selected(), savedModel);
    assert.deepEqual(app.models(), nativeFallback);
    assert.equal(app.saveButton().props.disabled, false);
    await act(async () => app.saveButton().props.onClick());

    // Changing keys offline also allows Save once the fallback response arrives.
    await app.type('offline-second-key');
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);
    await app.requests.at(-1).reply(nativeFallback, { isFallback: true });
    assert.equal(app.selected(), savedModel);
    assert.equal(app.saveButton().props.disabled, false);
    await act(async () => app.saveButton().props.onClick());

    assert.deepEqual(app.saved.map(config => [config.apiKey, config.model]), [
      [keys[provider], savedModel],
      ['offline-second-key', savedModel],
    ]);
  });

  test(`${provider}: removing the saved key clears the previous account's selected model`, async t => {
    const app = await mount({ provider, keys, model: 'account-a-model' });
    t.after(app.unmount);
    await app.requests[0].reply(['account-a-model']);
    assert.equal(app.selected(), 'account-a-model');
    assert.equal(app.saveButton().props.disabled, false);

    await act(async () => app.removeButton().props.onClick());
    assert.equal(app.selected(), 'Select model...');
    assert.ok(!app.models().includes('account-a-model'));
    assert.equal(app.saveButton().props.disabled, true);
  });

  test(`${provider}: removing the saved key clears the selected model check mark`, async t => {
    const fallbackModel = fallbackModels[provider];
    const app = await mount({ provider, keys, model: fallbackModel });
    t.after(app.unmount);
    await app.requests[0].reply([fallbackModel]);
    assert.equal(app.selected(), fallbackModel);
    assert.deepEqual(app.checked(), [fallbackModel]);

    await act(async () => app.removeButton().props.onClick());
    assert.equal(app.selected(), 'Select model...');
    assert.ok(app.models().includes(fallbackModel));
    assert.deepEqual(app.checked(), []);
    assert.equal(app.saveButton().props.disabled, true);
  });

  test(`${provider}: rapid key changes ignore stale replies and stay pending until the latest key finishes`, async t => {
    const app = await mount({ provider, keys, model: 'account-a-model' });
    t.after(app.unmount);
    await app.requests[0].reply(['account-a-model']);
    assert.equal(app.saveButton().props.disabled, false);

    // Change to key B, then restore key A before key B finishes.
    await app.type('second-test-key');
    const requestB = app.requests.at(-1);
    await app.type(keys[provider]);
    const requestA2 = app.requests.at(-1);

    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);

    // A late response for key B must not clear the pending state or overwrite models.
    await requestB.reply(['account-b-model']);
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);

    await requestA2.reply(['account-a-model']);
    assert.equal(app.selected(), 'account-a-model');
    assert.equal(app.saveButton().props.disabled, false);
  });
}

for (const [provider, model] of [
  ['openrouter', 'test-org/openrouter-model'],
  ['openai', fallbackModels.openai],
  ['claude', fallbackModels.claude],
  ['groq', fallbackModels.groq],
]) {
  test(`${provider}: picking a model before entering an API key shows it with a check mark while Save stays disabled`, async t => {
    const app = await mount({
      provider,
      keys: { ...keys, [provider]: null },
      openRouterModels: provider === 'openrouter' ? [model] : [],
    });
    t.after(app.unmount);

    assert.equal(app.selected(), 'Select model...');
    assert.deepEqual(app.checked(), []);
    assert.equal(app.saveButton().props.disabled, true);

    await app.choose(model);
    assert.equal(app.selected(), model);
    assert.deepEqual(app.checked(), [model]);
    assert.equal(app.saveButton().props.disabled, true);
  });
}

for (const [provider, model] of [
  ['openrouter', 'test-org/openrouter-model'],
  ['openai', fallbackModels.openai],
  ['claude', fallbackModels.claude],
  ['groq', fallbackModels.groq],
]) {
  test(`${provider}: a removed key's model stays hidden after the settings reopen`, async t => {
    const app = await mount({
      provider,
      keys: { ...keys, [provider]: 'saved-test-key' },
      model,
      openRouterModels: provider === 'openrouter' ? [model] : [],
    });
    t.after(app.unmount);
    await app.requests[0]?.reply([model]);
    assert.deepEqual(app.checked(), [model]);

    await act(async () => app.removeButton().props.onClick());
    await app.reopen();
    assert.equal(app.selected(), 'Select model...');
    assert.deepEqual(app.checked(), []);
    assert.equal(app.saveButton().props.disabled, true);

    await app.choose(model);
    await app.reopen();
    assert.equal(app.selected(), model);
    assert.deepEqual(app.checked(), [model]);
    assert.equal(app.saveButton().props.disabled, true);
  });
}

test('openrouter: removing the saved key hides the previous model until a model is picked again', async t => {
  const previousModel = 'test-org/old-model';
  const nextModel = 'test-org/new-model';
  const app = await mount({
    provider: 'openrouter',
    keys: { ...keys, openrouter: 'openrouter-test-key' },
    model: previousModel,
    openRouterModels: [previousModel, nextModel],
  });
  t.after(app.unmount);

  assert.equal(app.selected(), previousModel);
  assert.deepEqual(app.checked(), [previousModel]);
  assert.equal(app.saveButton().props.disabled, false);

  await act(async () => app.removeButton().props.onClick());
  assert.equal(app.selected(), 'Select model...');
  assert.deepEqual(app.checked(), []);
  assert.equal(app.saveButton().props.disabled, true);

  await app.choose(nextModel);
  assert.equal(app.selected(), nextModel);
  assert.deepEqual(app.checked(), [nextModel]);
  assert.equal(app.saveButton().props.disabled, true);
});

for (const provider of Object.keys(commands)) {
  test(`${provider}: entering a replacement key after removal does not restore the old model on fallback`, async t => {
    const oldModel = provider === 'openai' ? 'ft:gpt-4o:old-account' : 'old-account-private-model';
    const nativeFallback = nativeFallbackLists[provider];
    const app = await mount({ provider, keys, model: oldModel });
    t.after(app.unmount);
    await app.requests[0].reply([oldModel]);
    assert.equal(app.selected(), oldModel);
    assert.equal(app.saveButton().props.disabled, false);

    await act(async () => app.removeButton().props.onClick());
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);

    await app.type('replacement-test-key');
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);

    await app.requests.at(-1).reply(nativeFallback, { isFallback: true });
    assert.equal(app.selected(), 'Select model...');
    assert.equal(app.saveButton().props.disabled, true);
    await act(async () => app.saveButton().props.onClick());
    assert.deepEqual(app.saved, []);

    await app.type('matching-account-key');
    await app.requests.at(-1).reply([oldModel]);
    assert.equal(app.selected(), oldModel);
    assert.equal(app.saveButton().props.disabled, false);
  });
}

test('openrouter: entering a replacement key after removal keeps the saved model saveable when the public list is unavailable', async t => {
  const savedModel = 'test-org/openrouter-model';
  const app = await mount({
    provider: 'openrouter',
    keys: { ...keys, openrouter: 'openrouter-test-key' },
    model: savedModel,
    openRouterModels: [],
  });
  t.after(app.unmount);

  assert.equal(app.selected(), savedModel);
  assert.equal(app.saveButton().props.disabled, false);

  await act(async () => app.removeButton().props.onClick());
  assert.equal(app.selected(), 'Select model...');
  assert.equal(app.saveButton().props.disabled, true);

  await app.type('replacement-test-key');
  assert.equal(app.selected(), savedModel);
  assert.equal(app.saveButton().props.disabled, false);
  await act(async () => app.saveButton().props.onClick());
  assert.deepEqual(app.saved.map(config => [config.apiKey, config.model]), [
    ['replacement-test-key', savedModel],
  ]);
});
