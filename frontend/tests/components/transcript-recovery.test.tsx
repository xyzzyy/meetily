import React from 'react';
import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originalDialog = { ...await import('@tauri-apps/plugin-dialog') };
const confirmMock = mock(async (_message: string, _options?: unknown) => false);
mock.module('@tauri-apps/plugin-dialog', () => ({ ...originalDialog, confirm: confirmMock }));

const passthrough = ({ children }: any) => <div>{children}</div>;
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, children }: any) => (open ? <div>{children}</div> : null),
  DialogContent: passthrough,
  DialogDescription: passthrough,
  DialogFooter: passthrough,
  DialogHeader: passthrough,
  DialogTitle: passthrough,
}));
mock.module('../../src/components/ui/button', () => ({
  Button: ({ children, ...props }: any) => <button {...props}>{children}</button>,
}));
mock.module('../../src/components/ui/scroll-area', () => ({ ScrollArea: passthrough }));
mock.module('../../src/components/ui/alert', () => ({ Alert: passthrough, AlertDescription: passthrough }));

const { TranscriptRecovery } = await import('../../src/components/TranscriptRecovery/TranscriptRecovery');

let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  confirmMock.mockClear();
  confirmMock.mockResolvedValue(false);
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});
afterAll(() => {
  mock.module('@tauri-apps/plugin-dialog', () => originalDialog);
});

const meeting = {
  meetingId: 'interrupted-1',
  title: 'Interrupted standup',
  startTime: Date.now() - 60_000,
  lastUpdated: Date.now() - 30_000,
  transcriptCount: 1,
  savedToSQLite: false,
};

function findDeleteButton(root: ReactTestRenderer['root']) {
  return root.findAllByType('button').find(button =>
    button.props.variant === 'destructive'
  )!;
}

test('cancelling Tauri confirm dialog does not delete the interrupted meeting', async () => {
  const onDelete = mock(async () => {});
  const originalWindowConfirm = (globalThis as any).confirm;
  (globalThis as any).confirm = () => {
    throw new Error('window.confirm must not be used');
  };
  try {
    await act(async () => {
      renderer = create(
        <TranscriptRecovery
          isOpen
          onClose={() => {}}
          recoverableMeetings={[meeting]}
          onRecover={async () => ({})}
          onDelete={onDelete}
          onLoadPreview={async () => [{ meetingId: meeting.meetingId, text: 'Hello', timestamp: '2026-10-01T10:00:00Z', confidence: 0.9, sequenceId: 1, storedAt: Date.now() }]}
        />
      );
    });
    const deleteButton = findDeleteButton(renderer!.root);
    await act(async () => { await deleteButton.props.onClick(); });
    expect(confirmMock).toHaveBeenCalledTimes(1);
    expect(onDelete).not.toHaveBeenCalled();

    confirmMock.mockResolvedValue(true);
    await act(async () => { await deleteButton.props.onClick(); });
    expect(confirmMock).toHaveBeenCalledTimes(2);
    expect(onDelete).toHaveBeenCalledWith(meeting.meetingId);
  } finally {
    (globalThis as any).confirm = originalWindowConfirm;
  }
});
