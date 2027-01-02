import React from 'react';
import { afterAll, beforeAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const hadWindow = 'window' in globalThis;
const previousWindow = (globalThis as { window?: unknown }).window;
beforeAll(() => {
  if (!hadWindow) (globalThis as { window?: unknown }).window = {};
});
afterAll(() => {
  if (hadWindow) (globalThis as { window?: unknown }).window = previousWindow;
  else delete (globalThis as { window?: unknown }).window;
});

const route = { pathname: '/meeting-details', search: 'id=meeting-a' };
const sidebar = {
  currentMeeting: { id: 'meeting-b', title: 'Meeting B' },
  setCurrentMeeting: () => {},
  isCollapsed: false,
  doodlePath: null,
  doodleDate: null,
  toggleCollapse: () => {},
  handleRecordingToggle: () => {},
  searchTranscripts: async () => {},
  searchResults: [],
  isSearching: false,
  meetings: [
    { id: 'intro-call', title: '+ New Call' },
    { id: 'meeting-a', title: 'Meeting A' },
    { id: 'meeting-b', title: 'Meeting B' },
    { id: 'noteA', title: 'Note A' },
    { id: 'noteB', title: 'Note B' },
  ],
  setMeetings: () => {},
};

const passthrough = ({ children }: { children?: React.ReactNode }) => <>{children}</>;

mock.module('next/navigation', () => ({
  useRouter: () => ({ push: () => {} }),
  usePathname: () => route.pathname,
  useSearchParams: () => new URLSearchParams(route.search),
}));
mock.module('../../src/components/Sidebar/SidebarProvider', () => ({ useSidebar: () => sidebar }));
mock.module('../../src/components/ConfirmationModel/confirmation-modal', () => ({ ConfirmationModal: () => null }));
mock.module('@tauri-apps/api/core', () => ({ invoke: async () => null }));
mock.module('@/components/ui/tooltip', () => ({
  Tooltip: passthrough, TooltipContent: passthrough, TooltipProvider: passthrough, TooltipTrigger: passthrough,
}));
mock.module('sonner', () => ({ toast: { success: () => {}, error: () => {} } }));
mock.module('@/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: false }) }));
mock.module('@/contexts/ImportDialogContext', () => ({ useImportDialog: () => ({ openImportDialog: () => {} }) }));
mock.module('@/contexts/ConfigContext', () => ({ useConfig: () => ({ betaFeatures: { importAndRetranscribe: false } }) }));
mock.module('@/components/ui/dialog', () => ({
  Dialog: () => null, DialogContent: passthrough, DialogFooter: passthrough, DialogTitle: passthrough,
}));
mock.module('@/components/ui/visually-hidden', () => ({ VisuallyHidden: passthrough }));
mock.module('../../src/components/Logo', () => ({ default: () => null }));
mock.module('../../src/components/ui/input-group', () => ({
  InputGroup: passthrough, InputGroupAddon: passthrough, InputGroupButton: () => null, InputGroupInput: () => null,
}));

const { default: Sidebar } = await import('../../src/components/Sidebar');

function buttonAriaCurrent(view: ReactTestRenderer, label: string): string | undefined {
  const button = view.root.findAllByType('button').find(node =>
    node.findAllByType('span').some(span => span.children.join('') === label),
  );
  if (!button) throw new Error(`Button not found: ${label}`);
  return button.props['aria-current'];
}

function renderSidebar() {
  let view!: ReactTestRenderer;
  act(() => { view = create(<Sidebar />); });
  return view;
}

test('does not mark another meeting as current when the route id differs', () => {
  route.pathname = '/meeting-details';
  route.search = 'id=meeting-a';
  sidebar.currentMeeting = { id: 'meeting-b', title: 'Meeting B' };
  const view = renderSidebar();
  expect(buttonAriaCurrent(view, 'Meeting B')).toBeUndefined();
  expect(buttonAriaCurrent(view, 'Meeting A')).toBeUndefined();
  act(() => view.unmount());
});

test('marks a meeting as current only when both selection and route id match', () => {
  route.pathname = '/meeting-details';
  route.search = 'id=meeting-a';
  sidebar.currentMeeting = { id: 'meeting-a', title: 'Meeting A' };
  const view = renderSidebar();
  expect(buttonAriaCurrent(view, 'Meeting A')).toBe('page');
  expect(buttonAriaCurrent(view, 'Meeting B')).toBeUndefined();
  act(() => view.unmount());
});

test('marks a note as current only when both selection and note route id match', () => {
  route.pathname = '/notes/noteB';
  route.search = '';
  sidebar.currentMeeting = { id: 'noteA', title: 'Note A' };
  const view = renderSidebar();
  expect(buttonAriaCurrent(view, 'Note A')).toBeUndefined();
  expect(buttonAriaCurrent(view, 'Note B')).toBeUndefined();
  act(() => view.unmount());

  route.pathname = '/notes/noteA';
  const matched = renderSidebar();
  expect(buttonAriaCurrent(matched, 'Note A')).toBe('page');
  expect(buttonAriaCurrent(matched, 'Note B')).toBeUndefined();
  act(() => matched.unmount());
});
