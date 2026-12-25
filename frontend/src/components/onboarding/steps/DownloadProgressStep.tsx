import React, { useEffect, useState, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Mic, Sparkles, Check, Loader2, Download, RefreshCw } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { OnboardingContainer } from '../OnboardingContainer';
import { useOnboarding } from '@/contexts/OnboardingContext';
import { usePlatform } from '@/hooks/usePlatform';
import { toast } from 'sonner';
import { motion, AnimatePresence } from 'framer-motion';
import { getSummaryModelSizeLabel, getSummaryModelSizeMb } from '@/lib/onboarding-summary-model';
import type { ParakeetDownloadProgressEvent } from '@/lib/parakeet';

const PARAKEET_MODEL = 'parakeet-tdt-0.6b-v3-int8';

type DownloadStatus = 'waiting' | 'downloading' | 'completed' | 'cancelled' | 'error';

interface DownloadState {
  status: DownloadStatus;
  progress: number;
  downloadedMb: number;
  totalMb: number;
  speedMbps: number;
  error?: string;
}

const isAlreadyRunningError = (error?: string) =>
  !!error && /already (?:in progress|downloading|running|being downloaded)/i.test(error);

export function DownloadProgressStep() {
  const {
    goNext,
    selectedSummaryModel,
    recommendedSummaryModel,
    parakeetDownloaded,
    summaryModelDownloaded,
    startBackgroundDownloads,
    completeOnboarding,
  } = useOnboarding();

  const isMac = usePlatform() === 'macos';

  const [parakeetState, setParakeetState] = useState<DownloadState>({
    status: parakeetDownloaded ? 'completed' : 'waiting',
    progress: parakeetDownloaded ? 100 : 0,
    downloadedMb: 0,
    totalMb: 670,
    speedMbps: 0,
  });

  const [summaryState, setSummaryState] = useState<DownloadState>({
    status: summaryModelDownloaded ? 'completed' : 'waiting',
    progress: summaryModelDownloaded ? 100 : 0,
    downloadedMb: 0,
    totalMb: 0,
    speedMbps: 0,
  });

  const [isCompleting, setIsCompleting] = useState(false);
  const parakeetDownloadStartedRef = useRef(false);
  const summaryDownloadStartedRef = useRef(false);

  const retryDownload = async (target: 'parakeet' | 'summary') => {
    const isParakeet = target === 'parakeet';
    const setState = isParakeet ? setParakeetState : setSummaryState;

    setState((prev) => ({
      ...prev,
      status: isParakeet ? 'waiting' : 'downloading',
      error: undefined,
      progress: 0,
      downloadedMb: 0,
      totalMb: isParakeet ? prev.totalMb : getSummaryModelSizeMb(selectedSummaryModel || recommendedSummaryModel),
      speedMbps: 0,
    }));

    try {
      if (isParakeet) {
        await invoke('parakeet_download_model', { modelName: PARAKEET_MODEL });
      } else {
        const modelName = selectedSummaryModel;
        if (!modelName) {
          throw new Error('Summary model recommendation is not ready yet');
        }
        await invoke('builtin_ai_download_model', { modelName });
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error) || 'Retry failed';
      console.error(`[DownloadProgressStep] ${target} retry failed:`, error);
      if (isAlreadyRunningError(message)) return;
      setState((prev) => ({
        ...prev,
        status: 'error',
        error: message,
      }));
      toast.error(isParakeet ? 'Download retry failed' : 'Summary model download retry failed', {
        description: 'Please check your connection and try again.',
      });
    }
  };

  // Start the required transcription model immediately; summary readiness must not block it.
  useEffect(() => {
    if (parakeetDownloadStartedRef.current) return;
    parakeetDownloadStartedRef.current = true;

    if (!parakeetDownloaded) {
      setParakeetState((prev) => ({ ...prev, status: 'downloading' }));
      void startBackgroundDownloads({
        includeParakeet: true,
        includeSummary: false,
      });
    }
  }, []);

  // Start the selected summary model only after the backend recommendation is known.
  useEffect(() => {
    if (summaryDownloadStartedRef.current) return;
    if (!selectedSummaryModel) return;
    summaryDownloadStartedRef.current = true;

    if (!summaryModelDownloaded) {
      setSummaryState((prev) => ({
        ...prev,
        status: 'downloading',
        totalMb: getSummaryModelSizeMb(selectedSummaryModel),
      }));
      void startBackgroundDownloads({
        includeParakeet: false,
        includeSummary: true,
        summaryModel: selectedSummaryModel,
      });
    }
  }, [selectedSummaryModel]);

  useEffect(() => {
    const unlistenProgress = listen<ParakeetDownloadProgressEvent>(
      'parakeet-model-download-progress',
      (event) => {
        const { modelName, progress, downloaded_mb, total_mb, speed_mbps, status } = event.payload;
        if (modelName !== PARAKEET_MODEL) return;

        if (status === 'cancelled') {
          setParakeetState((prev) => ({
            ...prev,
            status: 'cancelled',
            progress: 0,
            downloadedMb: 0,
            speedMbps: 0,
          }));
          return;
        }

        setParakeetState((prev) => ({
          ...prev,
          status: status === 'completed' ? 'completed' : 'downloading',
          progress: status === 'completed' ? 100 : progress,
          downloadedMb: (status === 'completed' && !downloaded_mb) ? prev.downloadedMb : (downloaded_mb ?? prev.downloadedMb),
          totalMb: (total_mb ?? prev.totalMb) || 670,
          speedMbps: status === 'completed' ? 0 : (speed_mbps ?? prev.speedMbps),
        }));
      }
    );

    const unlistenComplete = listen<{ modelName: string }>(
      'parakeet-model-download-complete',
      (event) => {
        if (event.payload.modelName === PARAKEET_MODEL) {
          setParakeetState((prev) => ({ ...prev, status: 'completed', progress: 100 }));
        }
      }
    );

    const unlistenError = listen<{ modelName: string; error: string }>(
      'parakeet-model-download-error',
      (event) => {
        if (event.payload.modelName === PARAKEET_MODEL && !isAlreadyRunningError(event.payload.error)) {
          setParakeetState((prev) => ({
            ...prev,
            status: 'error',
            error: event.payload.error,
          }));
        }
      }
    );

    return () => {
      unlistenProgress.then((fn) => fn());
      unlistenComplete.then((fn) => fn());
      unlistenError.then((fn) => fn());
    };
  }, []);

  useEffect(() => {
    const unlisten = listen<{
      model: string;
      progress: number;
      downloaded_mb?: number;
      total_mb?: number;
      speed_mbps?: number;
      status: string;
      error?: string;
    }>('builtin-ai-download-progress', (event) => {
      const { model, progress, downloaded_mb, total_mb, speed_mbps, status, error } = event.payload;
      if (selectedSummaryModel && model === selectedSummaryModel) {
        if (status === 'error' && isAlreadyRunningError(error)) return;
        const isCompleted = status === 'completed';
        const resolvedTotalMb = (total_mb ?? 0) > 0 ? total_mb! : getSummaryModelSizeMb(model);
        setSummaryState((prev) => ({
          ...prev,
          status: isCompleted
            ? 'completed'
            : status === 'error'
            ? 'error'
            : 'downloading',
          progress: isCompleted ? 100 : progress,
          downloadedMb: isCompleted
            ? ((downloaded_mb ?? 0) > 0 ? downloaded_mb! : (prev.downloadedMb || resolvedTotalMb))
            : (downloaded_mb ?? prev.downloadedMb),
          totalMb: (total_mb ?? prev.totalMb) || resolvedTotalMb,
          speedMbps: isCompleted ? 0 : (speed_mbps ?? prev.speedMbps),
          error: status === 'error' ? error : undefined,
        }));
      }
    });

    return () => {
      unlisten.then((fn) => fn());
    };
  }, [selectedSummaryModel]);

  useEffect(() => {
    const modelForSize = selectedSummaryModel || recommendedSummaryModel;
    if (!modelForSize) return;

    setSummaryState((prev) => ({
      ...prev,
      status: summaryModelDownloaded
        ? 'completed'
        : prev.status === 'completed'
        ? 'waiting'
        : prev.status,
      progress: summaryModelDownloaded
        ? 100
        : prev.status === 'completed'
        ? 0
        : prev.progress,
      totalMb: prev.totalMb || getSummaryModelSizeMb(modelForSize),
    }));
  }, [selectedSummaryModel, recommendedSummaryModel, summaryModelDownloaded]);

  const handleContinue = async () => {
    if (summaryState.status !== 'completed') {
      toast.info('Downloads will continue in the background', {
        description: 'You can start using the app while the summary model finishes downloading.',
        duration: 5000,
      });
    }

    if (isMac) {
      goNext();
    } else {
      setIsCompleting(true);
      try {
        await completeOnboarding();
        await new Promise(resolve => setTimeout(resolve, 100));
        window.location.reload();
      } catch (error) {
        console.error('Failed to complete onboarding:', error);
        toast.error('Failed to complete setup', {
          description: 'Please try again.',
        });
        setIsCompleting(false);
      }
    }
  };

  const renderDownloadCard = (
    title: string,
    icon: React.ReactNode,
    state: DownloadState,
    modelSize: string,
    retryTarget: 'parakeet' | 'summary',
    sizeUnit = 'MB'
  ) => (
    <div className="bg-white dark:bg-ink-900 rounded-xl border border-gray-200 dark:border-ink-800 p-5">
      <div className="flex items-center justify-between mb-4">
        <div className="flex items-center gap-3">
          <div className="w-10 h-10 rounded-full bg-gray-100 dark:bg-ink-800 flex items-center justify-center">
            {icon}
          </div>
          <div>
            <h3 className="font-medium text-gray-900 dark:text-ink-100">{title}</h3>
            <p className="text-sm text-gray-500 dark:text-ink-400">{modelSize}</p>
          </div>
        </div>
        <div>
          {state.status === 'waiting' && (
            <span className="text-sm text-gray-500 dark:text-ink-400">Waiting...</span>
          )}
          {state.status === 'downloading' && (
            <Loader2 className="w-5 h-5 text-gray-700 dark:text-ink-200 animate-spin" />
          )}
          {state.status === 'completed' && (
            <div className="w-6 h-6 rounded-full bg-green-100 dark:bg-green-500/15 flex items-center justify-center">
              <Check className="w-4 h-4 text-green-600 dark:text-green-400" />
            </div>
          )}
          {state.status === 'error' && (
            <span className="text-sm text-red-500 dark:text-red-400">Failed</span>
          )}
          {state.status === 'cancelled' && (
            <span className="text-sm text-gray-500 dark:text-ink-400">Cancelled</span>
          )}
        </div>
      </div>

      {(state.status === 'downloading' || state.status === 'completed') && (
        <div className="space-y-2">
          <div className="w-full h-2 bg-gray-200 dark:bg-ink-800 rounded-full overflow-hidden">
            <div
              className="h-full bg-gradient-to-r from-gray-700 to-gray-900 dark:from-ink-300 dark:to-ink-100 rounded-full transition-all duration-300"
              style={{ width: `${state.progress}%` }}
            />
          </div>
          <div className="flex items-center justify-between text-sm">
            <span className="text-gray-600 dark:text-ink-300">
              {state.downloadedMb.toFixed(1)} {sizeUnit} / {state.totalMb.toFixed(1)} {sizeUnit}
            </span>
            <div className="flex items-center gap-2">
              {state.speedMbps > 0 && (
                <span className="text-gray-500 dark:text-ink-400">
                  {state.speedMbps.toFixed(1)} {sizeUnit}/s
                </span>
              )}
              <span className="font-semibold text-gray-900 dark:text-ink-100">
                {Math.round(state.progress)}%
              </span>
            </div>
          </div>
        </div>
      )}

      {(state.status === 'error' || state.status === 'cancelled') && (
        <div className="mt-2 p-3 bg-red-50 dark:bg-red-500/10 border border-red-200 dark:border-red-500/30 rounded-md">
          <p className="text-sm text-red-600 dark:text-red-400 font-medium">
            {state.status === 'cancelled' ? 'Download cancelled' : 'Download Error'}
          </p>
          {state.error && <p className="text-xs text-red-500 dark:text-red-400 mt-1">{state.error}</p>}
          <button
            onClick={() => void retryDownload(retryTarget)}
            className="mt-3 w-full h-9 px-4 bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-medium rounded-md transition-colors flex items-center justify-center gap-2"
          >
            <RefreshCw className="w-4 h-4" />
            Try Again
          </button>
        </div>
      )}
    </div>
  );

  return (
    <OnboardingContainer
      title="Getting things ready"
      description="You can start using Meetily after downloading the Transcription Engine."
      step={3}
      totalSteps={isMac ? 4 : 3}
    >
      <div className="flex flex-col items-center space-y-6">
        <div className="w-full max-w-lg space-y-4">
          {renderDownloadCard(
            'Transcription Engine',
            <Mic className="w-5 h-5 text-gray-600 dark:text-ink-300" />,
            parakeetState,
            '~670 MB',
            'parakeet'
          )}

          {renderDownloadCard(
            'Summary Engine',
            <Sparkles className="w-5 h-5 text-gray-600 dark:text-ink-300" />,
            summaryState,
            getSummaryModelSizeLabel(selectedSummaryModel || recommendedSummaryModel),
            'summary',
            'MiB'
          )}
        </div>

        <AnimatePresence>
          {parakeetDownloaded && !summaryModelDownloaded && (
            <motion.div
              initial={{ opacity: 0, y: -10 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -10 }}
              transition={{ duration: 0.3, ease: 'easeOut' }}
              className="w-full max-w-lg bg-gray-100 dark:bg-ink-800 rounded-lg p-4 text-sm text-gray-800 dark:text-ink-100"
            >
              <div className="flex items-start gap-3">
                <Download className="w-5 h-5 text-gray-600 dark:text-ink-300 flex-shrink-0 mt-0.5" />
                <div>
                  <p className="font-medium">You can continue while this finishes</p>
                  <p className="text-gray-700 dark:text-ink-200 mt-1">
                    Download will continue in the background.
                  </p>
                </div>
              </div>
            </motion.div>
          )}
        </AnimatePresence>

        <div className="w-full max-w-xs">
          <Button
            onClick={handleContinue}
            disabled={!parakeetDownloaded || isCompleting}
            className="w-full h-11 bg-primary hover:bg-primary/90 text-primary-foreground disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {(isCompleting || !parakeetDownloaded) ? (
              <Loader2 className="w-4 h-4 mr-2 animate-spin" />
            ) : (
              'Continue'
            )}
          </Button>
        </div>
      </div>
    </OnboardingContainer>
  );
}
