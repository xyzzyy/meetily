import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { useEffect } from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { SummaryProcessResponse } from '../../src/types';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalEvents = { ...await import('@tauri-apps/api/event') };
const listeners = new Map<string, Set<(event: any) => void>>();
mock.module('@tauri-apps/api/event', () => ({ ...originalEvents, listen: async (name: string, callback: (event: any) => void) => {
  if (!listeners.has(name)) listeners.set(name, new Set());
  listeners.get(name)!.add(callback);
  return () => listeners.get(name)?.delete(callback);
} }));
const trimSelectedMeeting = async () => {
  for (const callback of listeners.get('recording-trimmed') ?? []) callback({ payload: { meeting_id: selectedMeeting } });
};
const originalPreferences = { ...await import('../../src/lib/summary-language-preferences') };
const originalToast = { ...await import('sonner') };
const originalNavigation = { ...await import('next/navigation') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/api/event', () => originalEvents);
  mock.module('../../src/lib/summary-language-preferences', () => originalPreferences);
  mock.module('sonner', () => originalToast);
  mock.module('next/navigation', () => originalNavigation);
  mock.module('../../src/contexts/ConfigContext', () => originalConfig);
});

let selectedMeeting = 'meeting-a';
mock.module('next/navigation', () => ({
  usePathname: () => '/meeting-details', useRouter: () => ({}),
  useSearchParams: () => new URLSearchParams({ id: selectedMeeting }),
}));
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: false }) }));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({ isAutoSummary: false }) }));
const confirmReplacement = mock(async () => false);
mock.module('@tauri-apps/plugin-dialog', () => ({ confirm: confirmReplacement }));
const notify = mock(() => {});
mock.module('sonner', () => ({ toast: { info: notify, error: notify, success: notify, warning: notify } }));
mock.module('../../src/lib/summary-language-preferences', () => ({
  readCachedDetectedSummaryLanguage: async () => null,
  detectAndCacheSummaryLanguage: async () => ({ language: 'en' }),
  readMeetingSummaryLanguage: async () => ({ language: 'en', storage: 'metadata' }),
}));
const metadata = (id: string) => ({ id, title: id, created_at: '2026-09-01', updated_at: '2026-09-01' });
let readMetadata: (id: string) => Promise<unknown>;
let readTranscripts: (id: string, args?: Record<string, unknown>) => Promise<unknown>;
const transcriptPage = {
  transcripts: [{ id: 'transcript', text: 'Meeting transcript', timestamp: '00:00' }], total_count: 1, has_more: false,
};
const legacySummary = (content: string) => ({
  Agenda: { title: 'Agenda', blocks: [{ id: 'a', type: 'paragraph', color: 'default', content }] },
});
let savedSummary: SummaryProcessResponse;
let readSummary: () => Promise<SummaryProcessResponse>;
const invoke = mock(async (command: string, args?: Record<string, unknown>): Promise<unknown> => {
  if (command === 'api_get_meetings') return [];
  if (command === 'doodle_sync') return null;
  if (command === 'api_get_summary') return { ...await readSummary(), meeting_id: args!.meetingId };
  if (command === 'api_get_meeting_metadata') return readMetadata(args!.meetingId as string);
  if (command === 'api_get_meeting_transcripts') return readTranscripts(args!.meetingId as string, args);
  if (command === 'api_save_meeting_summary') return null;
  if (command === 'api_process_transcript') return { process_id: 'attempt-b' };
  if (command === 'api_cancel_summary') return { cancelled: true };
  throw new Error(`Unexpected command: ${command}`);
});
mock.module('@tauri-apps/api/core', () => ({ ...originalCore, invoke }));
const { SidebarProvider } = await import('../../src/components/Sidebar/SidebarProvider');
const { useSummaryGeneration } = await import('../../src/hooks/meeting-details/useSummaryGeneration');
const { useMeetingData } = await import('../../src/hooks/meeting-details/useMeetingData');

