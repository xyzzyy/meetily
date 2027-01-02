import React from 'react';
import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const dialogs = { ...await import('@tauri-apps/plugin-dialog') };
const notifications = { ...await import('sonner') };
const buttonModule = { ...await import('../../src/components/ui/button') };
let models: any[];
let onProgress: (event: any) => void;
const invoke = mock(async (command: string, _args?: any): Promise<unknown> => {
  if (command === 'builtin_ai_list_models') return models;
  if (command === 'builtin_ai_delete_model') {
    models = models.map(model => ({ ...model, has_partial_download: false }));
  }
});
const confirm = mock(async (_message: string, _options?: unknown) => true);
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async (_name: string, handler: any) => {
  onProgress = handler;
  return () => {};
} }));
mock.module('@tauri-apps/plugin-dialog', () => ({ ...dialogs, confirm }));
const success = mock((_message: string) => {});
mock.module('sonner', () => ({ ...notifications, toast: { error: mock(() => {}), success, info: mock(() => {}) } }));
mock.module('../../src/components/ui/button', () => ({ ...buttonModule,
  Button: ({ children, ...props }: any) => <button {...props}>{children}</button>,
}));
const { BuiltInModelManager } = await import('../../src/components/BuiltInModelManager');
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('@tauri-apps/plugin-dialog', () => dialogs);
  mock.module('sonner', () => notifications);
  mock.module('../../src/components/ui/button', () => buttonModule);
});

const model = (status: any, has_partial_download: boolean) => ({
  name: 'gemma', display_name: 'Gemma', status, size_mb: 1000, context_size: 32768,
  description: '', gguf_file: 'gemma.gguf', has_partial_download,
});
const missing = { type: 'not_downloaded' };
const failed = { type: 'error', Error: 'offline' };

let renderer: ReactTestRenderer;
const selected = mock((_name: string) => {});
const buttons = () => renderer.root.findAllByType('button');
const labels = () => buttons().map(button =>
  React.Children.toArray(button.props.children).filter(child => typeof child === 'string').join(''));
async function show() {
  await act(async () => {
    renderer = create(<BuiltInModelManager selectedModel="gemma" onModelSelect={selected} />);
  });
}
async function clickDelete() {
  const button = buttons().find(item => item.props.title === 'Delete partial download of Gemma')!;
  await act(async () => { await button.props.onClick({ stopPropagation() {} }); });
}
beforeEach(() => { invoke.mockClear(); confirm.mockClear(); selected.mockClear(); success.mockClear(); });
afterEach(async () => { await act(async () => renderer.unmount()); });

test.each([
  ['missing without a partial file', missing, false, ['Download']],
  ['missing with a partial file', missing, true, ['Resume', 'Delete']],
  ['failed without a partial file', failed, false, ['Retry']],
  ['failed with a partial file', failed, true, ['Retry', 'Delete']],
])('a model that is %s offers the correct actions', async (_name, status, partial, expected) => {
  models = [model(status, partial)];
  await show();
  expect(labels()).toEqual(expected);
});

test('deleting a partial download restores the Download action and keeps the selection', async () => {
  models = [model(missing, true)];
  await show();
  await clickDelete();
  expect(confirm.mock.calls[0][0]).toContain('partial download of gemma');
  expect(confirm.mock.calls[0][1]).toMatchObject({ title: 'Delete partial download?' });
  expect(invoke).toHaveBeenCalledWith('builtin_ai_delete_model', { modelName: 'gemma' });
  expect(labels()).toEqual(['Download']);
  expect(success).toHaveBeenCalledWith('Partial download of gemma deleted');
  expect(selected).not.toHaveBeenCalled();
});

test('a partial download next to a ready shared model can be deleted', async () => {
  models = [model({ type: 'available' }, true)];
  await show();
  await clickDelete();
  expect(buttons().map(button => button.props.title)).toEqual(['Delete Gemma']);
  expect(selected).not.toHaveBeenCalled();
});

test('cancellation replaces Cancel with Resume and Delete', async () => {
  models = [model(missing, false)];
  await show();
  await act(async () => onProgress({ payload: { model: 'gemma', progress: 40, status: 'downloading' } }));
  expect(labels()).toEqual(['Cancel']);
  models = [model(missing, true)];
  await act(async () => onProgress({ payload: { model: 'gemma', progress: 0, status: 'cancelled' } }));
  expect(labels()).toEqual(['Resume', 'Delete']);
});
