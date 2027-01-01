import { afterAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalDialog = { ...await import('@tauri-apps/plugin-dialog') };
const originalNavigation = { ...await import('next/navigation') };

const profiles = [
  { id: 'p1', name: 'Voice A', modelVersion: 'v1', sampleCount: 1, speechSeconds: 59.6, recordingCount: 1 },
  { id: 'p2', name: 'Voice B', modelVersion: 'v1', sampleCount: 1, speechSeconds: 119.6, recordingCount: 1 },
];

mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke: async (command: string) => command === 'list_speaker_profiles' ? profiles : undefined,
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

afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/plugin-dialog', () => originalDialog);
  mock.module('next/navigation', () => originalNavigation);
  mock.restore();
});

test('speech durations round before splitting minutes and seconds', async () => {
  let renderer!: ReactTestRenderer;
  await act(async () => { renderer = create(<RememberedVoices />); });
  const content = text(renderer.toJSON());
  expect(content).toContain('1m of speech');
  expect(content).toContain('2m of speech');
  expect(content).not.toContain('60s of speech');
  expect(content).not.toContain('1m 60s');
  await act(async () => renderer.unmount());
});
