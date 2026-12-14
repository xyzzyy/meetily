import React, { useEffect, useState, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Mic, Sparkles, Check, Loader2, Download } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { OnboardingContainer } from '../OnboardingContainer';
import { useOnboarding } from '@/contexts/OnboardingContext';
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

const initialDownloadState = (done: boolean, totalMb: number): DownloadState => ({
  status: done ? 'completed' : 'waiting',
  progress: done ? 100 : 0,
  downloadedMb: 0,
  totalMb,
  speedMbps: 0,
});

export function DownloadProgressStep() {
  const {
    goNext, selectedSummaryModel, recommendedSummaryModel,
    parakeetDownloaded, setParakeetDownloaded,
    summaryModelDownloaded, setSummaryModelDownloaded,
    startBackgroundDownloads, completeOnboarding,
  } = useOnboarding();

  const [isMac, setIsMac] = useState(false);
  const [parakeetState, setParakeetState] = useState<DownloadState>(() => initialDownloadState(parakeetDownloaded, 670));
  const [summaryState, setSummaryState] = useState<DownloadState>(() => initialDownloadState(summaryModelDownloaded, 0));
  const [isCompleting, setIsCompleting] = useState(false);

  const parakeetStartedRef = useRef(false);
  const summaryStartedRef = useRef(false);
  const retryLocks = useRef({ parakeet: false, summary: false });

  const retryDownload = async (kind: 'parakeet' | 'summary') => {
    if (retryLocks.current[kind]) return;
    retryLocks.current[kind] = true;
    const setState = kind === 'parakeet' ? setParakeetState : setSummaryState;
    setState(prev => ({
      ...prev,
      status: kind === 'parakeet' ? 'waiting' : 'downloading',
      error: undefined,
      progress: 0,
      downloadedMb: 0,
      totalMb: kind === 'summary' ? getSummaryModelSizeMb(selectedSummaryModel || recommendedSummaryModel) : prev.totalMb,
      speedMbps: 0,
    }));
    try {
      if (kind === 'parakeet') {
        await invoke('parakeet_retry_download', { modelName: PARAKEET_MODEL });
      } else {
        if (!selectedSummaryModel) throw new Error('Summary model recommendation is not ready yet');
        await invoke('builtin_ai_download_model', { modelName: selectedSummaryModel });
      }
    } catch (error) {
      setState(prev => ({ ...prev, status: 'error', error: error instanceof Error ? error.message : 'Retry failed' }));
      toast.error(kind === 'parakeet' ? 'Download retry failed' : 'Summary model download retry failed', {
        description: 'Please check your connection and try again.',
      });
    } finally {
      setTimeout(() => { retryLocks.current[kind] = false; }, 2000);
    }
  };

  useEffect(() => {
    import('@tauri-apps/plugin-os')
      .then(({ platform }) => setIsMac(platform() === 'macos'))
      .catch(() => setIsMac(navigator.userAgent.includes('Mac')));
  }, []);

  useEffect(() => {
    if (parakeetStartedRef.current) return;
    parakeetStartedRef.current = true;
    if (!parakeetDownloaded) setParakeetState(prev => ({ ...prev, status: 'downloading' }));
    startBackgroundDownloads({ includeParakeet: true, includeSummary: false }).catch(error => {
      if (!parakeetDownloaded) setParakeetState(prev => ({ ...prev, status: 'error', error: String(error) }));
    });
  }, []);

  useEffect(() => {
    if (summaryStartedRef.current || !selectedSummaryModel) return;
    summaryStartedRef.current = true;
    if (!summaryModelDownloaded) {
      setSummaryState(prev => ({ ...prev, status: 'downloading', totalMb: getSummaryModelSizeMb(selectedSummaryModel) }));
      startBackgroundDownloads({ includeParakeet: false, includeSummary: true, summaryModel: selectedSummaryModel })
        .catch(error => setSummaryState(prev => ({ ...prev, status: 'error', error: String(error) })));
    }
  }, [selectedSummaryModel]);

  useEffect(() => {
    const unlisteners = [
      listen<ParakeetDownloadProgressEvent>('parakeet-model-download-progress', ({ payload }) => {
        if (payload.modelName !== PARAKEET_MODEL) return;
        if (payload.status === 'cancelled') {
          setParakeetState(prev => ({ ...prev, status: 'cancelled', progress: 0, downloadedMb: 0, speedMbps: 0 }));
          setParakeetDownloaded(false);
          return;
        }
        setParakeetState(prev => ({
          ...prev,
          status: payload.status === 'completed' ? 'completed' : 'downloading',
          progress: payload.progress,
          downloadedMb: payload.downloaded_mb ?? prev.downloadedMb,
          totalMb: payload.total_mb ?? prev.totalMb,
          speedMbps: payload.speed_mbps ?? prev.speedMbps,
        }));
        if (payload.status === 'completed') setParakeetDownloaded(true);
      }),
      listen<{ modelName: string }>('parakeet-model-download-complete', ({ payload }) => {
        if (payload.modelName === PARAKEET_MODEL) {
          setParakeetState(prev => ({ ...prev, status: 'completed', progress: 100 }));
          setParakeetDownloaded(true);
        }
      }),
      listen<{ modelName: string; error: string }>('parakeet-model-download-error', ({ payload }) => {
        if (payload.modelName === PARAKEET_MODEL) {
          setParakeetState(prev => ({ ...prev, status: 'error', error: payload.error }));
        }
      }),
    ];
    return () => { unlisteners.forEach(p => p.then(fn => fn())); };
  }, []);

  useEffect(() => {
    const unlisten = listen<{
      model: string; progress: number; downloaded_mb?: number; total_mb?: number;
      speed_mbps?: number; status: string; error?: string;
    }>('builtin-ai-download-progress', ({ payload }) => {
      if (!selectedSummaryModel || payload.model !== selectedSummaryModel) return;
      setSummaryState(prev => ({
        ...prev,
        status: payload.status === 'completed' ? 'completed' : payload.status === 'error' ? 'error' : 'downloading',
        progress: payload.progress,
        downloadedMb: payload.downloaded_mb ?? prev.downloadedMb,
        totalMb: (payload.total_mb ?? prev.totalMb) || getSummaryModelSizeMb(payload.model),
        speedMbps: payload.speed_mbps ?? prev.speedMbps,
        error: payload.status === 'error' ? payload.error : undefined,
      }));
      if (payload.status === 'completed' || payload.progress >= 100) setSummaryModelDownloaded(true);
    });
    return () => { unlisten.then(fn => fn()); };
  }, [selectedSummaryModel]);

  useEffect(() => {
    const modelForSize = selectedSummaryModel || recommendedSummaryModel;
    if (!modelForSize) return;
    setSummaryState(prev => ({
      ...prev,
      status: summaryModelDownloaded ? 'completed' : prev.status === 'completed' ? 'waiting' : prev.status,
      progress: summaryModelDownloaded ? 100 : prev.status === 'completed' ? 0 : prev.progress,
      totalMb: prev.totalMb || getSummaryModelSizeMb(modelForSize),
    }));
  }, [selectedSummaryModel, recommendedSummaryModel, summaryModelDownloaded]);

  const handleContinue = async () => {
    try {
      await invoke('parakeet_init');
      const actuallyAvailable = await invoke<boolean>('parakeet_has_available_models');
      if (actuallyAvailable && !parakeetDownloaded) {
        setParakeetDownloaded(true);
        setParakeetState(prev => ({ ...prev, status: 'completed', progress: 100 }));
      } else if (!actuallyAvailable && (parakeetState.status === 'error' || parakeetState.status === 'cancelled')) {
        toast.error('Transcription engine required', { description: 'Please retry the download before continuing.' });
        return;
      }
    } catch (error) {
      console.warn('[DownloadProgressStep] Failed to verify model:', error);
    }

    if (parakeetState.status !== 'completed' || summaryState.status !== 'completed') {
      toast.info('Downloads will continue in the background', {
        description: 'You can start using the app. Recording will be available once speech recognition is ready.',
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
        toast.error('Failed to complete setup', { description: 'Please try again.' });
        setIsCompleting(false);
      }
    }
  };

  const renderCard = (
    title: string,
    icon: React.ReactNode,
    state: DownloadState,
    modelSize: string,
    onRetry: () => void,
    sizeUnit = 'MB'
  ) => (
    <div className="bg-white dark:bg-ink-900 rounded-xl border border-gray-200 dark:border-ink-800 p-5">
      <div className="flex items-center justify-between mb-4">
        <div className="flex items-center gap-3">
          <div className="w-10 h-10 rounded-full bg-gray-100 dark:bg-ink-800 flex items-center justify-center">{icon}</div>
          <div>
            <h3 className="font-medium text-gray-900 dark:text-ink-100">{title}</h3>
            <p className="text-sm text-gray-500 dark:text-ink-400">{modelSize}</p>
          </div>
        </div>
        <div>
          {state.status === 'waiting' && <span className="text-sm text-gray-500 dark:text-ink-400">Waiting...</span>}
          {state.status === 'downloading' && <Loader2 className="w-5 h-5 text-gray-700 dark:text-ink-200 animate-spin" />}
          {state.status === 'completed' && (
            <div className="w-6 h-6 rounded-full bg-green-100 dark:bg-green-500/15 flex items-center justify-center">
              <Check className="w-4 h-4 text-green-600 dark:text-green-400" />
            </div>
          )}
          {state.status === 'error' && <span className="text-sm text-red-500 dark:text-red-400">Failed</span>}
          {state.status === 'cancelled' && <span className="text-sm text-gray-500 dark:text-ink-400">Cancelled</span>}
        </div>
      </div>

      {(state.status === 'downloading' || state.status === 'completed') && (
        <div className="space-y-2">
          <div className="w-full h-2 bg-gray-200 dark:bg-ink-800 rounded-full overflow-hidden">
            <div className="h-full bg-gradient-to-r from-gray-700 to-gray-900 dark:from-ink-300 dark:to-ink-100 rounded-full transition-all duration-300" style={{ width: `${state.progress}%` }} />
          </div>
          <div className="flex items-center justify-between text-sm">
            <span className="text-gray-600 dark:text-ink-300">{state.downloadedMb.toFixed(1)} {sizeUnit} / {state.totalMb.toFixed(1)} {sizeUnit}</span>
            <div className="flex items-center gap-2">
              {state.speedMbps > 0 && <span className="text-gray-500 dark:text-ink-400">{state.speedMbps.toFixed(1)} {sizeUnit}/s</span>}
              <span className="font-semibold text-gray-900 dark:text-ink-100">{Math.round(state.progress)}%</span>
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
            onClick={onRetry}
            className="mt-3 w-full h-9 px-4 bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-medium rounded-md transition-colors flex items-center justify-center gap-2"
          >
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
          {renderCard('Transcription Engine', <Mic className="w-5 h-5 text-gray-600 dark:text-ink-300" />, parakeetState, '~670 MB', () => retryDownload('parakeet'))}
          {renderCard('Summary Engine', <Sparkles className="w-5 h-5 text-gray-600 dark:text-ink-300" />, summaryState, getSummaryModelSizeLabel(selectedSummaryModel || recommendedSummaryModel), () => retryDownload('summary'), 'MiB')}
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
                  <p className="text-gray-700 dark:text-ink-200 mt-1">Download will continue in the background.</p>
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
            {isCompleting || !parakeetDownloaded ? <Loader2 className="w-4 h-4 mr-2 animate-spin" /> : 'Continue'}
          </Button>
        </div>
      </div>
    </OnboardingContainer>
  );
}
