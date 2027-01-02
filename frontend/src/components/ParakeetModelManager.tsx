import React from 'react';
import {
  ParakeetAPI,
  ParakeetModelInfo,
  formatFileSize,
  getModelDisplayInfo,
  getModelDisplayName,
} from '../lib/parakeet';
import { useLocalModelManager } from '@/hooks/useLocalModelManager';
import {
  ModelListError,
  ModelListSkeleton,
  SelectedModelNote,
  TranscriptionModelCard,
  modelCardStatus,
} from './TranscriptionModelCard';

const RECOMMENDED_MODEL = 'parakeet-tdt-0.6b-v3-int8';

const PARAKEET_EVENTS = {
  progress: 'parakeet-model-download-progress',
  complete: 'parakeet-model-download-complete',
  error: 'parakeet-model-download-error',
};

interface ParakeetModelManagerProps {
  selectedModel?: string;
  onModelSelect?: (modelName: string) => void;
  className?: string;
  autoSave?: boolean;
}

export function ParakeetModelManager({
  selectedModel,
  onModelSelect,
  className = '',
  autoSave = false,
}: ParakeetModelManagerProps) {
  const {
    models, loading, error, cancellingModels, savingModel,
    selectModel, downloadModel, cancelDownload, deleteModel,
  } = useLocalModelManager<ParakeetModelInfo>({
    provider: 'parakeet',
    selectedModel,
    onModelSelect,
    autoSave,
    displayName: getModelDisplayName,
    init: ParakeetAPI.init,
    getAvailableModels: ParakeetAPI.getAvailableModels,
    downloadModel: ParakeetAPI.downloadModel,
    cancelDownload: ParakeetAPI.cancelDownload,
    deleteModel: ParakeetAPI.deleteCorruptedModel,
    events: PARAKEET_EVENTS,
  });

  if (loading) return <div className={className}><ModelListSkeleton rows={2} /></div>;
  if (error) return <div className={className}><ModelListError message={error} /></div>;

  const orderedModels = [
    ...models.filter(m => m.name === RECOMMENDED_MODEL),
    ...models.filter(m => m.name !== RECOMMENDED_MODEL),
  ];

  return (
    <div className={`space-y-3 ${className}`}>
      {orderedModels.map(model => {
        const displayInfo = getModelDisplayInfo(model.name);
        return (
          <TranscriptionModelCard
            key={model.name}
            isShared={model.is_shared}
            displayName={getModelDisplayName(model.name)}
            icon={displayInfo?.icon || '📦'}
            description={displayInfo?.tagline || model.description}
            details={[formatFileSize(model.size_mb), `${model.quantization} weights`]}
            recommended={model.name === RECOMMENDED_MODEL}
            selected={selectedModel === model.name}
            saving={savingModel === model.name}
            selectionLocked={savingModel !== null}
            status={modelCardStatus(model.status, {
              cancelling: cancellingModels.has(model.name),
              detail: progress => model.size_mb
                ? `${formatFileSize(Math.round(model.size_mb * progress / 100))} / ${formatFileSize(model.size_mb)}`
                : undefined,
            })}
            onSelect={() => selectModel(model.name)}
            onDownload={() => downloadModel(model.name)}
            onCancel={() => cancelDownload(model.name)}
            onDelete={() => deleteModel(model)}
          />
        );
      })}
      <SelectedModelNote
        displayName={selectedModel ? getModelDisplayName(selectedModel) : undefined}
        ready={models.some(m => m.name === selectedModel && m.status === 'Available')}
      />
    </div>
  );
}
