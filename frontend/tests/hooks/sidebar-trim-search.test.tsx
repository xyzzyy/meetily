import { afterAll, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

// Bun shares module mocks between test files; restore application modules after this suite.
const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const handlers = new Map<string, (event: any) => void>();
let saved = [{ id: 'meeting', title: 'Meeting', matchContext: 'removed words', timestamp: '00:00' }];
const invoke = mock(async (command: string, _args?: unknown): Promise<any> =>
  command === 'api_search_transcripts' ? saved : []);
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async (name: string, handler: any) => {
  handlers.set(name, handler);
  return () => handlers.delete(name);
} }));
mock.module('next/navigation', () => ({ usePathname: () => '/meeting-details', useRouter: () => ({}) }));
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: false }) }));
const { SidebarProvider, useSidebar } = await import('../../src/components/Sidebar/SidebarProvider');
const originalDocument = (globalThis as any).document;
(globalThis as any).document = { visibilityState: 'hidden', addEventListener() {}, removeEventListener() {} };
afterAll(() => {
  (globalThis as any).document = originalDocument;
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
});

let sidebar: ReturnType<typeof useSidebar>;
function Probe() { sidebar = useSidebar(); return null; }

test('a trim drops cached matches and searches the new transcript', async () => {
  await act(async () => { create(<SidebarProvider><Probe /></SidebarProvider>); });
  await act(async () => { await sidebar.searchTranscripts('words'); });
  expect(sidebar.searchResults).toEqual(saved);

  saved = [];
  await act(async () => handlers.get('recording-trimmed')!({ payload: { meeting_id: 'meeting' } }));
  expect(sidebar.searchResults).toEqual([]);
  expect(invoke.mock.calls.filter(([command]) => command === 'api_search_transcripts')).toHaveLength(2);
});
