'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback } from 'react';
import { toast } from 'sonner';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { PermissionStatus, OnboardingPermissions } from '@/types/onboarding';
import { resolveOnboardingSummaryModelStatus } from '@/lib/onboarding-summary-model';
import type { ParakeetDownloadProgressEvent } from '@/lib/parakeet';

const PARAKEET_MODEL = 'parakeet-tdt-0.6b-v3-int8';

export class DatabaseNotReadyError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'DatabaseNotReadyError';
  }
}

interface OnboardingStatus {
  version: string;
  completed: boolean;
  current_step: number;
  model_status: { parakeet: string; summary: string; selected_summary_model?: string };
  last_updated: string;
}

interface ProgressInfo {
  percent: number;
  downloadedMb: number;
  totalMb: number;
  speedMbps: number;
}

const ZERO_PROGRESS: ProgressInfo = { percent: 0, downloadedMb: 0, totalMb: 0, speedMbps: 0 };

interface StartBackgroundDownloadsOptions {
  includeParakeet: boolean;
  includeSummary: boolean;
  summaryModel?: string;
}

interface OnboardingContextType {
  currentStep: number;
  parakeetDownloaded: boolean;
  parakeetProgress: number;
  parakeetProgressInfo: ProgressInfo;
  summaryModelDownloaded: boolean;
  summaryModelProgress: number;
  summaryModelProgressInfo: ProgressInfo;
  selectedSummaryModel: string;
  recommendedSummaryModel: string;
  databaseExists: boolean;
  isBackgroundDownloading: boolean;
  permissions: OnboardingPermissions;
  permissionsSkipped: boolean;
  goToStep: (step: number) => void;
  goNext: () => void;
  goPrevious: () => void;
  setParakeetDownloaded: (value: boolean) => void;
  setSummaryModelDownloaded: (value: boolean) => void;
  setSelectedSummaryModel: (value: string) => void;
  setDatabaseExists: (value: boolean) => void;
  setPermissionStatus: (permission: keyof OnboardingPermissions, status: PermissionStatus) => void;
  setPermissionsSkipped: (skipped: boolean) => void;
  completeOnboarding: () => Promise<void>;
  startBackgroundDownloads: (options: StartBackgroundDownloadsOptions) => Promise<void>;
  retryParakeetDownload: () => Promise<void>;
}

const OnboardingContext = createContext<OnboardingContextType | undefined>(undefined);

