'use client';

import { useRecordingStop } from '@/hooks/useRecordingStop';

/** Finish every stopped recording here, so that each stop is handled once on any page. */
export function RecordingPostProcessingProvider({ children }: { children: React.ReactNode }) {
  useRecordingStop();
  return <>{children}</>;
}
