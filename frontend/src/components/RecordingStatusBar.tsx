'use client';

import { motion } from 'framer-motion';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { useEffect, useState } from 'react';

interface RecordingStatusBarProps {
  isPaused?: boolean;
}

export const RecordingStatusBar: React.FC<RecordingStatusBarProps> = ({ isPaused = false }) => {
  // Get recording duration from backend-synced context (in seconds)
  const { activeDuration, isRecording } = useRecordingState();

  // Display state synced from backend, incremented locally every 1s while active
  const [displaySeconds, setDisplaySeconds] = useState(() =>
    activeDuration !== null ? Math.floor(activeDuration) : 0
  );

  // Sync with backend duration when it changes (handles start/pause/resume/refresh/drift-sync)
  useEffect(() => {
    if (activeDuration !== null) {
      setDisplaySeconds(Math.floor(activeDuration));
    }
  }, [activeDuration]);

  // Tick locally every second while actively recording so only this status bar re-renders
  useEffect(() => {
    if (!isRecording || isPaused) return;
    const interval = setInterval(() => {
      setDisplaySeconds((prev) => prev + 1);
    }, 1000);
    return () => clearInterval(interval);
  }, [isRecording, isPaused]);

  const formatDuration = (seconds: number): string => {
    const mins = Math.floor(seconds / 60);
    const secs = seconds % 60;
    return `${mins.toString().padStart(2, '0')}:${secs.toString().padStart(2, '0')}`;
  };

  return (
    <motion.div
      initial={{ opacity: 0, y: -10 }}
      animate={{ opacity: 1, y: 0 }}
      exit={{ opacity: 0, y: -10 }}
      transition={{ duration: 0.2 }}
      className="flex items-center gap-2 px-3 py-2 bg-gray-50 dark:bg-ink-800/50 rounded-lg mb-2"
    >
      <div className={`w-2 h-2 rounded-full ${isPaused ? 'bg-orange-500' : 'bg-red-500 animate-pulse'}`} />
      <span className={`text-sm ${isPaused ? 'text-orange-700 dark:text-orange-300' : 'text-gray-700 dark:text-ink-200'}`}>
        {isPaused ? 'Paused' : 'Recording'} • {formatDuration(displaySeconds)}
      </span>
    </motion.div>
  );
};
