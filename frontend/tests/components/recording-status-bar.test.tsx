import React from 'react';
import { expect, mock, spyOn, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const state = { activeDuration: 58.5, isRecording: true };
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => state }));
mock.module('framer-motion', () => ({ motion: { div: 'div' } }));
const { RecordingStatusBar } = await import('../../src/components/RecordingStatusBar');

test('timer ticks between backend updates, pauses, resyncs and stops on unmount', () => {
  const ticks = new Map<number, () => void>();
  let id = 0;
  const start = spyOn(globalThis, 'setInterval').mockImplementation(((tick: () => void, ms: number) => {
    expect(ms).toBe(1000);
    ticks.set(++id, tick);
    return id;
  }) as typeof setInterval);
  const stop = spyOn(globalThis, 'clearInterval').mockImplementation((timer) => {
    ticks.delete(Number(timer));
  });
  let view: ReactTestRenderer;
  const label = () => view.root.findByType('span').children.join('');
  try {
    act(() => { view = create(<RecordingStatusBar />); });
    expect(label()).toContain('00:58');
    act(() => ticks.forEach(tick => { tick(); tick(); }));
    expect(label()).toContain('01:00');
    act(() => view.update(<RecordingStatusBar isPaused />));
    expect(ticks.size).toBe(0);
    state.activeDuration = 62.1;
    act(() => view.update(<RecordingStatusBar />));
    expect(label()).toContain('01:02');
    expect(ticks.size).toBe(1);
    act(() => view.unmount());
    expect(ticks.size).toBe(0);
  } finally {
    start.mockRestore();
    stop.mockRestore();
  }
});
