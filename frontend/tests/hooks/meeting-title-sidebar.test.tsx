import { afterAll, expect, mock, test } from 'bun:test';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalSidebar = { ...await import('../../src/components/Sidebar/SidebarProvider') };
let sidebarMeetings = [{ id: 'meeting-1', title: 'Older list title' }];
const setMeetings = mock(() => {});
const setCurrentMeeting = mock(() => {});
mock.module('../../src/components/Sidebar/SidebarProvider', () => ({
  useSidebar: () => ({ setCurrentMeeting, setMeetings, meetings: sidebarMeetings }),
}));
afterAll(() => {
  mock.module('../../src/components/Sidebar/SidebarProvider', () => originalSidebar);
});

const { useMeetingData } = await import('../../src/hooks/meeting-details/useMeetingData');

function View({ meeting }: { meeting: any }) {
  const data = useMeetingData({ meeting, summaryData: null });
  return React.createElement('output', null, data.meetingTitle);
}

test('follows a later sidebar rename without replacing the title with an older list', async () => {
  const meeting = { id: 'meeting-1', title: 'Current meeting title', transcripts: [] };
  let renderer: ReactTestRenderer | undefined;
  await act(async () => { renderer = create(React.createElement(View, { meeting })); });
  expect(JSON.stringify(renderer!.toJSON())).toContain('Current meeting title');
  expect(JSON.stringify(renderer!.toJSON())).not.toContain('Older list title');

  sidebarMeetings = [{ id: 'meeting-1', title: 'Renamed in sidebar' }];
  await act(async () => { renderer!.update(React.createElement(View, { meeting })); });
  expect(JSON.stringify(renderer!.toJSON())).toContain('Renamed in sidebar');
  await act(async () => { renderer!.unmount(); });
});
