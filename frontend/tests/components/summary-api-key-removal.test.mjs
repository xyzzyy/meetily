import assert from 'node:assert/strict';
import test from 'node:test';
import { act } from 'react-test-renderer';
import { deferred, mountModelSettings } from '../helpers/model-settings-harness.mjs';

const deleteCalls = view => view.calls.filter(call => call.command === 'api_delete_api_key');

for (const provider of ['openai', 'claude', 'groq', 'openrouter']) {
  test(`removes the saved ${provider} summary key and clears the active settings`, async () => {
    let confirmation;
    const view = await mountModelSettings({ provider, confirm: async (...args) => { confirmation = args; return true; } });
    try {
      assert.ok(view.button('Remove saved API key'));
      await act(async () => view.button('Remove saved API key').props.onClick());
      const calls = deleteCalls(view);
      assert.equal(calls.length, 1);
      assert.equal(calls[0].args.provider, provider);
      assert.match(confirmation[0], /Transcription keys are separate/);
      assert.equal(view.context.providerApiKeys[provider], null);
      assert.equal(view.context.modelConfig.apiKey, null);
      assert.equal(view.parent.apiKey, null);
      assert.equal(view.keyInput().props.value, '');
      assert.equal(view.button('Remove saved API key'), undefined);
      assert.equal(view.button('Save').props.disabled, true);
      assert.equal(view.notices.at(-1).kind, 'success');
      assert.equal(view.saves.length, 0, 'removing the key does not save unrelated edits');
    } finally { await view.unmount(); }
  });
}

test('cancelling confirmation keeps the saved and edited key', async () => {
  const view = await mountModelSettings({ confirm: async () => false });
  try {
    await act(async () => view.keyInput().props.onChange({ target: { value: 'unsaved-test-key' } }));
    await act(async () => view.button('Remove saved API key').props.onClick());
    assert.equal(deleteCalls(view).length, 0);
    assert.equal(view.context.providerApiKeys.openai, 'openai-test-key');
    assert.equal(view.keyInput().props.value, 'unsaved-test-key');
    assert.ok(view.button('Remove saved API key'));
  } finally { await view.unmount(); }
});

test('a deletion failure retains the saved key and allows a retry', async () => {
  let attempt = 0;
  const view = await mountModelSettings({ remove: async () => { if (++attempt === 1) throw new Error('storage unavailable'); } });
  try {
    await act(async () => view.button('Remove saved API key').props.onClick());
    assert.equal(view.context.providerApiKeys.openai, 'openai-test-key');
    assert.equal(view.context.modelConfig.apiKey, 'openai-test-key');
    assert.equal(view.keyInput().props.value, 'openai-test-key');
    assert.equal(view.notices.at(-1).kind, 'error');
    await act(async () => view.button('Remove saved API key').props.onClick());
    assert.equal(attempt, 2);
    assert.equal(view.context.providerApiKeys.openai, null);
  } finally { await view.unmount(); }
});

test('a replacement key can be saved after removal', async () => {
  const view = await mountModelSettings();
  try {
    await act(async () => view.button('Remove saved API key').props.onClick());
    assert.equal(view.keyInput().props.disabled, false);
    await act(async () => view.keyInput().props.onChange({ target: { value: 'replacement-test-key' } }));
    assert.equal(view.button('Save').props.disabled, false);
    await act(async () => view.button('Save').props.onClick());
    assert.equal(view.saves[0].apiKey, 'replacement-test-key');
    assert.equal(view.context.providerApiKeys.openai, 'replacement-test-key');
  } finally { await view.unmount(); }
});

test('an unsaved key does not show an action to remove a saved key', async () => {
  const view = await mountModelSettings({ existingKey: null });
  try {
    assert.equal(view.button('Remove saved API key'), undefined);
    await act(async () => view.keyInput().props.onChange({ target: { value: 'unsaved-test-key' } }));
    assert.equal(view.button('Remove saved API key'), undefined);
    assert.equal(view.button('Save').props.disabled, false);
  } finally { await view.unmount(); }
});

test('removal cannot overtake a pending save of the old key', async () => {
  const pendingSave = deferred();
  const view = await mountModelSettings({ save: () => pendingSave.promise });
  try {
    const remove = view.button('Remove saved API key').props.onClick;
    let saving;
    await act(async () => { saving = view.button('Save').props.onClick(); });
    assert.equal(view.button('Saving...').props.disabled, true);
    assert.equal(view.button('Remove saved API key').props.disabled, true);
    await act(async () => { await remove(); });
    assert.equal(deleteCalls(view).length, 0);
    await act(async () => { pendingSave.resolve(); await saving; });
    assert.equal(view.button('Remove saved API key').props.disabled, false);
    await act(async () => view.button('Remove saved API key').props.onClick());
    assert.equal(deleteCalls(view).length, 1);
    assert.equal(view.context.providerApiKeys.openai, null);
  } finally { await view.unmount(); }
});

test('a save stays protected when its settings view unmounts', async () => {
  const pendingSave = deferred();
  const view = await mountModelSettings({ save: () => pendingSave.promise, copies: 2 });
  const findButton = (container, label) => container.find(node => node.type === 'Button' && node.props.children === label);
  try {
    const first = view.root.findByType('test-primary');
    const second = view.root.findByType('test-secondary');
    const remove = findButton(second, 'Remove saved API key').props.onClick;
    let saving;
    await act(async () => { saving = findButton(first, 'Save').props.onClick(); });
    assert.equal(findButton(second, 'Remove saved API key').props.disabled, true);
    await act(async () => view.setShowPrimary(false));
    await act(async () => { await remove(); });
    assert.equal(deleteCalls(view).length, 0);
    await act(async () => { pendingSave.resolve(); await saving; });
    assert.equal(findButton(second, 'Remove saved API key').props.disabled, false);
    await act(async () => findButton(second, 'Remove saved API key').props.onClick());
    assert.equal(deleteCalls(view).length, 1);
    assert.equal(view.context.providerApiKeys.openai, null);
  } finally { await view.unmount(); }
});

test('a pending deletion prevents duplicate actions and does not clear a newly selected provider', async () => {
  const removal = deferred();
  const view = await mountModelSettings({ remove: () => removal.promise });
  try {
    let operation;
    const start = view.button('Remove saved API key').props.onClick;
    await act(async () => { operation = start(); await start(); });
    assert.equal(deleteCalls(view).length, 1);
    assert.equal(view.button('Removing key...').props.disabled, true);
    assert.equal(view.button('Save').props.disabled, true);
    const providerSelect = view.root.find(node => node.type === 'Select' && node.props.value === 'openai');
    assert.equal(providerSelect.props.disabled, true);
    assert.equal(view.keyInput().props.disabled, true);
    await act(async () => {
      view.context.updateProviderApiKey('claude', 'claude-test-key');
      view.context.setModelConfig(previous => ({ ...previous, provider: 'claude', apiKey: 'claude-test-key' }));
    });
    await act(async () => { removal.resolve(); await operation; });
    assert.equal(deleteCalls(view)[0].args.provider, 'openai');
    assert.equal(view.context.providerApiKeys.openai, null);
    assert.equal(view.context.providerApiKeys.claude, 'claude-test-key');
    assert.equal(view.context.modelConfig.provider, 'claude');
    assert.equal(view.context.modelConfig.apiKey, 'claude-test-key');
    assert.equal(view.keyInput().props.value, 'claude-test-key');
  } finally { await view.unmount(); }
});
