'use client';

import { useTauriEvent } from '@/hooks/useTauriEvent';
import { useRecordingStop } from '@/hooks/useRecordingStop';

// Stops from the tray, shortcuts, and overlay also need to save and navigate.
const noop = () => {};

export function RecordingPostProcessingProvider({ children }: { children: React.ReactNode }) {
  const { handleRecordingStop } = useRecordingStop(noop, noop);
  useTauriEvent<boolean>('recording-stop-complete', ({ payload }) => {
    void handleRecordingStop(payload);
  });
  return <>{children}</>;
}
