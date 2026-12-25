import assert from 'node:assert/strict';
import test from 'node:test';
import { act } from 'react-test-renderer';
import { mountModelSettings } from '../helpers/model-settings-harness.mjs';

async function mount(config, { runEffects = false } = {}) {
  const provider = config.provider ?? 'builtin-ai';
  return mountModelSettings({
    provider,
    config: { model: '', ...config },
    existingKey: config.apiKey ?? null,
    runEffects,
    useDomPrimitives: true,
    invokeHandler: async command => {
      if (command === 'get_openrouter_models') return [{ id: 'test/model', name: 'Test model' }];
      if (command === 'get_groq_models') return [];
      if (command === 'api_get_auto_generate_setting') return true;
      return undefined;
    },
  });
}

for (const provider of ['openrouter', 'groq']) {
  test(`OpenRouter models load when ${provider === 'openrouter' ? 'settings open' : 'the provider changes'}`, async t => {
    const app = await mount({ provider, apiKey: 'test-key' }, { runEffects: true });
    t.after(app.unmount);
    const requests = () => app.calls.filter(call => call.command === 'get_openrouter_models');
    assert.equal(requests().length, provider === 'openrouter' ? 1 : 0);
    await app.update({ provider: 'openrouter' });
    assert.equal(requests().length, 1);
    assert.equal(app.root.findAll(node =>
      node.props.value === 'test/model' && typeof node.props.onSelect === 'function'
    ).length, 1, 'the fetched model is available for selection');
    await app.update({ provider: 'groq' });
    await app.update({ provider: 'openrouter' });
    assert.equal(requests().length, 1, 'the loaded list is reused');
  });
}

for (const provider of ['builtin-ai', 'ollama', 'openai', 'claude', 'groq', 'openrouter']) {
  test(`${provider}: an empty or blank model cannot be saved`, async () => {
    for (const model of ['', ' \t ']) {
      const app = await mount({ provider, model, apiKey: 'test-key' });
      assert.equal(app.save().props.disabled, true);
      // Calling the handler directly must also leave all saved settings untouched.
      await act(async () => app.save().props.onClick());
      assert.deepEqual(app.saves, []);
      assert.deepEqual(app.changes, []);
      assert.deepEqual(app.writes, []);
      assert.deepEqual(app.calls, []);
      await app.unmount();
    }
  });
}

test('a selected built-in model enables Save and persists the trimmed name', async () => {
  const app = await mount({ model: ' gemma3:1b ' });
  assert.equal(app.save().props.disabled, false);
  await act(async () => app.save().props.onClick());
  assert.equal(app.saves.length, 1);
  assert.equal(app.saves[0].model, 'gemma3:1b');
  assert.deepEqual(JSON.parse(app.writes[0].value), { 'builtin-ai': 'gemma3:1b' });
  await app.unmount();
});

test('custom OpenAI validates the model input, including edits after opening', async () => {
  const app = await mount({
    provider: 'custom-openai', model: '', customOpenAIModel: 'local-model',
    customOpenAIEndpoint: 'http://localhost:8080/v1',
  });
  assert.equal(app.save().props.disabled, false, 'the custom model input is the effective model');
  const input = app.root.findAllByType('input').find(node => node.props.id === 'custom-model');
  assert.ok(input);
  await act(async () => input.props.onChange({ target: { value: '  ' } }));
  assert.equal(app.save().props.disabled, true);
  await act(async () => app.save().props.onClick());
  assert.deepEqual(app.calls, []);
  assert.deepEqual(app.saves, []);
  await act(async () => input.props.onChange({ target: { value: ' local-model ' } }));
  assert.equal(app.save().props.disabled, false);
  await act(async () => app.save().props.onClick());
  assert.equal(app.calls[0].command, 'api_save_custom_openai_config');
  assert.equal(app.calls[0].args.model, 'local-model');
  assert.equal(app.saves[0].model, 'local-model');
  await app.unmount();
});

test('a model name does not bypass the existing API key check', async () => {
  const app = await mount({ provider: 'openai', model: 'gpt-4o', apiKey: ' ' });
  assert.equal(app.save().props.disabled, true);
  await act(async () => app.save().props.onClick());
  assert.deepEqual(app.saves, []);
  await app.unmount();
});

test('switching cloud providers never carries over another provider API key', async t => {
  const app = await mountModelSettings({
    provider: 'openai',
    config: { model: 'gpt-4o', apiKey: 'openai-secret-key' },
    providerApiKeys: { openai: 'openai-secret-key', claude: null, groq: null, openrouter: null },
    runEffects: true,
    useDomPrimitives: true,
  });
  t.after(app.unmount);

  assert.equal(app.keyInput().props.value, 'openai-secret-key');
  assert.equal(app.save().props.disabled, false);

  await act(async () => app.keyInput().props.onChange({ target: { value: 'openai-unsaved-draft' } }));
  await app.update({ provider: 'claude', model: 'claude-sonnet-4-5-20250929' });

  assert.equal(app.keyInput().props.value, '');
  assert.equal(app.save().props.disabled, true);
  await act(async () => app.save().props.onClick());
  assert.deepEqual(app.saves, []);
});
