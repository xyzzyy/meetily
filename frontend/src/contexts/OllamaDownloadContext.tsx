'use client';

import React, { createContext, useContext, useState, useMemo } from 'react';
import { useTauriEvent } from '@/hooks/useTauriEvent';
import { toast } from 'sonner';

interface OllamaDownloadContextType {
  downloadingModels: Set<string>;
  isDownloading: (modelName: string) => boolean;
  getProgress: (modelName: string) => number | undefined;
}

const OllamaDownloadContext = createContext<OllamaDownloadContextType | null>(null);

export const useOllamaDownload = () => {
  const context = useContext(OllamaDownloadContext);
  if (!context) {
    throw new Error('useOllamaDownload must be used within an OllamaDownloadProvider');
  }
  return context;
};

export function OllamaDownloadProvider({ children }: { children: React.ReactNode }) {
  const [progress, setProgress] = useState(() => new Map<string, number>());
  const [downloadingModels, setDownloadingModels] = useState(() => new Set<string>());

  function finish(model: string) {
    setProgress(previous => {
      if (!previous.has(model)) return previous;
      const next = new Map(previous);
      next.delete(model);
      return next;
    });
    setDownloadingModels(previous => {
      if (!previous.has(model)) return previous;
      const next = new Set(previous);
      next.delete(model);
      return next;
    });
  }

  useTauriEvent<{ modelName: string; progress: number }>('ollama-model-download-progress', ({ payload }) => {
    const { modelName, progress } = payload;
    setProgress(prev => prev.get(modelName) === progress ? prev : new Map(prev).set(modelName, progress));
    setDownloadingModels(prev => prev.has(modelName) ? prev : new Set(prev).add(modelName));
  });

  useTauriEvent<{ modelName: string }>('ollama-model-download-complete', ({ payload: { modelName } }) => {
    toast.success(`Model ${modelName} downloaded!`, { description: 'Model is now ready to use', duration: 4000 });
    finish(modelName);
  });

  useTauriEvent<{ modelName: string; error: string }>('ollama-model-download-error', ({ payload }) => {
    console.error('[OllamaDownloadContext] Download error:', payload.error);
    toast.error(`Download failed: ${payload.modelName}`, { description: payload.error, duration: 6000 });
    finish(payload.modelName);
  });

  const contextValue = useMemo<OllamaDownloadContextType>(() => ({
    downloadingModels,
    isDownloading: model => downloadingModels.has(model),
    getProgress: model => progress.get(model),
  }), [downloadingModels, progress]);

  return (
    <OllamaDownloadContext.Provider value={contextValue}>
      {children}
    </OllamaDownloadContext.Provider>
  );
}
