import { afterAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalDialog = { ...await import('@tauri-apps/plugin-dialog') };
const originalNavigation = { ...await import('next/navigation') };

const profile = { id: 'p1', name: 'Voice A', modelVersion: 'v1', sampleCount: 1, speechSeconds: 60, recordingCount: 1 };
let listCalls = 0;

mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke: async (command: string) => {
    if (command !== 'list_speaker_profiles') return undefined;
    listCalls += 1;
    if (listCalls === 1) throw new Error('Database unavailable');
    return [profile];
  },
}));
mock.module('@tauri-apps/plugin-dialog', () => ({
  ...originalDialog,
  confirm: async () => false,
  message: async () => {},
}));
mock.module('next/navigation', () => ({
  ...originalNavigation,
  useRouter: () => ({ push: () => {} }),
}));

const { RememberedVoices } = await import('../../src/components/RememberedVoices');

function text(node: unknown): string {
  if (Array.isArray(node)) return node.map(text).join('');
  if (!node || typeof node !== 'object') return typeof node === 'string' ? node : '';
  return text((node as { children?: unknown }).children);
}

let renderer: ReactTestRenderer;
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/plugin-dialog', () => originalDialog);
  mock.module('next/navigation', () => originalNavigation);
  mock.restore();
});

test('a profile list failure shows the error and a retry instead of the empty state', async () => {
  listCalls = 0;
  await act(async () => { renderer = create(<RememberedVoices />); });
  expect(text(renderer.toJSON())).not.toContain('No remembered voices yet');
  const alert = renderer.root.findByProps({ role: 'alert' });
  expect(text(alert.children)).toContain('Could not load remembered voices');
  expect(text(alert.children)).toContain('Database unavailable');
  const retry = renderer.root.findAllByType('button').find(node => node.children.includes('Retry'));
  expect(retry).toBeDefined();
  await act(async () => { retry!.props.onClick(); });
  expect(listCalls).toBe(2);
  expect(text(renderer.toJSON())).toContain('Voice A');
  expect(renderer.root.findAllByProps({ role: 'alert' })).toHaveLength(0);
  await act(async () => renderer.unmount());
});
