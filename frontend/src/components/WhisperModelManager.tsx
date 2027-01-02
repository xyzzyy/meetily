import React from 'react';
import {
  ModelInfo,
  getModelIcon,
  formatFileSize,
  getModelPerformanceBadge,
  isQuantizedModel,
  getModelTagline,
  WhisperAPI,
} from '../lib/whisper';
import { Accordion, AccordionContent, AccordionItem, AccordionTrigger } from '@/components/ui/accordion';
import { useLocalModelManager } from '@/hooks/useLocalModelManager';
import {
  ModelListError,
  ModelListSkeleton,
  SelectedModelNote,
  TranscriptionModelCard,
  modelCardStatus,
} from './TranscriptionModelCard';

interface ModelManagerProps {
  selectedModel?: string;
  onModelSelect?: (modelName: string) => void;
  className?: string;
  autoSave?: boolean;
}

const WHISPER_EVENTS = {
  progress: 'model-download-progress',
  complete: 'model-download-complete',
  error: 'model-download-error',
};

const BASIC_MODEL_NAMES = ['small', 'medium-q5_0', 'large-v3-q5_0', 'large-v3-turbo', 'large-v3'];

const MODEL_NAME_MAP: Record<string, string> = {
  small: 'Small',
  'medium-q5_0': 'Medium',
  'large-v3-q5_0': 'Large V3 Compressed',
  'large-v3-turbo': 'Large V3 Turbo',
  'large-v3': 'Large V3',
};

const getDisplayName = (modelName: string) => MODEL_NAME_MAP[modelName] || `Whisper ${modelName}`;

export function ModelManager({
  selectedModel,
  onModelSelect,
  className = '',
  autoSave = false,
}: ModelManagerProps) {
  const {
    models, loading, error, cancellingModels, savingModel,
    selectModel, downloadModel, cancelDownload, deleteModel,
  } = useLocalModelManager<ModelInfo>({
    provider: 'localWhisper',
    selectedModel,
    onModelSelect,
    autoSave,
    displayName: getDisplayName,
    init: WhisperAPI.init,
    getAvailableModels: WhisperAPI.getAvailableModels,
    downloadModel: WhisperAPI.downloadModel,
    cancelDownload: WhisperAPI.cancelDownload,
    deleteModel: WhisperAPI.deleteCorruptedModel,
    events: WHISPER_EVENTS,
    pollCancelReconciliation: true,
  });

  if (loading) return <div className={className}><ModelListSkeleton rows={3} /></div>;
  if (error) return <div className={className}><ModelListError message={error} /></div>;

  const basicModels = models
    .filter(m => BASIC_MODEL_NAMES.includes(m.name))
    .sort((a, b) => BASIC_MODEL_NAMES.indexOf(a.name) - BASIC_MODEL_NAMES.indexOf(b.name));
  const advancedModels = models.filter(m => !BASIC_MODEL_NAMES.includes(m.name));

  const renderCard = (model: ModelInfo) => (
    <TranscriptionModelCard
      key={model.name}
      isShared={model.is_shared}
      displayName={getDisplayName(model.name)}
      icon={getModelIcon(model.accuracy)}
      description={getModelTagline(model.name, model.speed, model.accuracy)}
      details={[formatFileSize(model.size_mb), `${model.accuracy} accuracy`, `${model.speed} processing`]}
      badges={isQuantizedModel(model.name) && <QuantizationBadge modelName={model.name} />}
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

  return (
    <div className={`space-y-3 ${className}`}>
      <div className="space-y-3">{basicModels.map(renderCard)}</div>
      {advancedModels.length > 0 && (
        <Accordion type="single" collapsible className="w-full">
          <AccordionItem value="advanced-models">
            <AccordionTrigger><span className="text-lg">Advanced Models</span></AccordionTrigger>
            <AccordionContent><div className="space-y-3 pt-4">{advancedModels.map(renderCard)}</div></AccordionContent>
          </AccordionItem>
        </Accordion>
      )}
      <SelectedModelNote
        displayName={selectedModel ? getDisplayName(selectedModel) : undefined}
        ready={models.some(m => m.name === selectedModel && m.status === 'Available')}
      />
    </div>
  );
}

function QuantizationBadge({ modelName }: { modelName: string }) {
  const badge = getModelPerformanceBadge(modelName);
  const color = badge.color === 'green'
    ? 'bg-green-100 dark:bg-green-500/15 text-green-700 dark:text-green-300'
    : badge.color === 'orange'
      ? 'bg-orange-100 dark:bg-orange-500/15 text-orange-700 dark:text-orange-300'
      : 'bg-gray-100 dark:bg-ink-800 text-gray-700 dark:text-ink-200';
  return <span className={`px-2 py-0.5 rounded-full text-xs ${color}`}>{badge.label}</span>;
}
