import React from 'react';
import { cn } from '@/lib/utils';

type SettingsStatusBadgeTone = 'beta' | 'local';

const toneClassName: Record<SettingsStatusBadgeTone, string> = {
  beta: 'bg-yellow-100 dark:bg-yellow-500/15 text-yellow-800 dark:text-yellow-200',
  local: 'bg-blue-100 dark:bg-blue-500/15 text-blue-800 dark:text-blue-200',
};

interface SettingsStatusBadgeProps {
  tone: SettingsStatusBadgeTone;
  children: React.ReactNode;
}

export function SettingsStatusBadge({ tone, children }: SettingsStatusBadgeProps) {
  return (
    <span className={cn('inline-flex items-center rounded-full px-2 py-0.5 text-xs font-medium', toneClassName[tone])}>
      {children}
    </span>
  );
}
