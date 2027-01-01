import { useState, useEffect } from 'react';

// Extend Window type to include Tauri internals
declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export function useIsLinux(): boolean {
  const [isLinux, setIsLinux] = useState(() => {
    if (typeof navigator === 'undefined') return false;
    const agent = navigator.userAgent.toLowerCase();
    return !agent.includes('mac') && !agent.includes('win') && agent.includes('linux');
  });

  useEffect(() => {
    if (!window.__TAURI_INTERNALS__) return;
    import('@tauri-apps/plugin-os')
      .then(({ platform }) => {
        const os = platform();
        setIsLinux(os === 'linux' || os === 'android');
      })
      .catch(error => console.warn('Using browser platform detection:', error));
  }, []);

  return isLinux;
}

export function useIsMac(): boolean {
  const [isMac, setIsMac] = useState(false);
  useEffect(() => {
    import('@tauri-apps/plugin-os')
      .then(({ platform }) => setIsMac(platform() === 'macos'))
      .catch(() => setIsMac(navigator.userAgent.includes('Mac')));
  }, []);
  return isMac;
}
