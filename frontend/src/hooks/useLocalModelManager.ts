import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { confirm } from '@tauri-apps/plugin-dialog';
import { toast } from 'sonner';
import type { CancelDownloadOutcome, ModelStatus } from '@/lib/whisper';
import { useModelSelection } from '@/hooks/useModelSelection';
import { errorMessage } from '@/components/TranscriptionModelCard';

export interface ManagedLocalModel {
  name: string;
  size_mb: number;
  status: ModelStatus;
  is_shared?: boolean;
}

interface UseLocalModelManagerOptions<T extends ManagedLocalModel> {
  provider: 'localWhisper' | 'parakeet';
  selectedModel?: string;
  onModelSelect?: (modelName: string) => void;
  autoSave: boolean;
  displayName: (modelName: string) => string;
  init: () => Promise<void>;
  getAvailableModels: () => Promise<T[]>;
  downloadModel: (modelName: string) => Promise<void>;
  cancelDownload: (modelName: string) => Promise<CancelDownloadOutcome>;
  deleteModel: (modelName: string) => Promise<string>;
  events: { progress: string; complete: string; error: string };
  pollCancelReconciliation?: boolean;
}

const isDownloadingStatus = (status: ModelStatus | undefined) =>
  typeof status === 'object' && status !== null && 'Downloading' in status;

