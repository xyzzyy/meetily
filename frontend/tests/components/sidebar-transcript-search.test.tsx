import { afterAll, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalNavigation = { ...await import('next/navigation') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('next/navigation', () => originalNavigation);
});

const answers = new Map<string, (results: unknown[]) => void>();
mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke: async (command: string, args?: { query: string }) => {
    if (command === 'api_search_transcripts') {
      return new Promise(resolve => answers.set(args!.query, resolve));
    }
    return command === 'api_get_meetings' ? [] : null;
  },
}));
mock.module('next/navigation', () => ({ usePathname: () => '/', useRouter: () => ({}) }));
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: false }) }));
(globalThis as any).document ??= { visibilityState: 'hidden', addEventListener() {}, removeEventListener() {} };

const { SidebarProvider, useSidebar } = await import('../../src/components/Sidebar/SidebarProvider');

test('only the newest transcript search publishes its results', async () => {
  let sidebar!: ReturnType<typeof useSidebar>;
  function Probe() { sidebar = useSidebar(); return null; }
  await act(async () => { create(<SidebarProvider><Probe /></SidebarProvider>); });
  const ids = () => sidebar.searchResults.map(result => result.id);

  // The older search finishes last.
  await act(async () => { void sidebar.searchTranscripts('bud'); void sidebar.searchTranscripts('budget'); });
  await act(async () => answers.get('budget')!([{ id: 'new' }]));
  await act(async () => answers.get('bud')!([{ id: 'old' }]));
  expect(ids()).toEqual(['new']);

  // A search that is still running when the box is cleared.
  await act(async () => { void sidebar.searchTranscripts('plan'); });
  await act(async () => { await sidebar.searchTranscripts(''); });
  await act(async () => answers.get('plan')!([{ id: 'late' }]));
  expect(ids()).toEqual([]);
  expect(sidebar.isSearching).toBe(false);
});
