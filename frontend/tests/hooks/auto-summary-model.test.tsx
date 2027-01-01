import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalToast = { ...await import('sonner') };
const originalNavigation = { ...await import('next/navigation') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
const originalEnhancement = { ...await import('../../src/lib/enhancement-preferences') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('sonner', () => originalToast);
  mock.module('next/navigation', () => originalNavigation);
  mock.module('../../src/contexts/ConfigContext', () => originalConfig);
  mock.module('../../src/lib/enhancement-preferences', () => originalEnhancement);
});

mock.module('next/navigation', () => ({
  usePathname: () => '/meeting-details', useRouter: () => ({}),
  useSearchParams: () => new URLSearchParams({ id: 'meeting-a', source: 'recording' }),
}));
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: false }) }));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({ isAutoSummary: true }) }));
mock.module('../../src/lib/enhancement-preferences', () => ({ waitForAutoEnhancement: async () => {} }));
mock.module('@tauri-apps/plugin-dialog', () => ({ confirm: async () => false }));
const notices: { kind: string; message: unknown; options?: unknown }[] = [];
mock.module('sonner', () => ({ toast: {
  info: (message: unknown, options?: unknown) => notices.push({ kind: 'info', message, options }),
  error: (message: unknown, options?: unknown) => notices.push({ kind: 'error', message, options }),
  success: (message: unknown, options?: unknown) => notices.push({ kind: 'success', message, options }),
  warning: (message: unknown, options?: unknown) => notices.push({ kind: 'warning', message, options }),
} }));

const metadata = { id: 'meeting-a', title: 'Synthetic meeting', created_at: '2026-09-01', updated_at: '2026-09-01' };
const transcriptPage = {
  transcripts: [{ id: 'transcript', text: 'Synthetic transcript', timestamp: '00:00' }], total_count: 1, has_more: false,
};
let configuredModel: string | null;
let ollamaModels: { name: string }[];
const invoke = mock(async (command: string, _args?: Record<string, unknown>): Promise<unknown> => {
  if (command === 'api_get_meetings') return [];
  if (command === 'doodle_sync') return null;
  if (command === 'api_get_summary') {
    return { meeting_id: 'meeting-a', status: 'idle', start: null, end: null, data: null, error: null, meetingName: null };
  }
  if (command === 'api_get_meeting_metadata') return metadata;
  if (command === 'api_get_meeting_transcripts') return transcriptPage;
  if (command === 'api_get_model_config') return configuredModel ? { model: configuredModel } : null;
  if (command === 'get_ollama_models') return ollamaModels;
  if (command === 'api_save_model_config') return null;
  throw new Error(`Unexpected command: ${command}`);
});
mock.module('@tauri-apps/api/core', () => ({ ...originalCore, invoke }));
mock.module('../../src/lib/summary-language-preferences', () => ({
  readCachedDetectedSummaryLanguage: async () => null,
  detectAndCacheSummaryLanguage: async () => ({ language: 'en' }),
  readMeetingSummaryLanguage: async () => ({ language: 'en', storage: 'metadata' }),
}));

let pageProps: Record<string, unknown> | undefined;
function PageContentStub(props: Record<string, unknown>) {
  pageProps = props;
  return null;
}
mock.module('../../src/app/meeting-details/page-content', () => ({ default: PageContentStub }));
const { SidebarProvider } = await import('../../src/components/Sidebar/SidebarProvider');
const { default: MeetingDetails } = await import('../../src/app/meeting-details/page');

let renderer: ReactTestRenderer | undefined;
const originalDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
beforeEach(() => {
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
  });
  configuredModel = null;
  ollamaModels = [{ name: 'gemma3:1b' }];
  pageProps = undefined;
  invoke.mockClear();
  notices.length = 0;
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  if (originalDocument) Object.defineProperty(globalThis, 'document', originalDocument);
  else Reflect.deleteProperty(globalThis, 'document');
});

async function showAndSettle() {
  await act(async () => { renderer = create(<SidebarProvider><MeetingDetails /></SidebarProvider>); });
  for (let i = 0; i < 6; i += 1) {
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  }
}

describe('auto summary model selection', () => {
  test('does not save gemma3:1b when no model is configured', async () => {
    await showAndSettle();
    expect(invoke.mock.calls.some(([command]) => command === 'api_save_model_config')).toBe(false);
    expect(pageProps?.shouldAutoGenerate).toBe(false);
    expect(notices.some(notice => notice.kind === 'info'
      && notice.message === 'Choose a summary model to generate a summary')).toBe(true);
  });

  test('starts auto summary with the configured model', async () => {
    configuredModel = 'existing-model';
    await showAndSettle();
    expect(invoke.mock.calls.some(([command]) => command === 'api_save_model_config')).toBe(false);
    expect(pageProps?.shouldAutoGenerate).toBe(true);
    expect(notices).toEqual([]);
  });
});
