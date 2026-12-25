'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { PermissionStatus, OnboardingPermissions } from '@/types/onboarding';
import { resolveOnboardingSummaryModelStatus } from '@/lib/onboarding-summary-model';
import type { ParakeetDownloadProgressEvent } from '@/lib/parakeet';
import { useTauriEvent } from '@/hooks/useTauriEvent';

const PARAKEET_MODEL = 'parakeet-tdt-0.6b-v3-int8';

interface OnboardingStatus {
  version: string;
  completed: boolean;
  current_step: number;
  model_status: {
    parakeet: string;
    summary: string;
    selected_summary_model?: string;
  };
  last_updated: string;
}

interface OnboardingContextType {
  currentStep: number;
  parakeetDownloaded: boolean;
  summaryModelDownloaded: boolean;
  selectedSummaryModel: string;
  recommendedSummaryModel: string;
  permissions: OnboardingPermissions;
  goToStep: (step: number) => void;
  goNext: () => void;
  goPrevious: () => void;
  setParakeetDownloaded: (value: boolean) => void;
  setSummaryModelDownloaded: (value: boolean) => void;
  setPermissionStatus: (permission: keyof OnboardingPermissions, status: PermissionStatus) => void;
  /** @deprecated Unused; kept until PermissionsStep drops its reference. */
  setPermissionsSkipped: (skipped: boolean) => void;
  completeOnboarding: () => Promise<void>;
  startBackgroundDownloads: (options: StartBackgroundDownloadsOptions) => Promise<void>;
}

interface StartBackgroundDownloadsOptions {
  includeParakeet: boolean;
  includeSummary: boolean;
  summaryModel?: string;
}

const OnboardingContext = createContext<OnboardingContextType | undefined>(undefined);

const noop = () => {};

