import { afterAll, expect, mock, test } from 'bun:test';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalNavigation = { ...await import('next/navigation') };
const originalSonner = { ...await import('sonner') };
const originalDynamic = { ...await import('next/dynamic') };
const originalSidebar = { ...await import('../../src/components/Sidebar/SidebarProvider') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
const originalRecording = { ...await import('../../src/contexts/RecordingStateContext') };
const originalRecovery = { ...await import('../../src/hooks/useTranscriptRecovery') };
const originalPermissions = { ...await import('../../src/hooks/usePermissionCheck') };
const originalModal = { ...await import('../../src/hooks/useModalState') };
const originalRecordingStart = { ...await import('../../src/hooks/useRecordingStart') };
const originalIndexedDb = { ...await import('../../src/services/indexedDBService') };
const originalRecordingControls = { ...await import('../../src/components/RecordingControls') };
const originalStatusOverlays = { ...await import('../../src/app/_components/StatusOverlays') };
const originalTranscriptPanel = { ...await import('../../src/app/_components/TranscriptPanel') };

afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('next/navigation', () => originalNavigation);
  mock.module('sonner', () => originalSonner);
  mock.module('next/dynamic', () => originalDynamic);
  mock.module('../../src/components/Sidebar/SidebarProvider', () => originalSidebar);
  mock.module('../../src/contexts/ConfigContext', () => originalConfig);
  mock.module('../../src/contexts/RecordingStateContext', () => originalRecording);
  mock.module('../../src/hooks/useTranscriptRecovery', () => originalRecovery);
  mock.module('../../src/hooks/usePermissionCheck', () => originalPermissions);
  mock.module('../../src/hooks/useModalState', () => originalModal);
  mock.module('../../src/hooks/useRecordingStart', () => originalRecordingStart);
  mock.module('../../src/services/indexedDBService', () => originalIndexedDb);
  mock.module('../../src/components/RecordingControls', () => originalRecordingControls);
  mock.module('../../src/app/_components/StatusOverlays', () => originalStatusOverlays);
  mock.module('../../src/app/_components/TranscriptPanel', () => originalTranscriptPanel);
});

const meeting = {
  meetingId: 'interrupted-1', title: 'Interrupted standup', startTime: 1,
  lastUpdated: 2, transcriptCount: 1, savedToSQLite: false,
};
const push = mock(() => {});
const success = mock(() => {});
const error = mock(() => {});
const recoverMeeting = mock(async () => ({
  success: true, meetingId: 'saved-1', audioRecoveryStatus: { status: 'none' },
}));
const recoverableMeetings = [meeting];
const refetchMeetings = mock(async () => {});
const dynamicProps: Record<number, any> = {};
let dynamicIndex = 0;

mock.module('next/navigation', () => ({ useRouter: () => ({ push }) }));
mock.module('sonner', () => ({ toast: { success, error } }));
mock.module('next/dynamic', () => ({
  default: () => {
    const index = dynamicIndex++;
    return (props: any) => { dynamicProps[index] = props; return null; };
  },
}));
mock.module('../../src/components/Sidebar/SidebarProvider', () => ({
  useSidebar: () => ({ setIsMeetingActive() {}, isCollapsed: false, refetchMeetings }),
}));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({ transcriptModelConfig: {} }) }));
mock.module('../../src/contexts/RecordingStateContext', () => ({
  RecordingStatus: { IDLE: 'idle', STOPPING: 'stopping', PROCESSING_TRANSCRIPTS: 'processing', SAVING: 'saving' },
  useRecordingState: () => ({ isRecording: false, status: 'idle', isStopping: false, isProcessing: false }),
}));
mock.module('../../src/hooks/useTranscriptRecovery', () => ({
  useTranscriptRecovery: () => ({
    recoverableMeetings,
    checkForRecoverableTranscripts: async () => {},
    recoverMeeting,
    loadMeetingTranscripts: async () => [],
    deleteRecoverableMeeting: async () => {},
  }),
}));
mock.module('../../src/hooks/usePermissionCheck', () => ({ usePermissionCheck: () => ({ hasMicrophone: false }) }));
mock.module('../../src/hooks/useModalState', () => ({
  useModalState: () => ({ modals: {}, messages: {}, showModal() {}, hideModal() {} }),
}));
mock.module('../../src/hooks/useRecordingStart', () => ({ useRecordingStart: () => ({ handleRecordingStart() {} }) }));
mock.module('../../src/services/indexedDBService', () => ({
  indexedDBService: { deleteOldMeetings: async () => {}, deleteSavedMeetings: async () => {} },
}));
mock.module('../../src/components/RecordingControls', () => ({ RecordingControls: () => null }));
mock.module('../../src/app/_components/StatusOverlays', () => ({ StatusOverlays: () => null }));
mock.module('../../src/app/_components/TranscriptPanel', () => ({ TranscriptPanel: () => null }));

const { default: Home } = await import('../../src/app/page');

const store = new Map<string, string>();
(globalThis as any).sessionStorage = {
  getItem: (key: string) => store.get(key) ?? null,
  setItem: (key: string, value: string) => { store.set(key, value); },
  removeItem: (key: string) => { store.delete(key); },
};

test('recovering the last interrupted meeting clears the session dialog flag', async () => {
  store.clear();
  const originalSetTimeout = globalThis.setTimeout;
  globalThis.setTimeout = ((callback: (...args: any[]) => void, delay?: number, ...args: any[]) =>
    delay === 2000 ? 0 : originalSetTimeout(callback, delay, ...args)) as typeof setTimeout;
  let renderer: ReactTestRenderer | undefined;
  try {
    await act(async () => { renderer = create(React.createElement(Home)); });
    await act(async () => { await new Promise(resolve => setImmediate(resolve)); });
    expect(store.get('recovery_dialog_shown')).toBe('true');
    const recoveryProps = dynamicProps[1];
    expect(recoveryProps).toBeDefined();
    await act(async () => { await recoveryProps.onRecover(meeting.meetingId); });
    expect(recoverMeeting).toHaveBeenCalledWith(meeting.meetingId);
    expect(sessionStorage.getItem('recovery_dialog_shown')).toBeNull();
  } finally {
    globalThis.setTimeout = originalSetTimeout;
    if (renderer) await act(async () => renderer!.unmount());
  }
});
