import React from 'react';
import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const dialogs = { ...await import('@tauri-apps/plugin-dialog') };
const notices = { ...await import('sonner') };
const cards = { ...await import('../../src/components/TranscriptionModelCard') };

let response: (command: string) => unknown | Promise<unknown>;
const invoke = mock((command: string) => Promise.resolve().then(() => response(command)));
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async () => () => {} }));
mock.module('@tauri-apps/plugin-dialog', () => ({ ...dialogs, confirm: async () => true }));
const toast = { success: mock(() => {}), error: mock(() => {}) };
mock.module('sonner', () => ({ ...notices, toast }));
let card: any;
mock.module('../../src/components/TranscriptionModelCard', () => ({
  ...cards,
  TranscriptionModelCard: (props: any) => { card = props; return <div />; },
}));

const { CohereModelManager } = await import('../../src/components/CohereModelManager');

let renderer: ReactTestRenderer | undefined;
const selected = mock(() => {});
const model = {
  name: 'cohere-transcribe-2-nano-q8_0',
  display_name: 'Cohere Transcribe 2 Nano · Q8_0',
  size_mb: 524,
  memory: '~1 GB memory · Fast (450M)',
  supported: true,
  status: 'Available',
};

beforeEach(() => {
  card = undefined;
  selected.mockClear();
  invoke.mockClear();
  toast.error.mockClear();
  response = command => command === 'cohere_get_available_models' ? [model] : undefined;
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('@tauri-apps/plugin-dialog', () => dialogs);
  mock.module('sonner', () => notices);
  mock.module('../../src/components/TranscriptionModelCard', () => cards);
});

async function show(selectedModel?: string) {
  await act(async () => {
    renderer = create(<CohereModelManager autoSave selectedModel={selectedModel} onModelSelect={selected} />);
  });
}
const deleted = () => invoke.mock.calls.some(([command, args]: any[]) => command === 'cohere_delete_model' && args?.model === model.name);

test('saves the model before reporting a selection, and keeps settings open if save fails', async () => {
  response = command => { if (command === 'api_save_transcript_config') throw new Error('database locked'); return [model]; };
  await show();
  await act(async () => { await card.onSelect(); });
  expect(selected).not.toHaveBeenCalled();
  response = command => command === 'cohere_get_available_models' ? [model] : undefined;
  await act(async () => { await card.onSelect(); });
  expect(selected).toHaveBeenCalledWith(model.name);
});

test('does not offer a download on unsupported platforms', async () => {
  response = () => [{ ...model, supported: false, status: 'Missing' }];
  await show();
  expect(card).toBeUndefined();
  expect(JSON.stringify(renderer!.toJSON())).toContain('not available on this platform');
});

test('shows download errors and returns the card to a retry state', async () => {
  response = command => { if (command === 'cohere_download_model') throw new Error('verification failed'); return [{ ...model, status: 'Missing' }]; };
  await show();
  await act(async () => { await card.onDownload(); });
  expect(card.status.kind).toBe('missing');
  expect(JSON.stringify(renderer!.toJSON())).toContain('verification failed');
});

test('keeps the selected model and deletes it only after another model is selected', async () => {
  await show(model.name);
  await act(async () => { await card.onDelete(); });
  expect(deleted()).toBe(false);
  expect(toast.error).toHaveBeenCalledWith('Select another model before deleting this one');
  await act(async () => renderer!.unmount());
  await show('another-model');
  await act(async () => { await card.onDelete(); });
  expect(deleted()).toBe(true);
});

test('downloads the chosen model', async () => {
  response = command => command === 'cohere_get_available_models' ? [{ ...model, status: 'Missing' }] : undefined;
  await show();
  await act(async () => { await card.onDownload(); });
  expect(invoke.mock.calls.some(([command, args]: any[]) => command === 'cohere_download_model' && args?.model === model.name)).toBe(true);
});
