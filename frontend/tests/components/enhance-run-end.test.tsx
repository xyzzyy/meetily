import React from 'react';
import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const notices = { ...await import('sonner') };
const navigation = { ...await import('next/navigation') };
const handlers = new Map<string, Set<(event: any) => void>>();
// While true, a new listener is still on its way to the backend and misses every event.
let registrationPending = false;
let review: any = null;
let reviewError: string | null = null;
let reviewGate: Promise<void> | null = null;
let cancelGate: Promise<void> | null = null;
let cancelError: string | null = null;
let selectedModel: any = undefined;
const invoke = mock(async (command: string): Promise<any> => {
  if (command === 'cancel_retranscription_command') {
    if (cancelGate) await cancelGate;
    if (cancelError) throw new Error(cancelError);
    return undefined;
  }
  if (command !== 'get_enhancement_review') return undefined;
  if (reviewGate) await reviewGate;
  if (reviewError) throw new Error(reviewError);
  return review;
});
const success = mock((_title: string, _options?: any) => 'toast');
const error = mock((_title: string, _options?: any) => 'toast');
const info = mock((_title: string, _options?: any) => 'toast');
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async (name: string, handler: any) => {
  if (registrationPending) return new Promise(() => {});
  if (!handlers.has(name)) handlers.set(name, new Set());
  handlers.get(name)!.add(handler);
  return () => handlers.get(name)!.delete(handler);
} }));
mock.module('sonner', () => ({ ...notices, toast: { success, error, warning: success, info } }));
mock.module('next/navigation', () => ({ ...navigation, useRouter: () => ({ push() {} }) }));

const plain = (tag: string) => ({ children }: any) => React.createElement(tag, null, children);
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, children }: any) => open ? children : null,
  DialogContent: plain('div'), DialogDescription: plain('p'), DialogFooter: plain('div'),
  DialogHeader: plain('div'), DialogTitle: plain('h2'),
}));
mock.module('../../src/components/ui/button', () => ({
  Button: ({ children, disabled, onClick }: any) => React.createElement('button', { disabled, onClick }, children),
}));
mock.module('../../src/components/ui/switch', () => ({ Switch: () => null }));
mock.module('../../src/components/TranscriptionOptionsFields', () => ({
  BatchProgressBar: () => null, TranscriptionOptionsFields: () => null,
  findSelectedModelOption: () => selectedModel, useSupportedLanguage: () => {},
}));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({ selectedLanguage: 'en',
  transcriptModelConfig: {}, diarizationSettings: { enabled: false }, isLoadingDiarizationSettings: false }) }));
mock.module('../../src/hooks/useSpeakerRefinementAvailability', () => ({
  useSpeakerRefinementAvailability: () => ({ supported: false, checking: false }) }));
mock.module('../../src/hooks/useTranscriptionModels', () => ({ useTranscriptionModels: () => ({
  availableModels: [], selectedModelKey: '', loadingModels: false,
  setSelectedModelKey() {}, fetchModels() {}, resetSelection() {} }) }));

const { EnhancementRunProvider, useEnhancementRun } = await import('../../src/contexts/EnhancementRunContext');
const { EnhancementDialog } = await import('../../src/components/MeetingDetails/RetranscribeDialog');

let renderer: ReactTestRenderer;
let ctx: ReturnType<typeof useEnhancementRun>;
function Probe() { ctx = useEnhancementRun(); return null; }
const send = async (event: string, payload: any) => {
  await act(async () => { handlers.get(event)?.forEach(handler => handler({ payload })); });
};
const text = () => JSON.stringify(renderer.toJSON());
// A run that was minimized, then shown again just as it ends.
const reopenAsItEnds = async () => {
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  await act(async () => ctx.setDialogOpen(false));
  registrationPending = true;
  await act(async () => ctx.openEnhancement('meeting'));
};

