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
mock.module('../../src/components/TranscriptionModelCard', () => ({ ...cards, TranscriptionModelCard: (props: any) => { card = props; return <div />; } }));
const { NemotronModelManager } = await import('../../src/components/NemotronModelManager');
const { CohereModelManager } = await import('../../src/components/CohereModelManager');

const managers = [
  {
    label: 'Nemotron',
    Manager: NemotronModelManager,
    prefix: 'nemotron',
    unsupportedText: 'requires macOS on Apple silicon',
    model: {
      name: 'nemotron-3.5-transcribe-q2_0_m',
      display_name: 'Nemotron 3.5 Transcribe · Q2_0_M',
      size_mb: 15242,
      memory: '24 GB memory or more',
      supported: true,
      status: 'Available',
    },
  },
  {
    label: 'Cohere',
    Manager: CohereModelManager,
    prefix: 'cohere',
    unsupportedText: 'not available on this platform',
    model: {
      name: 'cohere-transcribe-2-nano-q8_0',
      display_name: 'Cohere Transcribe 2 Nano · Q8_0',
      size_mb: 524,
      memory: '~1 GB memory · Fast (450M)',
      supported: true,
      status: 'Available',
    },
  },
];

let renderer: ReactTestRenderer | undefined;
const selected = mock(() => {});
beforeEach(() => { card = undefined; selected.mockClear(); invoke.mockClear(); toast.error.mockClear(); });
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('@tauri-apps/plugin-dialog', () => dialogs);
  mock.module('sonner', () => notices);
  mock.module('../../src/components/TranscriptionModelCard', () => cards);
});

for (const { label, Manager, prefix, unsupportedText, model } of managers) {
  const listCommand = `${prefix}_get_available_models`;
  const downloadCommand = `${prefix}_download_model`;
  const deleteCommand = `${prefix}_delete_model`;
  const deleted = () => invoke.mock.calls.some(([command, args]: any[]) => command === deleteCommand && args?.model === model.name);
  async function show(selectedModel?: string) {
    await act(async () => { renderer = create(<Manager autoSave selectedModel={selectedModel} onModelSelect={selected} />); });
  }

  test(`${label}: saves the model before reporting a selection, and keeps settings open if save fails`, async () => {
    response = command => { if (command === 'api_save_transcript_config') throw new Error('database locked'); return [model]; };
    await show();
    await act(async () => { await card.onSelect(); });
    expect(selected).not.toHaveBeenCalled();
    response = command => command === listCommand ? [model] : undefined;
    await act(async () => { await card.onSelect(); });
    expect(selected).toHaveBeenCalledWith(model.name);
  });

  test(`${label}: does not offer a download on unsupported platforms`, async () => {
    response = () => [{ ...model, supported: false, status: 'Missing' }];
    await show();
    expect(card).toBeUndefined();
    expect(JSON.stringify(renderer!.toJSON())).toContain(unsupportedText);
  });

  test(`${label}: shows download errors and returns the card to a retry state`, async () => {
    response = command => { if (command === downloadCommand) throw new Error('verification failed'); return [{ ...model, status: 'Missing' }]; };
    await show();
    await act(async () => { await card.onDownload(); });
    expect(card.status.kind).toBe('missing');
    expect(JSON.stringify(renderer!.toJSON())).toContain('verification failed');
  });

  test(`${label}: keeps the selected model and deletes it only after another model is selected`, async () => {
    response = command => command === listCommand ? [model] : undefined;
    await show(model.name);
    await act(async () => { await card.onDelete(); });
    expect(deleted()).toBe(false);
    expect(toast.error).toHaveBeenCalledWith('Select another model before deleting this one');
    await act(async () => renderer!.unmount());
    await show('another-model');
    await act(async () => { await card.onDelete(); });
    expect(deleted()).toBe(true);
  });

  test(`${label}: downloads the chosen model`, async () => {
    response = command => command === listCommand ? [{ ...model, status: 'Missing' }] : undefined;
    await show();
    await act(async () => { await card.onDownload(); });
    expect(invoke.mock.calls.some(([command, args]: any[]) => command === downloadCommand && args?.model === model.name)).toBe(true);
  });

  test(`${label}: offers Resume and delete for a partial download`, async () => {
    response = command => command === listCommand
      ? [{ ...model, status: 'Missing', has_partial_download: true }]
      : undefined;
    await show();
    expect(card.status).toEqual({ kind: 'missing', partial: true });
  });

  test(`${label}: a cancelled download does not show an error`, async () => {
    response = command => {
      if (command === downloadCommand) throw 'Download cancelled.';
      return command === listCommand
        ? [{ ...model, status: 'Missing', has_partial_download: true }]
        : undefined;
    };
    await show();
    await act(async () => { await card.onDownload(); });
    expect(JSON.stringify(renderer!.toJSON())).not.toContain('Download cancelled');
    expect(card.status).toEqual({ kind: 'missing', partial: true });
  });
}
