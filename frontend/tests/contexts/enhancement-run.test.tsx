import React from 'react';
import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const notices = { ...await import('sonner') };
const navigation = { ...await import('next/navigation') };
const handlers = new Map<string, (event: any) => void>();
const invoke = mock(async (_command: string, _args?: unknown): Promise<any> => undefined);
const success = mock((_title: string, _options?: any) => 'toast');
const error = mock((_title: string, _options?: any) => 'toast');
const info = mock((_title: string, _options?: any) => 'toast');
const push = mock((_href: string) => {});
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async (name: string, handler: any) => {
  handlers.set(name, handler);
  return () => handlers.delete(name);
} }));
mock.module('sonner', () => ({ ...notices, toast: { success, error, info } }));
mock.module('next/navigation', () => ({ ...navigation, useRouter: () => ({ push }) }));
const { EnhancementRunProvider, useEnhancementRun } = await import('../../src/contexts/EnhancementRunContext');

let renderer: ReactTestRenderer;
let ctx: ReturnType<typeof useEnhancementRun>;
function Probe() { ctx = useEnhancementRun(); return null; }
const send = async (event: string, payload: any) => { await act(async () => handlers.get(event)!({ payload })); };
const progress = (percent: number) => ({ meeting_id: 'meeting', stage: 'transcribing', progress_percentage: percent, message: 'Transcribing audio...' });

beforeEach(async () => {
  handlers.clear(); invoke.mockClear(); success.mockClear(); error.mockClear(); info.mockClear(); push.mockClear();
  (globalThis as any).window = { location: { pathname: '/settings', search: '' } };
  await act(async () => { renderer = create(<EnhancementRunProvider><Probe /></EnhancementRunProvider>); });
});
afterEach(async () => { await act(async () => renderer.unmount()); });
afterAll(() => {
  delete (globalThis as any).window;
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('sonner', () => notices);
  mock.module('next/navigation', () => navigation);
});

test('a minimized run keeps its progress and offers to reopen the result', async () => {
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  await act(async () => ctx.setDialogOpen(false));
  await send('retranscription-progress', progress(40));
  expect(ctx.run).toMatchObject({ meetingId: 'meeting', status: 'running', progress: { progress_percentage: 40 } });

  await send('retranscription-complete', { meeting_id: 'meeting', warning: null });
  expect(ctx.run).toBeNull();
  expect(success).toHaveBeenCalledTimes(1);
  await act(async () => success.mock.calls[0][1].action.onClick());
  expect(push).toHaveBeenCalledWith('/meeting-details?id=meeting');
  expect(ctx.dialog).toEqual({ meetingId: 'meeting', meetingFolderPath: '/audio', open: true });
});

test('an open popup gets the result instead of a notice', async () => {
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  await send('retranscription-complete', { meeting_id: 'meeting', warning: null });
  expect(success).not.toHaveBeenCalled();
  expect(ctx.endedRuns.meeting).toMatchObject({ status: 'completed' });

  await act(async () => ctx.markStarted('meeting'));
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed' });
  expect(error).not.toHaveBeenCalled();
  expect(ctx.endedRuns.meeting).toMatchObject({ status: 'failed', error: 'Model crashed' });
  await act(async () => ctx.dismissResult('meeting'));
  expect(ctx.endedRuns).toEqual({});
});

test('a failure while minimized is kept for the popup', async () => {
  (globalThis as any).window.location = { pathname: '/meeting-details', search: '?id=meeting' };
  await send('retranscription-progress', progress(10));
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed' });
  expect(ctx.run).toBeNull();
  expect(ctx.endedRuns.meeting).toEqual({ meetingId: 'meeting', status: 'failed', progress: null, error: 'Model crashed' });
  await act(async () => error.mock.calls[0][1].action.onClick());
  expect(push).not.toHaveBeenCalled();
  expect(ctx.dialog?.open).toBe(true);
  await act(async () => ctx.dismissResult('meeting'));
  expect(ctx.endedRuns).toEqual({});
});