beforeEach(async () => {
  handlers.clear(); success.mockClear(); error.mockClear(); info.mockClear(); review = null; reviewError = null; reviewGate = null; cancelGate = null; cancelError = null; selectedModel = undefined; registrationPending = false;
  (globalThis as any).window = { location: { pathname: '/settings', search: '' }, localStorage: { getItem: () => null } };
  await act(async () => { renderer = create(<EnhancementRunProvider><Probe /><EnhancementDialog /></EnhancementRunProvider>); });
});
afterEach(async () => { await act(async () => renderer.unmount()); });
afterAll(() => {
  delete (globalThis as any).window;
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('sonner', () => notices);
  mock.module('next/navigation', () => navigation);
});

test('a popup shown as the run fails still shows the error', async () => {
  await reopenAsItEnds();
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed' });
  expect(text()).toContain('Model crashed');
  expect(ctx.endedRuns).toEqual({});
  expect(error).not.toHaveBeenCalled();
});

test('a popup shown as the run finishes still shows the result', async () => {
  await reopenAsItEnds();
  review = { id: 'review', applied: true, warnings: [],
    original: [{ transcript: 'old words' }], proposed: [{ text: 'new words' }] };
  await send('retranscription-complete', { meeting_id: 'meeting', warning: null });
  expect(text()).toContain('Enhancement applied');
  expect(ctx.endedRuns).toEqual({});
  expect(success).toHaveBeenCalledTimes(1);
});

test('a failure shows a pending result and not an earlier applied one', async () => {
  review = { id: 'earlier', applied: true, warnings: [], original: [], proposed: [] };
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed' });
  expect(text()).not.toContain('Enhancement applied');
  expect(text()).toContain('Model crashed');

  review = { id: 'pending', applied: false, warnings: [], original: [], proposed: [] };
  await act(async () => ctx.markStarted('meeting'));
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Publish failed' });
  expect(text()).toContain('Enhancement result');
  expect(text()).toContain('Publish failed');
});

test('a review load failure keeps the enhancement error visible', async () => {
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  reviewError = 'Review store unavailable';
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed' });
  expect(text()).toContain('Model crashed');
  expect(text()).not.toContain('Review store unavailable');
  expect(ctx.endedRuns).toEqual({});
});

test('an unviewed failure survives a run on another meeting', async () => {
  await act(async () => ctx.markStarted('meeting'));
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed' });
  await act(async () => ctx.markStarted('other'));
  await send('retranscription-progress', { meeting_id: 'other', stage: 'transcribing', progress_percentage: 10, message: 'Transcribing audio...' });
  await send('retranscription-complete', { meeting_id: 'other', warning: null });

  await act(async () => ctx.openEnhancement('meeting', '/audio'));
  expect(text()).toContain('Model crashed');
});

test('reopening mid-run clears review loading so Start works after cancellation', async () => {
  selectedModel = { name: 'base', provider: 'whisper' };
  let releaseReview!: () => void;
  reviewGate = new Promise<void>(resolve => { releaseReview = resolve; });

  await act(async () => ctx.openEnhancement('meeting', '/audio'));
  await act(async () => ctx.markStarted('meeting'));
  await act(async () => ctx.setDialogOpen(false));
  await act(async () => ctx.openEnhancement('meeting'));

  await act(async () => {
    releaseReview();
    await Promise.resolve();
  });
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Cancelled', cancelled: true });

  const startButton = renderer.root.findAllByType('button').find(button =>
    button.children.includes('Start enhancement'));
  expect(startButton).toBeDefined();
  expect(startButton!.props.disabled).toBe(false);
});

test('an accepted cancel keeps the popup open when a failure arrives in flight', async () => {
  let releaseCancel!: () => void;
  cancelGate = new Promise<void>(resolve => { releaseCancel = resolve; });

  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  const cancelButton = renderer.root.findAllByType('button').find(button =>
    button.children.includes('Cancel'));
  expect(cancelButton).toBeDefined();

  let cancelCall!: Promise<void>;
  await act(async () => { cancelCall = cancelButton!.props.onClick(); });
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed', cancelled: false });
  await act(async () => {
    releaseCancel();
    await cancelCall;
  });

  expect(ctx.dialog?.open).toBe(true);
  expect(text()).toContain('Model crashed');
  expect(text()).not.toContain('Retranscribing');
  expect(error).not.toHaveBeenCalled();
  expect(success).not.toHaveBeenCalled();
});

