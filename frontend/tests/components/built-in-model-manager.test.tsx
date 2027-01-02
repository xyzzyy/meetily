import React from 'react';
import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const dialogs = { ...await import('@tauri-apps/plugin-dialog') };
const notifications = { ...await import('sonner') };
const buttonModule = { ...await import('../../src/components/ui/button') };
let reply: (command: string, args?: any) => unknown | Promise<unknown>;
const invoke = mock((command: string, args?: any) => Promise.resolve().then(() => reply(command, args)));
const handlers = new Map<string, (event: any) => void | Promise<void>>();
const confirm = mock(async (_message: string, _options?: unknown) => true);
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async (name: string, handler: any) => {
  handlers.set(name, handler);
  return () => handlers.delete(name);
} }));
mock.module('@tauri-apps/plugin-dialog', () => ({ ...dialogs, confirm }));
mock.module('sonner', () => ({ ...notifications, toast: { error: mock(() => {}), success: mock(() => {}), info: mock(() => {}) } }));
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

const baseModel = {
  name: 'gemma3:1b',
  display_name: 'Gemma 3 1B',
  is_shared: true,
  status: { type: 'corrupted' as const },
  size_mb: 800,
  context_size: 4096,
  description: 'Test built-in model',
  gguf_file: 'gemma-3-1b.gguf',
};

let available: any[];
let renderer: ReactTestRenderer | undefined;
beforeEach(() => {
  available = [{ ...baseModel }];
  invoke.mockClear();
  confirm.mockClear();
  handlers.clear();
  reply = command => command === 'builtin_ai_list_models' ? available : undefined;
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});

test('refreshes storage ownership and shows Delete when retrying a damaged official model errors', async () => {
  await act(async () => {
    renderer = create(<BuiltInModelManager selectedModel="" onModelSelect={() => {}} />);
  });
  expect(JSON.stringify(renderer!.toJSON())).toContain('Shared from official Meetily. Read-only in Branch.');
  expect(renderer!.root.findAllByType('button').some(button => String(button.props.children).includes('Delete'))).toBe(false);

  // Backend has now saved a partial Branch file and marked the model Error + not shared.
  available = [{ ...baseModel, is_shared: false, status: { type: 'error', Error: 'Stream interrupted' } }];
  await act(async () => {
    await handlers.get('builtin-ai-download-progress')!({
      payload: { model: 'gemma3:1b', progress: 10, status: 'error' },
    });
  });

  const text = JSON.stringify(renderer!.toJSON());
  expect(text).not.toContain('Shared from official Meetily. Read-only in Branch.');
  const deleteButton = renderer!.root.findAllByType('button').find(button => {
    const children = Array.isArray(button.props.children) ? button.props.children : [button.props.children];
    return children.includes('Delete');
  });
  expect(deleteButton).toBeDefined();
  await act(async () => { await deleteButton!.props.onClick({ stopPropagation() {} }); });
  expect(invoke).toHaveBeenCalledWith('builtin_ai_delete_model', { modelName: 'gemma3:1b' });
});
