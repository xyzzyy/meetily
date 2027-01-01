import React from 'react';
import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
const originals = await Promise.all(['@tauri-apps/api/core', '@tauri-apps/api/path', '@tauri-apps/api/event', '../../src/contexts/RecordingStateContext', '../../src/components/ui/tooltip'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });


let outcome = 'stopped';
let globalStopping = false;
let releaseStop: (() => void) | undefined;
const invoke = mock(async (command: string) => {
  if (command !== 'stop_recording') return true;
  if (outcome === 'pending') {
    await new Promise<void>(resolve => { releaseStop = resolve; });
    return 'stopped';
  }
  if (outcome === 'failure') throw new Error('Save failed');
  return outcome;
});
mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('@tauri-apps/api/path', () => ({ appDataDir: async () => '/tmp' }));
mock.module('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
mock.module('../../src/contexts/RecordingStateContext', () => ({
  useRecordingState: () => ({ isPaused: false, isStartingRecording: false, isStopping: globalStopping }),
}));
const Container = ({ children }: any) => <div>{children}</div>;
mock.module('../../src/components/ui/tooltip', () => ({
  Tooltip: Container, TooltipTrigger: Container, TooltipContent: Container, TooltipProvider: Container,
}));
const { RecordingControls } = await import('../../src/components/RecordingControls');
let renderer: ReactTestRenderer | undefined;
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); });

test('Stop shows progress until the native stop returns, whatever its outcome', async () => {
  for (const result of ['stopped', 'already_stopping', 'not_active', 'failure']) {
    outcome = result;
    await act(async () => {
      renderer = create(<RecordingControls isRecording barHeights={[]} onRecordingStart={() => {}} isParentProcessing={false} />);
    });
    await act(async () => { renderer!.root.findAllByType('button')[1].props.onClick(); });
    expect(JSON.stringify(renderer!.toJSON())).not.toContain('Processing recording...');
    await act(async () => renderer!.unmount());
    renderer = undefined;
  }

  outcome = 'pending';
  await act(async () => {
    renderer = create(<RecordingControls isRecording barHeights={[]} onRecordingStart={() => {}} isParentProcessing={false} />);
  });
  await act(async () => { renderer!.root.findAllByType('button')[1].props.onClick(); });
  expect(JSON.stringify(renderer!.toJSON())).toContain('Processing recording...');
  await act(async () => releaseStop!());
  expect(JSON.stringify(renderer!.toJSON())).not.toContain('Processing recording...');
});

for (const message of [
  'Your saved audio selection needs updating. Choose a device in Recording Settings.',
  'Your saved microphone selection needs updating. Choose a device in Recording Settings.',
  'Your saved system-audio selection needs updating. Choose a device in Recording Settings.',
]) {
  test(`Start preserves migration repair guidance: ${message}`, async () => {
    await act(async () => {
      renderer = create(<RecordingControls isRecording={false} barHeights={[]}
        onRecordingStart={() => { throw new Error(message); }}
        isParentProcessing={false} />);
    });
    await act(async () => { renderer!.root.findAllByType('button')[0].props.onClick(); });
    expect(JSON.stringify(renderer!.toJSON())).toContain(message);
  });
}

test('global stopping keeps the processing indicator after a losing Stop', async () => {
  outcome = 'already_stopping';
  globalStopping = false;
  const props = { isRecording: true, barHeights: [],
    onRecordingStart: () => {},
    isParentProcessing: false };
  await act(async () => { renderer = create(<RecordingControls {...props} />); });
  await act(async () => { renderer!.root.findAllByType('button')[1].props.onClick(); });
  globalStopping = true;
  await act(async () => { renderer!.update(<RecordingControls {...props} />); });
  expect(JSON.stringify(renderer!.toJSON())).toContain('Processing recording...');
  globalStopping = false;
});
