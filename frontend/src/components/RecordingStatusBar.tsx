'use client';

import { motion } from 'framer-motion';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { activeSeconds } from '@/lib/active-clock';
import { useEffect, useReducer } from 'react';

interface RecordingStatusBarProps {
  isPaused?: boolean;
}

export const RecordingStatusBar: React.FC<RecordingStatusBarProps> = ({ isPaused = false }) => {
  const { activeClock } = useRecordingState();
  const seconds = Math.floor(activeSeconds(activeClock));

  // Render only this bar again so that it reads the clock. Four ticks per second
  // keep timer drift from skipping a displayed second.
  const [, tick] = useReducer((count: number) => count + 1, 0);
  const running = activeClock?.running ?? false;
  useEffect(() => {
    if (!running) return;
    const interval = setInterval(tick, 250);
    return () => clearInterval(interval);
  }, [running]);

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
        {isPaused ? 'Paused' : 'Recording'} • {formatDuration(seconds)}
      </span>
    </motion.div>
  );
};