export function useLocalModelManager<T extends ManagedLocalModel>(options: UseLocalModelManagerOptions<T>) {
  const {
    provider, selectedModel, onModelSelect, autoSave, displayName,
    init, getAvailableModels, downloadModel: apiDownload, cancelDownload: apiCancel,
    deleteModel: apiDelete, events, pollCancelReconciliation = false,
  } = options;

  const [models, setModels] = useState<T[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [listenersReady, setListenersReady] = useState(false);
  const [downloadingModels, setDownloadingModels] = useState<Set<string>>(new Set());
  const [cancellingModels, setCancellingModels] = useState<Set<string>>(new Set());
  const { savingModel, selectModel } = useModelSelection({ provider, autoSave, onModelSelect, displayName });

  const progressThrottleRef = useRef<Map<string, { progress: number; timestamp: number }>>(new Map());
  const latestStatusRef = useRef<Map<string, ModelStatus>>(new Map());
  const reconcileModelsRef = useRef<Set<string>>(new Set());
  const reconcileTimersRef = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
  const deletionPendingRef = useRef(false);
  const initializedRef = useRef(false);

  const removeFromSet = (setter: React.Dispatch<React.SetStateAction<Set<string>>>, name: string) =>
    setter(prev => { const next = new Set(prev); next.delete(name); return next; });

  const clearCancelling = useCallback((modelName: string) => {
    reconcileModelsRef.current.delete(modelName);
    const timer = reconcileTimersRef.current.get(modelName);
    if (timer !== undefined) {
      clearTimeout(timer);
      reconcileTimersRef.current.delete(modelName);
    }
    removeFromSet(setCancellingModels, modelName);
  }, []);

  const setModelStatus = useCallback((modelName: string, status: ModelStatus) => {
    latestStatusRef.current.set(modelName, status);
    setModels(prev => prev.map(m => (m.name === modelName ? { ...m, status } : m)));
  }, []);

  const downloadModel = useCallback(async (modelName: string) => {
    if (downloadingModels.has(modelName) || cancellingModels.has(modelName)) return;
    clearCancelling(modelName);
    setDownloadingModels(prev => new Set([...prev, modelName]));
    setModelStatus(modelName, { Downloading: { progress: 0 } });
    try {
      await apiDownload(modelName);
    } catch (err) {
      removeFromSet(setDownloadingModels, modelName);
      setModelStatus(modelName, { Error: errorMessage(err) || 'Download failed' });
    }
  }, [apiDownload, cancellingModels, clearCancelling, downloadingModels, setModelStatus]);

  const downloadRef = useRef(downloadModel);
  downloadRef.current = downloadModel;

  useEffect(() => {
    let disposed = false;
    let registered: Array<() => void> = [];

    const setup = async () => {
      const results = await Promise.allSettled([
        listen<{ modelName: string; progress: number; status?: string }>(events.progress, (ev) => {
          const { modelName, progress, status } = ev.payload;
          if (status === 'cancelled') {
            progressThrottleRef.current.delete(modelName);
            clearCancelling(modelName);
            removeFromSet(setDownloadingModels, modelName);
            setModelStatus(modelName, 'Missing');
            toast.info(`${displayName(modelName)} download cancelled`, { duration: 3000 });
            return;
          }
          const nextStatus: ModelStatus = status === 'completed' ? 'Available' : { Downloading: { progress } };
          latestStatusRef.current.set(modelName, nextStatus);
          const now = Date.now();
          const prev = progressThrottleRef.current.get(modelName);
          if (!prev || now - prev.timestamp > 300 || Math.abs(progress - prev.progress) >= 5) {
            progressThrottleRef.current.set(modelName, { progress, timestamp: now });
            setModelStatus(modelName, nextStatus);
          }
        }),
        listen<{ modelName: string }>(events.complete, (ev) => {
          const { modelName } = ev.payload;
          clearCancelling(modelName);
          removeFromSet(setDownloadingModels, modelName);
          progressThrottleRef.current.delete(modelName);
          setModelStatus(modelName, 'Available');
          // A finished download is always a Branch copy.
          setModels(prev => prev.map(m => (m.name === modelName ? { ...m, is_shared: false } : m)));
          toast.success(`${displayName(modelName)} is ready`, {
            description: 'Select it to use it for transcription.',
            duration: 4000,
          });
        }),
        listen<{ modelName: string; error: string }>(events.error, (ev) => {
          const { modelName, error: errText } = ev.payload;
          clearCancelling(modelName);
          removeFromSet(setDownloadingModels, modelName);
          progressThrottleRef.current.delete(modelName);
          setModelStatus(modelName, { Error: errText });
          toast.error(`Failed to download ${displayName(modelName)}`, {
            description: errText,
            duration: 6000,
            action: { label: 'Retry', onClick: () => downloadRef.current(modelName) },
          });
        }),
      ]);

      const unlisteners = results.flatMap(r => (r.status === 'fulfilled' ? [r.value] : []));
      const failed = results.find((r): r is PromiseRejectedResult => r.status === 'rejected');
      if (disposed || failed) {
        unlisteners.forEach(fn => fn());
        if (!disposed && failed) {
          setError(errorMessage(failed.reason) || 'Failed to listen for model updates');
          setLoading(false);
        }
        return;
      }
      registered = unlisteners;
      setListenersReady(true);
    };

    void setup();
    return () => {
      disposed = true;
      registered.forEach(fn => fn());
      reconcileTimersRef.current.forEach(clearTimeout);
      reconcileTimersRef.current.clear();
      reconcileModelsRef.current.clear();
    };
  }, [clearCancelling, displayName, events.complete, events.error, events.progress, setModelStatus]);

  useEffect(() => {
    if (initializedRef.current || !listenersReady) return;
    initializedRef.current = true;
    (async () => {
      try {
        setLoading(true);
        await init();
        const list = (await getAvailableModels()).map(m => ({
          ...m,
          status: latestStatusRef.current.get(m.name) ?? m.status,
        }));
        setModels(list);
        setDownloadingModels(new Set(list.filter(m => isDownloadingStatus(m.status)).map(m => m.name)));
      } catch (err) {
        const msg = errorMessage(err) || 'Failed to load models';
        setError(msg);
        toast.error('Failed to load transcription models', { description: msg, duration: 5000 });
      } finally {
        setLoading(false);
      }
    })();
  }, [getAvailableModels, init, listenersReady]);

  const reconcileCancellation = (modelName: string) => {
    if (reconcileModelsRef.current.has(modelName)) return;
    reconcileModelsRef.current.add(modelName);
    setCancellingModels(prev => new Set([...prev, modelName]));

    const reconcile = async () => {
      try {
        const list = await getAvailableModels();
        if (!reconcileModelsRef.current.has(modelName)) return;
        const model = list.find(c => c.name === modelName);
        if (model && !isDownloadingStatus(model.status)) {
          clearCancelling(modelName);
          removeFromSet(setDownloadingModels, modelName);
          setModels(list);
          progressThrottleRef.current.delete(modelName);
          toast.info(
            model.status === 'Available'
              ? `${displayName(modelName)} download completed before cancellation`
              : `${displayName(modelName)} download cancelled`,
            { duration: 3000 }
          );
          return;
        }
      } catch (err) {
        console.warn('Failed to reconcile pending download cancellation:', err);
      }
      if (!reconcileModelsRef.current.has(modelName)) return;
      reconcileTimersRef.current.set(modelName, setTimeout(() => {
        reconcileTimersRef.current.delete(modelName);
        void reconcile();
      }, 1000));
    };
    void reconcile();
  };

  const cancelDownload = async (modelName: string) => {
    const label = displayName(modelName);
    if (!pollCancelReconciliation) setCancellingModels(prev => new Set([...prev, modelName]));
    try {
      const outcome = await apiCancel(modelName);
      if (outcome === 'pending') {
        if (pollCancelReconciliation) reconcileCancellation(modelName);
        toast.info(`Cancelling ${label}...`, {
          description: 'The download is still shutting down. Retry will be available when cleanup completes.',
          duration: 4000,
        });
      } else if (pollCancelReconciliation) {
        reconcileCancellation(modelName);
      } else {
        clearCancelling(modelName);
        const list = await getAvailableModels();
        list.forEach(m => latestStatusRef.current.set(m.name, m.status));
        setModels(list);
        setDownloadingModels(new Set(list.filter(m => isDownloadingStatus(m.status)).map(m => m.name)));
      }
    } catch (err) {
      clearCancelling(modelName);
      toast.error('Failed to cancel download', { description: errorMessage(err), duration: 4000 });
    }
  };

  const deleteModel = async (model: T) => {
    const label = displayName(model.name);
    if (selectedModel === model.name && model.status === 'Available') {
      toast.error('Select another model before deleting this one');
      return;
    }
    if (deletionPendingRef.current) return;
    deletionPendingRef.current = true;
    try {
      const confirmed = await confirm(
        `Delete transcription model ${label}? This will remove it from disk.`,
        { title: 'Delete transcription model?', kind: 'warning', okLabel: 'Delete', cancelLabel: 'Cancel' }
      );
      if (!confirmed) return;
      await apiDelete(model.name);
      const list = await getAvailableModels();
      list.forEach(m => latestStatusRef.current.set(m.name, m.status));
      setModels(list);
      toast.success(`${label} deleted`, { description: 'Model removed to free up space', duration: 3000 });
    } catch (err) {
      toast.error(`Failed to delete ${label}`, { description: errorMessage(err) || 'Delete failed', duration: 4000 });
    } finally {
      deletionPendingRef.current = false;
    }
  };

  return {
    models, loading, error, cancellingModels, savingModel,
    selectModel, downloadModel, cancelDownload, deleteModel,
  };
}