test('a rejected cancel keeps the popup open when a failure arrives in flight', async () => {
  let releaseCancel!: () => void;
  cancelGate = new Promise<void>(resolve => { releaseCancel = resolve; });
  cancelError = 'No retranscription in progress';

  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  const cancelButton = renderer.root.findAllByType('button').find(button =>
    button.children.includes('Cancel'));
  expect(cancelButton).toBeDefined();

  let cancelCall!: Promise<void>;
  await act(async () => { cancelCall = cancelButton!.props.onClick(); });
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed', cancelled: false });
  await act(async () => {
    releaseCancel();
    await cancelCall;
  });

  expect(ctx.dialog?.open).toBe(true);
  expect(text()).toContain('Model crashed');
  expect(error).not.toHaveBeenCalled();
});

test('an accepted cancel does not claim cancellation before the backend event', async () => {
  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  const cancelButton = renderer.root.findAllByType('button').find(button =>
    button.children.includes('Cancel'));
  expect(cancelButton).toBeDefined();

  await act(async () => { await cancelButton!.props.onClick(); });
  expect(info).not.toHaveBeenCalled();

  await send('retranscription-complete', { meeting_id: 'meeting', warning: null });
  expect(success).toHaveBeenCalledTimes(1);
  expect(info).not.toHaveBeenCalled();
  expect(error).not.toHaveBeenCalled();
});

test('two overlapping cancels keep the popup open when the first rejects after a failure', async () => {
  let rejectFirst!: (reason: Error) => void;
  let resolveSecond!: () => void;
  let callCount = 0;
  invoke.mockImplementation(async (command: string): Promise<any> => {
    if (command === 'cancel_retranscription_command') {
      callCount += 1;
      if (callCount === 1) return new Promise<void>((_, reject) => { rejectFirst = reject; });
      return new Promise<void>(resolve => { resolveSecond = resolve; });
    }
    return review;
  });

  await act(async () => { ctx.openEnhancement('meeting', '/audio'); ctx.markStarted('meeting'); });
  const cancelButton = renderer.root.findAllByType('button').find(button =>
    button.children.includes('Cancel'));
  expect(cancelButton).toBeDefined();

  let firstCancel!: Promise<void>;
  let secondCancel!: Promise<void>;
  await act(async () => {
    firstCancel = cancelButton!.props.onClick();
    secondCancel = cancelButton!.props.onClick();
  });
  await send('retranscription-error', { meeting_id: 'meeting', error: 'Model crashed', cancelled: false });
  await act(async () => {
    rejectFirst(new Error('Cancel failed'));
    resolveSecond();
    await Promise.all([firstCancel, secondCancel]);
  });

  expect(ctx.dialog?.open).toBe(true);
  expect(text()).toContain('Model crashed');
  expect(error).not.toHaveBeenCalled();
});

test('a pending cancel from a minimized meeting does not close another meeting popup', async () => {
  let releaseCancel!: () => void;
  cancelGate = new Promise<void>(resolve => { releaseCancel = resolve; });
  invoke.mockImplementation(async (command: string): Promise<any> => {
    if (command === 'cancel_retranscription_command') {
      if (cancelGate) await cancelGate;
      if (cancelError) throw new Error(cancelError);
      return undefined;
    }
    if (command !== 'get_enhancement_review') return undefined;
    if (reviewGate) await reviewGate;
    if (reviewError) throw new Error(reviewError);
    return review;
  });

  await act(async () => { ctx.openEnhancement('meeting-a', '/a'); ctx.markStarted('meeting-a'); });
  const cancelButton = renderer.root.findAllByType('button').find(button =>
    button.children.includes('Cancel'));
  expect(cancelButton).toBeDefined();

  let cancelCall!: Promise<void>;
  await act(async () => { cancelCall = cancelButton!.props.onClick(); });
  await act(async () => ctx.setDialogOpen(false));
  await act(async () => ctx.openEnhancement('meeting-b', '/b'));
  await act(async () => {
    releaseCancel();
    await cancelCall;
  });

  expect(ctx.dialog).toEqual({ meetingId: 'meeting-b', meetingFolderPath: '/b', open: true });
});
