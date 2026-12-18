import { useState, useEffect } from 'react';
import { fetchAudioDevices } from '@/lib/audioDevices';

const unavailable = { hasMicrophone: false, hasSystemAudio: false };

export function usePermissionCheck() {
  const [status, setStatus] = useState({ ...unavailable, isChecking: true });

  const checkPermissions = async () => {
    setStatus(prev => ({ ...prev, isChecking: true }));

    try {
      const devices = await fetchAudioDevices();
      const hasMicrophone = devices.some(d => d.device_type === 'Input');
      const hasSystemAudio = devices.some(d => d.device_type === 'Output');
      setStatus({ hasMicrophone, hasSystemAudio, isChecking: false });
    } catch (error) {
      console.error('Failed to check audio permissions:', error);
      setStatus({ ...unavailable, isChecking: false });
    }
  };

  // Check permissions on mount
  useEffect(() => {
    checkPermissions();
  }, []);

  return { ...status, checkPermissions };
}
