import { afterEach, beforeEach, expect, jest, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const handlers = new Map<string, (event: { payload: any }) => unknown>();
let calls: string[] = [];
let toasts: { kind: string; title: string; options: any }[] = [];
let pathname = '/';
let pinned: string | null = null;
let autoEnhanced = false;
let meetingError: Error | null = null;

const record = (name: string) => (...args: unknown[]) => { calls.push([name, ...args].join(' ')); };
const toast = Object.fromEntries(['success', 'warning', 'error'].map(kind => [
  kind, (title: string, options: any) => { toasts.push({ kind, title, options }); },
]));

mock.module('@tauri-apps/api/event', () => ({ listen: async (name: string, handler: any) => {
  handlers.set(name, handler);
  return () => { handlers.delete(name); };
} }));
mock.module('next/navigation', () => ({ useRouter: () => ({ push: record('push') }), usePathname: () => pathname }));
mock.module('sonner', () => ({ toast: { ...toast, dismiss: record('dismiss') } }));
mock.module('../../src/contexts/TranscriptContext', () => ({
  useTranscripts: () => ({ clearTranscripts: record('clear') }),
}));
mock.module('../../src/components/Sidebar/SidebarProvider', () => ({ useSidebar: () => ({
  refetchMeetings: async () => { calls.push('refetch'); },
  setCurrentMeeting: ({ id, title }: any) => { calls.push(`current ${id} ${title}`); },
  setIsMeetingActive: record('active'),
}) }));
mock.module('../../src/lib/enhancement-preferences', () => ({
  startAutoEnhancement: async (...args: unknown[]) => { record('enhance')(...args); return autoEnhanced; },
  refineSpeakersAfterRecording: async (id: string) => { record('refine')(id); return false; },
}));
mock.module('../../src/lib/summary-language-preferences', () => ({
  applyPinnedSummaryLanguageToMeeting: async () => pinned,
  detectAndCacheSummaryLanguage: async (id: string, texts: string[]) => { record('detect')(id, texts.join('|')); },
}));
mock.module('../../src/services/indexedDBService', () => ({
  indexedDBService: { markMeetingSaved: async (id: string) => { record('mark')(id); } },
}));
mock.module('../../src/services/storageService', () => ({ storageService: { getMeeting: async () => {
  if (meetingError) throw meetingError;
  return { id: 'meeting-a', title: 'Standup', transcripts: [{ text: 'one' }, { text: 'two' }] };
} } }));

const { RecordingPostProcessingProvider } = await import('../../src/contexts/RecordingPostProcessingProvider');

const stopped = {
  meeting_id: 'meeting-a', meeting_name: 'Standup', folder_path: '/recordings/Standup',
  saved: true, segment_count: 2, save_error: null, transcript_warning: null,
};
let view: ReactTestRenderer;
const element = () => <RecordingPostProcessingProvider>Page</RecordingPostProcessingProvider>;
const emit = (name: string, payload: unknown = {}) =>
  act(async () => { await handlers.get(name)!({ payload }); });
const goTo = (path: string) => act(async () => { pathname = path; view.update(element()); });
const stop = async (payload: object = {}) => {
  await emit('recording-shutdown-progress', { stage: 'stopping_audio' });
  await emit('recording-stopped', { ...stopped, ...payload });
};
const afterDelay = () => act(async () => { jest.advanceTimersByTime(2000); });

beforeEach(async () => {
  jest.useFakeTimers();
  calls = []; toasts = []; pathname = '/'; pinned = null; autoEnhanced = false; meetingError = null;
  await act(async () => { view = create(element()); });
});
afterEach(async () => {
  await act(async () => { view.unmount(); });
  jest.useRealTimers();
  expect(handlers.size).toBe(0);
});

test('a saved recording is prepared, reported, and opened', async () => {
  await stop();
  expect(calls).toContain('mark meeting-a');
  expect(calls).toContain('detect meeting-a one|two');
  expect(calls).toContain('enhance meeting-a /recordings/Standup');
  expect(calls).toContain('refine meeting-a');
  expect(calls).toContain('current meeting-a Standup');
  expect(toasts.map(({ kind, options }) => [kind, options.description])).toEqual([['success', '2 transcript segments saved.']]);
  expect(calls.some(call => call.startsWith('push'))).toBe(false);
  await afterDelay();
  expect(calls).toContain('push /meeting-details?id=meeting-a&source=recording');
  expect(calls.at(-1)).toBe('clear');
});

test('a pinned language and auto enhance replace detection and speaker refinement', async () => {
  pinned = 'fr';
  autoEnhanced = true;
  await stop();
  expect(calls.some(call => /^(detect|refine)/.test(call))).toBe(false);
});

test('a saved recording keeps its incomplete transcript warning', async () => {
  await stop({ transcript_warning: 'The end may be missing.' });
  expect(toasts).toHaveLength(1);
  expect(toasts[0]).toMatchObject({ kind: 'warning', options: { description: 'The end may be missing.' } });
});

test('a failed save reports the error and keeps the recovery copy', async () => {
  await stop({ saved: false, save_error: 'Disk full' });
  await afterDelay();
  expect(toasts).toHaveLength(1);
  expect(toasts[0]).toMatchObject({ kind: 'error', options: { description: 'Disk full' } });
  expect(calls).toEqual(['active false']);
});

test('a recording that is not meant to be saved does not claim success', async () => {
  await stop({ saved: false });
  await afterDelay();
  expect(toasts).toEqual([]);
  expect(calls).toEqual(['active false']);
});

test('an unreadable meeting is still reported as saved and opened', async () => {
  meetingError = new Error('Speaker store is locked');
  await stop();
  await afterDelay();
  expect(toasts.map(({ kind }) => kind)).toEqual(['success']);
  expect(calls).toContain('push /meeting-details?id=meeting-a&source=recording');
});

test('a new recording cancels navigation and keeps its own transcript', async () => {
  await stop();
  await emit('recording-started', { meeting_id: 'meeting-b' });
  await afterDelay();
  expect(calls.some(call => call.startsWith('push') || call === 'clear')).toBe(false);
});

test('a user who left the page during the stop is not moved', async () => {
  await emit('recording-shutdown-progress', { stage: 'stopping_audio' });
  await goTo('/settings');
  await emit('recording-stopped', stopped);
  await afterDelay();
  expect(calls.some(call => call.startsWith('push'))).toBe(false);
  expect(toasts[0].options.action.label).toBe('View Meeting');
});

test('a stop from another page opens the meeting', async () => {
  await goTo('/settings');
  await stop();
  await afterDelay();
  expect(calls).toContain('push /meeting-details?id=meeting-a&source=recording');
});
