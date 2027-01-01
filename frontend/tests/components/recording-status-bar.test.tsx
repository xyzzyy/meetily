import React from 'react';
import { afterEach, beforeEach, expect, mock, spyOn, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { ActiveClock } from '../../src/lib/active-clock';

const state: { activeClock: ActiveClock | null } = { activeClock: null };
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => state }));
mock.module('framer-motion', () => ({ motion: { div: 'div' } }));
const { RecordingStatusBar } = await import('../../src/components/RecordingStatusBar');

let now = 0;
let ticks: Map<number, () => void>;
let restore: () => void;
let view: ReactTestRenderer;
const label = () => view.root.findByType('span').children.join('');
const mount = (isPaused = false) => act(() => { view = create(<RecordingStatusBar isPaused={isPaused} />); });
const tick = () => act(() => ticks.forEach((run) => run()));

beforeEach(() => {
  now = 100_000;
  ticks = new Map();
  let id = 0;
  const spies = [
    spyOn(performance, 'now').mockImplementation(() => now),
    spyOn(globalThis, 'setInterval').mockImplementation(((run: () => void) => {
      ticks.set(++id, run);
      return id;
    }) as typeof setInterval),
    spyOn(globalThis, 'clearInterval').mockImplementation((timer) => { ticks.delete(Number(timer)); }),
  ];
  restore = () => spies.forEach((spy) => spy.mockRestore());
});
afterEach(() => restore());

test('shows the clock on each tick, however late the tick is', () => {
  state.activeClock = { seconds: 58.5, running: true, sampledAt: now };
  mount();
  expect(label()).toContain('00:58');
  now += 1_600;
  tick();
  expect(label()).toContain('01:00');
  now += 30_000; // Throttled timer.
  tick();
  expect(label()).toContain('01:30');
  act(() => view.unmount());
  expect(ticks.size).toBe(0);
});

test('a remount shows the elapsed time without a new backend snapshot', () => {
  state.activeClock = { seconds: 0, running: true, sampledAt: now };
  mount();
  act(() => view.unmount());
  now += 10_000;
  mount();
  expect(label()).toContain('00:10');
  act(() => view.unmount());
});

test('a stopped clock does not advance or tick', () => {
  state.activeClock = { seconds: 10, running: false, sampledAt: now };
  mount(true);
  now += 7_000;
  act(() => view.update(<RecordingStatusBar isPaused />));
  expect(label()).toContain('Paused • 00:10');
  expect(ticks.size).toBe(0);
  act(() => view.unmount());
});

test('shows zero before the first snapshot', () => {
  state.activeClock = null;
  mount();
  expect(label()).toContain('00:00');
  act(() => view.unmount());
});