// Use a lightweight content view around the actual route, transcript loader, state hooks and polling provider.
let summaryState: ReturnType<typeof useSummaryGeneration>;
let meetingData: ReturnType<typeof useMeetingData>;
let refresh: () => Promise<void>;
let loadMoreTranscripts: () => Promise<void>;
let mounts = 0;
function SummaryView(props: any) {
  const data = useMeetingData(props);
  meetingData = data;
  summaryState = useSummaryGeneration({
    isSummaryDirty: data.isSummaryDirty,
    meeting: props.meeting, initialSummary: props.initialSummary, transcripts: data.transcripts,
    modelConfig: { provider: 'ollama', model: 'test', whisperModel: 'base' }, isModelConfigLoading: false,
    selectedTemplate: 'daily_standup', setAiSummary: data.setAiSummary, updateMeetingTitle: data.updateMeetingTitle,
  });
  refresh = props.onRefetchTranscripts;
  loadMoreTranscripts = props.onLoadMore;
  useEffect(() => { mounts += 1; }, []);
  return <output>{props.meeting.id}:{summaryState.summaryStatus}:{JSON.stringify(data.aiSummary)}</output>;
}
mock.module('../../src/app/meeting-details/page-content', () => ({ default: SummaryView }));
const { default: MeetingDetails } = await import('../../src/app/meeting-details/page');

let renderer: ReactTestRenderer | undefined;
const timers = new Map<number, () => Promise<void>>();
let nextTimer = 0;
const realSetInterval = globalThis.setInterval;
const realClearInterval = globalThis.clearInterval;
const originalDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
beforeEach(() => {
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
  });
  selectedMeeting = 'meeting-a';
  readMetadata = async id => metadata(id);
  readTranscripts = async () => transcriptPage;
  savedSummary = { meeting_id: selectedMeeting, status: 'pending', start: 'attempt-a', end: null, data: null, error: null, meetingName: 'Meeting A' };
  readSummary = async () => savedSummary;
  listeners.clear();
  mounts = 0; timers.clear(); invoke.mockClear(); notify.mockClear();
  confirmReplacement.mockReset();
  confirmReplacement.mockResolvedValue(false);
  globalThis.setInterval = ((callback: () => Promise<void>) => {
    const id = ++nextTimer; timers.set(id, callback); return id;
  }) as typeof setInterval;
  globalThis.clearInterval = ((id: number) => { timers.delete(id); }) as typeof clearInterval;

});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  globalThis.setInterval = realSetInterval;
  globalThis.clearInterval = realClearInterval;
  if (originalDocument) Object.defineProperty(globalThis, 'document', originalDocument);
  else Reflect.deleteProperty(globalThis, 'document');
});
async function show() {
  await act(async () => {
    const view = <SidebarProvider><MeetingDetails /></SidebarProvider>;
    if (renderer) renderer.update(view); else renderer = create(view);
  });
}
async function tick() {
  await act(async () => { for (const callback of [...timers.values()]) await callback(); });
}
const text = () => JSON.stringify(renderer!.toJSON());
async function complete(text: string, attempt: string) {
  savedSummary = { ...savedSummary, status: 'completed', start: attempt, data: { markdown: text } };
  await tick();
}
function deferMetadata() {
  let resolve!: (value: unknown) => void;
  readMetadata = () => new Promise(done => { resolve = done; });
  return async () => { await act(async () => { resolve(metadata(selectedMeeting)); }); };
}