export function OnboardingProvider({ children }: { children: React.ReactNode }) {
  const [currentStep, setCurrentStep] = useState(1);
  const [completed, setCompleted] = useState(false);
  const [statusLoaded, setStatusLoaded] = useState(false);
  const [parakeetDownloaded, setParakeetDownloaded] = useState(false);
  const [summaryModelDownloaded, setSummaryModelDownloaded] = useState(false);
  const [selectedSummaryModel, setSelectedSummaryModel] = useState<string>('');
  const [recommendedSummaryModel, setRecommendedSummaryModel] = useState<string>('');
  const [permissions, setPermissions] = useState<OnboardingPermissions>({
    microphone: 'not_determined',
    systemAudio: 'not_determined',
    screenRecording: 'not_determined',
  });

  const saveTimeoutRef = useRef<NodeJS.Timeout>();

  const initializeSummaryModelSelection = async (preferredModel = selectedSummaryModel) => {
    try {
      const recommendedModel = await invoke<string>('builtin_ai_get_recommended_model');
      setRecommendedSummaryModel(recommendedModel);
      const modelToCheck = preferredModel || recommendedModel;
      setSelectedSummaryModel(modelToCheck);

      const selectedModelReady = await invoke<boolean>('builtin_ai_is_model_ready', {
        modelName: modelToCheck,
        refresh: true,
      });
      const resolved = resolveOnboardingSummaryModelStatus({
        selectedModel: preferredModel,
        recommendedModel,
        selectedModelReady,
      });

      setSelectedSummaryModel(resolved.selectedSummaryModel);
      setSummaryModelDownloaded(resolved.summaryModelDownloaded);

      return resolved;
    } catch (error) {
      console.error('[OnboardingContext] Failed to initialize summary model:', error);
      return null;
    }
  };

  const requestSummaryModelDownload = (modelName: string) => {
    invoke('builtin_ai_download_model', { modelName })
      .catch(err => {
        if (String(err).includes('Download already in progress')) {
          return;
        }
        console.error('[OnboardingContext] Summary Model download failed:', err);
      });
  };

  useEffect(() => {
    loadOnboardingStatus();
    initializeDatabaseInBackground();
  }, []);

  const initializeDatabaseInBackground = async () => {
    try {
      const isFirstLaunch = await invoke<boolean>('check_first_launch');
      if (!isFirstLaunch) return;

      await performAutoDetection();
    } catch (error) {
      console.error('[OnboardingContext] Database initialization failed:', error);
      // Don't throw - database init failure shouldn't block onboarding
    }
  };

  const performAutoDetection = async () => {
    // Check Homebrew (macOS only)
    if (typeof navigator !== 'undefined' && navigator.platform?.toLowerCase().includes('mac')) {
      // Homebrew uses a different prefix on Apple Silicon and Intel Macs
      const homebrewDbPaths = [
        '/opt/homebrew/var/meetily/meeting_minutes.db',
        '/usr/local/var/meetily/meeting_minutes.db',
      ];
      for (const homebrewDbPath of homebrewDbPaths) {
        let homebrewExists = false;
        try {
          const homebrewCheck = await invoke<{ exists: boolean; size: number } | null>(
            'check_homebrew_database',
            { path: homebrewDbPath }
          );
          homebrewExists = Boolean(homebrewCheck?.exists);
        } catch (e) {
          console.warn('[OnboardingContext] Homebrew check failed, continuing:', e);
        }

        if (homebrewExists) {
          // Do not fall through to initialize_fresh_database if copying the existing
          // database fails, or first launch ends without importing the user's meetings.
          await invoke('import_and_initialize_database', { legacyDbPath: homebrewDbPath });
          return;
        }
      }
    }

    let legacyPath: string | null = null;
    try {
      legacyPath = await invoke<string | null>('check_default_legacy_database');
    } catch (e) {
      console.warn('[OnboardingContext] Legacy check failed, continuing:', e);
    }

    if (legacyPath) {
      await invoke('import_and_initialize_database', { legacyDbPath: legacyPath });
      return;
    }

    await invoke('initialize_fresh_database');
  };

  const isCompletingRef = useRef(false);

  // Auto-save on state change (debounced)
  useEffect(() => {
    if (saveTimeoutRef.current) clearTimeout(saveTimeoutRef.current);

    // Wait until saved status has loaded so defaults cannot overwrite completed onboarding.
    if (!statusLoaded || completed || isCompletingRef.current) return;

    saveTimeoutRef.current = setTimeout(() => {
      saveOnboardingStatus();
    }, 1000);

    return () => {
      if (saveTimeoutRef.current) clearTimeout(saveTimeoutRef.current);
    };
  }, [statusLoaded, currentStep, parakeetDownloaded, summaryModelDownloaded, completed]);

  useTauriEvent<ParakeetDownloadProgressEvent>('parakeet-model-download-progress', (event) => {
    const { modelName, status } = event.payload;
    if (modelName !== PARAKEET_MODEL) return;

    if (status === 'cancelled') {
      setParakeetDownloaded(false);
    } else if (status === 'completed') {
      setParakeetDownloaded(true);
    }
  });

  useTauriEvent<{ modelName: string }>('parakeet-model-download-complete', (event) => {
    if (event.payload.modelName === PARAKEET_MODEL) {
      setParakeetDownloaded(true);
    }
  });

  useTauriEvent<{ modelName: string; error: string }>('parakeet-model-download-error', (event) => {
    if (event.payload.modelName === PARAKEET_MODEL) {
      console.error('Parakeet download error:', event.payload.error);
    }
  });

  useTauriEvent<{ model: string; progress: number; status: string }>('builtin-ai-download-progress', (event) => {
    const { model, progress, status } = event.payload;
    if (selectedSummaryModel && model === selectedSummaryModel && (status === 'completed' || progress >= 100)) {
      setSummaryModelDownloaded(true);
    }
  });

  const loadOnboardingStatus = async () => {
    try {
      const status = await invoke<OnboardingStatus | null>('get_onboarding_status');
      if (status) {
        if (status.completed) {
          setCurrentStep(status.current_step);
          setCompleted(true);
          setParakeetDownloaded(status.model_status.parakeet === 'downloaded');
          setSummaryModelDownloaded(status.model_status.summary === 'downloaded');
          if (status.model_status.selected_summary_model) {
            setSelectedSummaryModel(status.model_status.selected_summary_model);
          }
          setStatusLoaded(true);
          return;
        }

        // Don't trust saved status - verify actual model status on disk
        const verifiedStatus = await verifyModelStatus(status);

        setCurrentStep(verifiedStatus.currentStep);
        setParakeetDownloaded(verifiedStatus.parakeetDownloaded);
        setSummaryModelDownloaded(verifiedStatus.summaryModelDownloaded);
        if (verifiedStatus.selectedSummaryModel) {
          setSelectedSummaryModel(verifiedStatus.selectedSummaryModel);
        }
      } else {
        await initializeSummaryModelSelection();
      }
      setStatusLoaded(true);
    } catch (error) {
      console.error('[OnboardingContext] Failed to load onboarding status:', error);
    }
  };

  // Verify that models actually exist on disk, not just trust saved JSON
  const verifyModelStatus = async (savedStatus: OnboardingStatus) => {
    let parakeetDownloaded = false;

    try {
      await invoke('parakeet_init');
      parakeetDownloaded = await invoke<boolean>('parakeet_has_available_models');
    } catch (error) {
      console.warn('[OnboardingContext] Failed to verify Parakeet:', error);
    }

    const summaryStatus = await initializeSummaryModelSelection(
      savedStatus.model_status.selected_summary_model || ''
    );
    const selectedSummaryModel = summaryStatus?.selectedSummaryModel ?? '';
    const summaryModelDownloaded = summaryStatus?.summaryModelDownloaded ?? false;

    const currentStep = savedStatus.current_step > 4 ? 3 : savedStatus.current_step;

    return {
      currentStep,
      parakeetDownloaded,
      summaryModelDownloaded,
      selectedSummaryModel,
    };
  };

  const saveOnboardingStatus = async () => {
    // Safety check: if we are in the process of completing, DO NOT save
    // This prevents a race condition where a download completion event triggers a save
    // that overwrites the "completed" status set by completeOnboarding
    if (isCompletingRef.current) {
      return;
    }

    try {
      await invoke('save_onboarding_status_cmd', {
        status: {
          version: '1.0',
          completed: completed,
          current_step: currentStep,
          model_status: {
            parakeet: parakeetDownloaded ? 'downloaded' : 'not_downloaded',
            summary: summaryModelDownloaded ? 'downloaded' : 'not_downloaded',
            selected_summary_model: selectedSummaryModel || undefined,
          },
          last_updated: new Date().toISOString(),
        },
      });
    } catch (error) {
      console.error('[OnboardingContext] Failed to save onboarding status:', error);
    }
  };

  const completeOnboarding = async () => {
    try {
      // Set completion flag to prevent race conditions with auto-save
      isCompletingRef.current = true;

      if (saveTimeoutRef.current) {
        clearTimeout(saveTimeoutRef.current);
        saveTimeoutRef.current = undefined;
      }

      let modelToSave = selectedSummaryModel;
      if (!modelToSave) {
        modelToSave = await invoke<string>('builtin_ai_get_recommended_model');
        setSelectedSummaryModel(modelToSave);
      }

      const selectedModelReady = await invoke<boolean>('builtin_ai_is_model_ready', {
        modelName: modelToSave,
        refresh: true,
      });
      setSummaryModelDownloaded(selectedModelReady);
      if (!selectedModelReady) {
        requestSummaryModelDownload(modelToSave);
      }

      // Onboarding always uses builtin-ai with selected model
      await invoke('complete_onboarding', {
        model: modelToSave,
      });
      setCompleted(true);

      // Reset the flag so subsequent state updates can be saved
      isCompletingRef.current = false;
    } catch (error) {
      console.error('[OnboardingContext] Failed to complete onboarding:', error);
      isCompletingRef.current = false;
      throw error;
    }
  };

  const startBackgroundDownloads = async ({
    includeParakeet,
    includeSummary,
    summaryModel,
  }: StartBackgroundDownloadsOptions) => {
    const shouldStartParakeet = includeParakeet && !parakeetDownloaded;
    const shouldStartSummary = includeSummary && !summaryModelDownloaded && !!summaryModel;

    if (!shouldStartParakeet && !shouldStartSummary) {
      if (includeSummary && !summaryModelDownloaded && !summaryModel) {
        console.warn('[OnboardingContext] Summary Model download skipped until recommendation is loaded');
      }
      return;
    }

    if (shouldStartParakeet) {
      invoke('parakeet_download_model', { modelName: PARAKEET_MODEL })
        .catch(err => console.error('[OnboardingContext] Parakeet download failed:', err));
    }

    // Start selected Summary Model download immediately so completion cannot race the request.
    if (shouldStartSummary && summaryModel) {
      requestSummaryModelDownload(summaryModel);
    }
  };

  const setPermissionStatus = useCallback((permission: keyof OnboardingPermissions, status: PermissionStatus) => {
    setPermissions((prev: OnboardingPermissions) => ({
      ...prev,
      [permission]: status,
    }));
  }, []);

  const goToStep = useCallback((step: number) => {
    setCurrentStep(Math.max(1, Math.min(step, 4)));
  }, []);

  const goNext = useCallback(() => {
    setCurrentStep((prev: number) => {
      const next = prev + 1;
      // Don't go past step 4
      return Math.min(next, 4);
    });
  }, []);

  const goPrevious = useCallback(() => {
    setCurrentStep((prev: number) => {
      const previous = prev - 1;
      // Don't go below step 1
      return Math.max(previous, 1);
    });
  }, []);

  return (
    <OnboardingContext.Provider
      value={{
        currentStep,
        parakeetDownloaded,
        summaryModelDownloaded,
        selectedSummaryModel,
        recommendedSummaryModel,
        permissions,
        goToStep,
        goNext,
        goPrevious,
        setParakeetDownloaded,
        setSummaryModelDownloaded,
        setPermissionStatus,
        setPermissionsSkipped: noop,
        completeOnboarding,
        startBackgroundDownloads,
      }}
    >
      {children}
    </OnboardingContext.Provider>
  );
}

export function useOnboarding() {
  const context = useContext(OnboardingContext);
  if (!context) {
    throw new Error('useOnboarding must be used within OnboardingProvider');
  }
  return context;
}