export function OnboardingProvider({ children }: { children: React.ReactNode }) {
  const [currentStep, setCurrentStep] = useState(1);
  const [completed, setCompleted] = useState(false);
  const [parakeetDownloaded, setParakeetDownloaded] = useState(false);
  const [parakeetProgress, setParakeetProgress] = useState(0);
  const [parakeetProgressInfo, setParakeetProgressInfo] = useState<ProgressInfo>(ZERO_PROGRESS);
  const [summaryModelDownloaded, setSummaryModelDownloaded] = useState(false);
  const [summaryModelProgress, setSummaryModelProgress] = useState(0);
  const [summaryModelProgressInfo, setSummaryModelProgressInfo] = useState<ProgressInfo>(ZERO_PROGRESS);
  const [selectedSummaryModel, setSelectedSummaryModel] = useState('');
  const [recommendedSummaryModel, setRecommendedSummaryModel] = useState('');
  const [databaseExists, setDatabaseExists] = useState(false);
  const [isBackgroundDownloading, setIsBackgroundDownloading] = useState(false);
  const [permissions, setPermissions] = useState<OnboardingPermissions>({
    microphone: 'not_determined',
    systemAudio: 'not_determined',
    screenRecording: 'not_determined',
  });
  const [permissionsSkipped, setPermissionsSkipped] = useState(false);

  const saveTimeoutRef = useRef<NodeJS.Timeout>();
  const isCompletingRef = useRef(false);
  const databaseSetupRef = useRef<Promise<void>>();

  const resolveSummaryModel = async (preferredModel: string) => {
    const recommendedModel = await invoke<string>('builtin_ai_get_recommended_model');
    setRecommendedSummaryModel(recommendedModel);
    const modelToCheck = preferredModel || recommendedModel;
    setSelectedSummaryModel(modelToCheck);
    const selectedModelReady = await invoke<boolean>('builtin_ai_is_model_ready', { modelName: modelToCheck, refresh: true });
    return resolveOnboardingSummaryModelStatus({ selectedModel: preferredModel, recommendedModel, selectedModelReady });
  };

  const requestSummaryModelDownload = (modelName: string) => {
    invoke('builtin_ai_download_model', { modelName }).catch(err => {
      if (!String(err).includes('Download already in progress')) {
        console.error('[OnboardingContext] Summary Model download failed:', err);
      }
    });
  };

  useEffect(() => {
    databaseSetupRef.current = (async () => {
      try {
        const isFirstLaunch = await invoke<boolean>('check_first_launch');
        if (!isFirstLaunch) {
          setDatabaseExists(true);
        } else {
          if (typeof navigator !== 'undefined' && navigator.platform?.toLowerCase().includes('mac')) {
            const homebrewDbPath = '/usr/local/var/meetily/meeting_minutes.db';
            try {
              const check = await invoke<{ exists: boolean } | null>('check_homebrew_database', { path: homebrewDbPath });
              if (check?.exists) {
                await invoke('import_and_initialize_database', { legacyDbPath: homebrewDbPath });
                setDatabaseExists(true);
                return;
              }
            } catch {}
          }
          try {
            const legacyPath = await invoke<string | null>('check_default_legacy_database');
            if (legacyPath) {
              await invoke('import_and_initialize_database', { legacyDbPath: legacyPath });
              setDatabaseExists(true);
              return;
            }
          } catch {}
          await invoke('initialize_fresh_database');
          setDatabaseExists(true);
        }
      } catch (error) {
        console.error('[OnboardingContext] Database initialization failed:', error);
        toast.error('Could not set up your meeting database', { description: String(error), duration: Infinity });
        setDatabaseExists(false);
      }
    })();

    (async () => {
      try {
        const status = await invoke<OnboardingStatus | null>('get_onboarding_status');
        if (!status) {
          const resolved = await resolveSummaryModel('').catch(() => null);
          if (resolved) {
            setSelectedSummaryModel(resolved.selectedSummaryModel);
            setSummaryModelDownloaded(resolved.summaryModelDownloaded);
          }
          return;
        }
        if (status.completed) {
          setCurrentStep(status.current_step);
          setCompleted(true);
          setParakeetDownloaded(status.model_status.parakeet === 'downloaded');
          setSummaryModelDownloaded(status.model_status.summary === 'downloaded');
          if (status.model_status.selected_summary_model) setSelectedSummaryModel(status.model_status.selected_summary_model);
          return;
        }

        let parakeetReady = false;
        try {
          await invoke('parakeet_init');
          parakeetReady = await invoke<boolean>('parakeet_has_available_models');
        } catch {}

        const resolved = await resolveSummaryModel(status.model_status.selected_summary_model || '').catch(() => null);
        setCurrentStep(status.current_step > 4 ? 3 : status.current_step);
        setCompleted(status.completed);
        setParakeetDownloaded(parakeetReady);
        setSummaryModelDownloaded(resolved?.summaryModelDownloaded ?? false);
        if (resolved?.selectedSummaryModel) setSelectedSummaryModel(resolved.selectedSummaryModel);

        try {
          const models = await invoke<any[]>('parakeet_get_available_models');
          if (models.some(m => m.status && (typeof m.status === 'object' ? 'Downloading' in m.status : m.status === 'Downloading'))) {
            setIsBackgroundDownloading(true);
          }
        } catch {}
      } catch (error) {
        console.error('[OnboardingContext] Failed to load onboarding status:', error);
      }
    })();
  }, []);

  useEffect(() => {
    if (saveTimeoutRef.current) clearTimeout(saveTimeoutRef.current);
    if (completed || isCompletingRef.current) return;
    saveTimeoutRef.current = setTimeout(() => {
      if (isCompletingRef.current) return;
      invoke('save_onboarding_status_cmd', {
        status: {
          version: '1.0',
          completed,
          current_step: currentStep,
          model_status: {
            parakeet: parakeetDownloaded ? 'downloaded' : 'not_downloaded',
            summary: summaryModelDownloaded ? 'downloaded' : 'not_downloaded',
            selected_summary_model: selectedSummaryModel || undefined,
          },
          last_updated: new Date().toISOString(),
        },
      }).catch(err => console.error('[OnboardingContext] Failed to save onboarding status:', err));
    }, 1000);
    return () => { if (saveTimeoutRef.current) clearTimeout(saveTimeoutRef.current); };
  }, [currentStep, parakeetDownloaded, summaryModelDownloaded, completed, selectedSummaryModel]);

  useEffect(() => {
    const unlisteners = [
      listen<ParakeetDownloadProgressEvent>('parakeet-model-download-progress', ({ payload }) => {
        if (payload.modelName !== PARAKEET_MODEL) return;
        if (payload.status === 'cancelled') {
          setIsBackgroundDownloading(false);
          setParakeetDownloaded(false);
          setParakeetProgress(0);
          setParakeetProgressInfo(ZERO_PROGRESS);
          return;
        }
        setParakeetProgress(payload.progress);
        setParakeetProgressInfo({
          percent: payload.progress,
          downloadedMb: payload.downloaded_mb ?? 0,
          totalMb: payload.total_mb ?? 0,
          speedMbps: payload.speed_mbps ?? 0,
        });
        if (payload.status === 'completed') setParakeetDownloaded(true);
      }),
      listen<{ modelName: string }>('parakeet-model-download-complete', ({ payload }) => {
        if (payload.modelName === PARAKEET_MODEL) {
          setParakeetDownloaded(true);
          setParakeetProgress(100);
        }
      }),
      listen<{ modelName: string; error: string }>('parakeet-model-download-error', ({ payload }) => {
        if (payload.modelName === PARAKEET_MODEL) console.error('Parakeet download error:', payload.error);
      }),
    ];
    return () => { unlisteners.forEach(p => p.then(fn => fn())); };
  }, []);

  useEffect(() => {
    const unlisten = listen<{
      model: string; progress: number; downloaded_mb?: number; total_mb?: number; speed_mbps?: number; status: string;
    }>('builtin-ai-download-progress', ({ payload }) => {
      if (!selectedSummaryModel || payload.model !== selectedSummaryModel) return;
      setSummaryModelProgress(payload.progress);
      setSummaryModelProgressInfo({
        percent: payload.progress,
        downloadedMb: payload.downloaded_mb ?? 0,
        totalMb: payload.total_mb ?? 0,
        speedMbps: payload.speed_mbps ?? 0,
      });
      if (payload.status === 'completed' || payload.progress >= 100) setSummaryModelDownloaded(true);
    });
    return () => { unlisten.then(fn => fn()); };
  }, [selectedSummaryModel]);

  const completeOnboarding = async () => {
    try {
      isCompletingRef.current = true;
      if (saveTimeoutRef.current) {
        clearTimeout(saveTimeoutRef.current);
        saveTimeoutRef.current = undefined;
      }
      // Setup can still be running, or have failed and left no database open.
      await databaseSetupRef.current;
      if (await invoke<boolean>('is_database_ready') === false) {
        const message = 'The meeting database is not set up. Restart Meetily Branch to try again.';
        toast.error('Could not finish setup', { description: message });
        throw new DatabaseNotReadyError(message);
      }
      let modelToSave = selectedSummaryModel;
      if (!modelToSave) {
        modelToSave = await invoke<string>('builtin_ai_get_recommended_model');
        setSelectedSummaryModel(modelToSave);
      }
      const ready = await invoke<boolean>('builtin_ai_is_model_ready', { modelName: modelToSave, refresh: true });
      setSummaryModelDownloaded(ready);
      if (!ready) requestSummaryModelDownload(modelToSave);
      await invoke('complete_onboarding', { model: modelToSave });
      setCompleted(true);
    } finally {
      isCompletingRef.current = false;
    }
  };

  const startBackgroundDownloads = async ({ includeParakeet, includeSummary, summaryModel }: StartBackgroundDownloadsOptions) => {
    const shouldStartParakeet = includeParakeet && !parakeetDownloaded;
    const shouldStartSummary = includeSummary && !summaryModelDownloaded && !!summaryModel;
    if (!shouldStartParakeet && !shouldStartSummary) return;
    setIsBackgroundDownloading(true);
    if (shouldStartParakeet) {
      invoke('parakeet_download_model', { modelName: PARAKEET_MODEL })
        .catch(err => console.error('[OnboardingContext] Parakeet download failed:', err));
    }
    if (shouldStartSummary && summaryModel) requestSummaryModelDownload(summaryModel);
  };

  const retryParakeetDownload = async () => {
    await invoke('parakeet_retry_download', { modelName: PARAKEET_MODEL });
  };

  const setPermissionStatus = useCallback((permission: keyof OnboardingPermissions, status: PermissionStatus) => {
    setPermissions(prev => ({ ...prev, [permission]: status }));
  }, []);

  const goToStep = useCallback((step: number) => setCurrentStep(Math.max(1, Math.min(step, 4))), []);
  const goNext = useCallback(() => setCurrentStep(prev => Math.min(prev + 1, 4)), []);
  const goPrevious = useCallback(() => setCurrentStep(prev => Math.max(prev - 1, 1)), []);

  return (
    <OnboardingContext.Provider
      value={{
        currentStep, parakeetDownloaded, parakeetProgress, parakeetProgressInfo,
        summaryModelDownloaded, summaryModelProgress, summaryModelProgressInfo,
        selectedSummaryModel, recommendedSummaryModel, databaseExists, isBackgroundDownloading,
        permissions, permissionsSkipped, goToStep, goNext, goPrevious,
        setParakeetDownloaded, setSummaryModelDownloaded, setSelectedSummaryModel,
        setDatabaseExists, setPermissionStatus, setPermissionsSkipped,
        completeOnboarding, startBackgroundDownloads, retryParakeetDownload,
      }}
    >
      {children}
    </OnboardingContext.Provider>
  );
}

export function useOnboarding() {
  const context = useContext(OnboardingContext);
  if (!context) throw new Error('useOnboarding must be used within OnboardingProvider');
  return context;
}