describe('meeting route transcript refresh', () => {
  test('a trim removes the summary from the open meeting', async () => {
    await show();
    await complete('Unwanted office talk', 'attempt-a');
    expect(text()).toContain('Unwanted office talk');
    // The saved row is gone after a trim.
    savedSummary = { ...savedSummary, status: 'idle', data: null };
    await act(trimSelectedMeeting);
    expect(summaryState.summaryStatus).toBe('idle');
    expect(text()).not.toContain('Unwanted office talk');
  });

  test('a summary read started before a trim cannot restore the old summary', async () => {
    let resolve!: (summary: SummaryProcessResponse) => void;
    readSummary = () => new Promise(done => { resolve = done; });
    await show();
    await act(async () => {
      await trimSelectedMeeting();
      resolve({ ...savedSummary, status: 'completed', data: { markdown: 'Old summary from disk' } });
    });
    expect(text()).not.toContain('Old summary from disk');
  });

  test('failed refresh keeps the view mounted and can be retried', async () => {
    await show();
    await complete('Summary A', 'attempt-a');
    readTranscripts = async () => { throw new Error('Temporary storage failure'); };
    await act(async () => { await refresh(); });
    expect(text()).toContain('Summary A');
    expect(mounts).toBe(1);
    expect(renderer!.root.findAllByProps({ role: 'alert' })).toHaveLength(1);
    readTranscripts = async () => transcriptPage;
    const retry = renderer!.root.findAllByType('button').find(button => button.props.children === 'Retry');
    expect(retry).toBeDefined();
    await act(async () => { retry!.props.onClick(); });
    expect(renderer!.root.findAllByProps({ role: 'alert' })).toHaveLength(0);
    expect(text()).toContain('Summary A');
    expect(mounts).toBe(1);
  });

  test('failed loadMore retry button requests the failed page offset instead of page 1', async () => {
    const offsets: number[] = [];
    readTranscripts = async (_id, args) => {
      const offset = Number(args?.offset ?? 0);
      offsets.push(offset);
      if (offset === 0) {
        return {
          transcripts: [{ id: 't1', text: 'Page 1', timestamp: '00:00', audio_start_time: 0 }],
          total_count: 2,
          has_more: true,
        };
      }
      throw new Error('Page 2 failed');
    };
    await show();
    await act(async () => { await loadMoreTranscripts(); });
    expect(offsets).toEqual([0, 1]);
    expect(renderer!.root.findAllByProps({ role: 'alert' })).toHaveLength(1);

    readTranscripts = async (_id, args) => {
      const offset = Number(args?.offset ?? 0);
      offsets.push(offset);
      return {
        transcripts: [{ id: 't2', text: 'Page 2', timestamp: '00:01', audio_start_time: 1 }],
        total_count: 2,
        has_more: false,
      };
    };
    const retry = renderer!.root.findAllByType('button').find(button => button.props.children === 'Retry');
    expect(retry).toBeDefined();
    await act(async () => { retry!.props.onClick(); });
    expect(offsets).toEqual([0, 1, 1]);
    expect(renderer!.root.findAllByProps({ role: 'alert' })).toHaveLength(0);
  });

  test('navigation waits for the new meeting first transcript page before mounting its view', async () => {
    await show();
    await complete('Summary A', 'attempt-a');
    selectedMeeting = 'meeting-b';
    savedSummary = { ...savedSummary, meeting_id: selectedMeeting, status: 'idle', data: null, start: null };
    let resolvePage!: (value: unknown) => void;
    readTranscripts = () => new Promise(resolve => { resolvePage = resolve; });
    await show();
    expect(renderer!.root.findAllByType('output')).toHaveLength(0);
    expect(mounts).toBe(1);
    await act(async () => { resolvePage(transcriptPage); });
    expect(text()).toContain('meeting-b');
    expect(summaryState.summaryStatus).toBe('idle');
    expect(text()).not.toContain('Summary A');
    expect(mounts).toBe(2);
  });

  test('completed regeneration survives refresh without reviving the original pending attempt', async () => {
    await show();
    await complete('Summary A', 'attempt-a');
    await act(async () => { await summaryState.handleRegenerateSummary(); });
    await complete('Summary B', 'attempt-b');
    expect(text()).toContain('Summary B');
    const finishRefresh = deferMetadata();
    await act(async () => { void refresh(); });
    expect(text()).toContain('Summary B');
    expect(timers.size).toBe(0);
    expect(mounts).toBe(1);
    await finishRefresh();
    await tick();
    expect(summaryState.summaryStatus).toBe('completed');
    expect(text()).toContain('Summary B');
    expect(timers.size).toBe(0);
    expect(mounts).toBe(1);
  });

  test('refresh during regeneration keeps the current attempt and its Stop token', async () => {
    await show();
    await complete('Summary A', 'attempt-a');
    await act(async () => { await summaryState.handleRegenerateSummary(); });
    const currentTimer = [...timers.keys()][0];
    const finishRefresh = deferMetadata();
    await act(async () => { void refresh(); });
    expect([...timers.keys()]).toEqual([currentTimer]);
    expect(summaryState.summaryStatus).toBe('regenerating');
    await finishRefresh();
    expect([...timers.keys()]).toEqual([currentTimer]);
    expect(summaryState.summaryStatus).toBe('regenerating');
    await act(async () => { await summaryState.handleStopGeneration(); });
    expect(invoke.mock.calls.find(([command]) => command === 'api_cancel_summary')?.[1]?.processId).toBe('attempt-b');
    expect(timers.size).toBe(0);
  });
  test('legacy edits require confirmation and a successful save clears their dirty state', async () => {
    savedSummary = { ...savedSummary, status: 'completed', data: { Agenda: { title: 'Agenda', blocks: [{ id: 'a', type: 'paragraph', color: 'default', content: 'Original legacy notes' }] } } };
    await show();
    await act(async () => { meetingData.handleSummaryChange({ Agenda: { title: 'Agenda', blocks: [{ id: 'a', type: 'paragraph', color: 'default', content: 'Unsaved legacy edit' }] } }); });
    expect(meetingData.isSummaryDirty).toBe(true);
    await act(async () => { await summaryState.handleRegenerateSummary(); });
    expect(confirmReplacement).toHaveBeenCalledTimes(1);
    expect(invoke.mock.calls.some(([command]) => command === 'api_process_transcript')).toBe(false);
    expect(text()).toContain('Unsaved legacy edit');
    await act(async () => { await meetingData.saveAllChanges(); });
    expect(meetingData.isSummaryDirty).toBe(false);
  });


  for (const status of ['cancelled', 'failed', 'completed'] as const) {
    test(`loading saved legacy notes after ${status} clears dirty state and avoids a false replacement prompt`, async () => {
      savedSummary = { ...savedSummary, status: 'completed', data: legacySummary('Saved legacy notes') };
      await show();
      await act(async () => { meetingData.handleSummaryChange(legacySummary('Unsaved legacy edit')); });
      confirmReplacement.mockResolvedValue(true);
      await act(async () => { await summaryState.handleRegenerateSummary(); });
      savedSummary = { ...savedSummary, status, start: 'attempt-b', error: status === 'failed' ? 'Model unavailable' : null };
      await tick();
      expect(text()).toContain('Saved legacy notes');
      expect(text()).not.toContain('Unsaved legacy edit');
      expect(meetingData.isSummaryDirty).toBe(false);
      confirmReplacement.mockClear();
      confirmReplacement.mockResolvedValue(false);
      await act(async () => { await summaryState.handleRegenerateSummary(); });
      expect(confirmReplacement).toHaveBeenCalledTimes(0);
      expect(invoke.mock.calls.filter(([command]) => command === 'api_process_transcript')).toHaveLength(2);
    });
  }

  test('stopping without loading saved notes keeps visible legacy edits dirty', async () => {
    savedSummary = { ...savedSummary, status: 'completed', data: legacySummary('Saved legacy notes') };
    await show();
    await act(async () => { meetingData.handleSummaryChange(legacySummary('Unsaved legacy edit')); });
    confirmReplacement.mockResolvedValue(true);
    await act(async () => { await summaryState.handleRegenerateSummary(); });
    await act(async () => { await summaryState.handleStopGeneration(); });
    expect(text()).toContain('Unsaved legacy edit');
    expect(meetingData.isSummaryDirty).toBe(true);
    confirmReplacement.mockClear();
    confirmReplacement.mockResolvedValue(false);
    await act(async () => { await summaryState.handleRegenerateSummary(); });
    expect(confirmReplacement).toHaveBeenCalledTimes(1);
    expect(invoke.mock.calls.filter(([command]) => command === 'api_process_transcript')).toHaveLength(1);
  });

});
