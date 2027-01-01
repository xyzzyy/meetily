import { afterAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalDialog = { ...await import('@tauri-apps/plugin-dialog') };
const originalNavigation = { ...await import('next/navigation') };

const profiles = [
  { id: 'p1', name: 'Voice A', modelVersion: 'v1', sampleCount: 1, speechSeconds: 60, recordingCount: 1 },
  { id: 'p2', name: 'Voice B', modelVersion: 'v1', sampleCount: 1, speechSeconds: 60, recordingCount: 1 },
];
const pending = new Map<string, { resolve: (samples: unknown[]) => void; reject: (error: Error) => void }>();
const sample = (meetingId: string) => ({
  meetingId, speakerId: 'S1', meetingTitle: `Meeting ${meetingId}`, meetingCreatedAt: '2026-10-14T13:21:05Z',
  speakerLabel: 'Voice', speechSeconds: 30, removable: true,
});

mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke: (command: string, args?: { profileId: string }) => {
    if (command === 'list_speaker_profiles') return Promise.resolve(profiles);
    if (command === 'list_speaker_profile_samples') {
      return new Promise((resolve, reject) => pending.set(args!.profileId, { resolve, reject }));
    }
    return Promise.resolve(undefined);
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

test('a slow samples reply for a previous voice does not replace the open voice', async () => {
  pending.clear();
  await act(async () => { renderer = create(<RememberedVoices />); });
  const toggle = (id: string) => renderer.root.findAllByType('button')
    .find(node => node.props['aria-controls'] === `voice-recordings-${id}`)!;
  await act(async () => { toggle('p1').props.onClick(); });
  await act(async () => { toggle('p2').props.onClick(); });

  await act(async () => {
    pending.get('p1')!.resolve([sample('m1')]);
    await Promise.resolve();
    await Promise.resolve();
  });
  expect(text(renderer.toJSON())).not.toContain('Meeting m1');

  await act(async () => {
    pending.get('p2')!.resolve([sample('m2')]);
    await Promise.resolve();
    await Promise.resolve();
  });
  expect(text(renderer.toJSON())).toContain('Meeting m2');
  await act(async () => renderer.unmount());
});