test('a cancelled run keeps the meeting busy until the backend stops it', async () => {
  await act(async () => ctx.markStarted('meeting'));
  await act(async () => { expect(await ctx.cancelEnhancement()).toBe('cancelled'); });
  expect(invoke).toHaveBeenCalledWith('cancel_retranscription_command');
  expect(ctx.run?.status).toBe('running');
  await send('retranscription-progress', progress(60));
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Retranscription cancelled' });
  expect(ctx.run).toBeNull();
  expect(error).not.toHaveBeenCalled();
  // Later runs are tracked again.
  await send('retranscription-progress', progress(5));
  expect(ctx.run?.status).toBe('running');
  // A run that finishes before the cancel lands was applied, so it says so.
  await act(async () => { expect(await ctx.cancelEnhancement()).toBe('cancelled'); });
  await send('retranscription-complete', { meeting_id: 'meeting', warning: null });
  expect(ctx.run).toBeNull();
  expect(success).toHaveBeenCalledTimes(1);
});

test.each([
  ['rejected', async () => { throw new Error('No retranscription in progress'); }],
  ['accepted', async () => undefined],
])('a run that completes while a cancel is %s keeps its result for the popup', async (_name, settle) => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  invoke.mockImplementationOnce(async () => { await gate; return settle(); });
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  let cancel!: Promise<string>;
  await act(async () => { cancel = ctx.cancelEnhancement(); });
  await send('retranscription-complete', { meeting_id: 'meeting', warning: null });
  await act(async () => { release(); expect(await cancel).toBe('ended'); });
  expect(ctx.endedRuns.meeting).toMatchObject({ status: 'completed' });
});

test('a pending cancel does not hide a failure the backend says was not cancelled', async () => {
  await act(async () => ctx.markStarted('meeting'));
  await act(async () => { expect(await ctx.cancelEnhancement()).toBe('cancelled'); });
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed', cancelled: false });
  expect(ctx.run).toBeNull();
  expect(ctx.endedRuns.meeting).toEqual({ meetingId: 'meeting', status: 'failed', progress: null, error: 'Model crashed' });
  expect(error).toHaveBeenCalledTimes(1);
});

test('a rejected cancel leaves the run tracked', async () => {
  invoke.mockImplementationOnce(async () => { throw new Error('No retranscription in progress'); });
  await act(async () => ctx.markStarted('meeting'));
  await act(async () => { expect(await ctx.cancelEnhancement()).toBe('rejected'); });
  expect(ctx.run?.status).toBe('running');
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed' });
  expect(error).toHaveBeenCalledTimes(1);
});

test('a run that ends right as the popup is minimized still gets its notice', async () => {
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  await act(async () => {
    ctx.setDialogOpen(false);
    handlers.get('retranscription-complete')!({ payload: { meeting_id: 'meeting', warning: null } });
  });
  expect(success).toHaveBeenCalledTimes(1);
});


test('native cancellation clears a discovered run without a failure notice', async () => {
  await send('retranscription-progress', progress(50));
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Final speaker refinement was cancelled', cancelled: true });
  expect(ctx.run).toBeNull();
  expect(error).not.toHaveBeenCalled();
  expect(info).toHaveBeenCalledWith('Retranscription cancelled');
});

test('overlapping cancels all report ended when a failure arrives in flight', async () => {
  let rejectFirst!: (reason: Error) => void;
  let resolveSecond!: () => void;
  invoke.mockImplementationOnce(async () => new Promise<void>((_, reject) => { rejectFirst = reject; }));
  invoke.mockImplementationOnce(async () => new Promise<void>(resolve => { resolveSecond = resolve; }));

  await act(async () => ctx.markStarted('meeting'));
  let first!: Promise<string>;
  let second!: Promise<string>;
  await act(async () => {
    first = ctx.cancelEnhancement();
    second = ctx.cancelEnhancement();
  });
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed', cancelled: false });
  await act(async () => {
    rejectFirst(new Error('Cancel failed'));
    resolveSecond();
    expect(await Promise.all([first, second])).toEqual(['ended', 'ended']);
  });
  expect(ctx.endedRuns.meeting).toEqual({ meetingId: 'meeting', status: 'failed', progress: null, error: 'Model crashed' });
});
