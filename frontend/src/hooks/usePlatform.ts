import { useState } from 'react';

export type Platform = 'macos' | 'windows' | 'linux' | 'unknown';

function detectPlatformFromUserAgent(): Platform {
  if (typeof navigator === 'undefined') return 'unknown';

  const userAgent = navigator.userAgent.toLowerCase();
  if (userAgent.includes('mac')) return 'macos';
  if (userAgent.includes('win')) return 'windows';
  if (userAgent.includes('linux')) return 'linux';
  return 'unknown';
}

export function usePlatform(): Platform {
  const [currentPlatform] = useState<Platform>(() => detectPlatformFromUserAgent());
  return currentPlatform;
}

export function useIsLinux(): boolean {
  return usePlatform() === 'linux';
}
