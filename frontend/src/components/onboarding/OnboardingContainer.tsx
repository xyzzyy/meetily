import React from 'react';
import { ProgressIndicator } from './shared/ProgressIndicator';
import { useOnboarding } from '@/contexts/OnboardingContext';
import type { OnboardingContainerProps } from '@/types/onboarding';

export function OnboardingContainer({
  title,
  description,
  children,
  step,
  totalSteps = 5,
  hideProgress = false,
}: OnboardingContainerProps) {
  const { goToStep } = useOnboarding();

  return (
    <div className="fixed inset-0 bg-gray-50 dark:bg-ink-950 flex items-center justify-center z-50 overflow-hidden">
      <div className="w-full max-w-2xl h-full max-h-screen flex flex-col px-6 py-6">
        {step && !hideProgress && (
          <div className="mb-2 relative flex-shrink-0">
            <ProgressIndicator current={step} total={totalSteps} onStepClick={goToStep} />
          </div>
        )}

        <div className="mb-4 text-center space-y-3 flex-shrink-0">
          <h1 className="text-4xl font-semibold text-gray-900 dark:text-ink-100 animate-fade-in-up">{title}</h1>
          {description && (
            <p className="text-base text-gray-600 dark:text-ink-300 max-w-md mx-auto animate-fade-in-up delay-75">
              {description}
            </p>
          )}
        </div>

        <div className="flex-1 overflow-y-auto pr-2">
          <div className="space-y-6">{children}</div>
        </div>
      </div>
    </div>
  );
}
