import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { confirm } from '@tauri-apps/plugin-dialog';
import { toast } from 'sonner';
import { useModelSelection } from '@/hooks/useModelSelection';
import { Button } from './ui/button';
import { TranscriptionModelCard, modelCardStatus } from './TranscriptionModelCard';

export interface RemoteRuntimeModel {
  name: string;
  display_name: string;
  size_mb: number;
  memory: string;
  supported: boolean;
  has_partial_download?: boolean;
  status: 'Available' | 'Missing' | { Downloading: { progress: number } };
}

interface Progress {
  model: string;
  phase: string;
  percent: number;
}

export interface RemoteRuntimeProviderConfig {
  provider: 'cohere' | 'nemotron';
  prefix?: 'cohere' | 'nemotron';
  label: string;
  deleteTitle?: string;
  deleteErrorTitle?: string;
  description: string;
  detailsUrl: string;
  unsupportedMessage: string;
  formatDetails: (model: RemoteRuntimeModel) => string[];
  deleteMessage: (model: RemoteRuntimeModel, hasOtherAvailable: boolean) => string;
}

export interface RemoteRuntimeModelManagerProps {
  selectedModel?: string;
  onModelSelect?: (model: string) => void;
  autoSave?: boolean;
}

export function RemoteRuntimeModelManager({
  config,
  selectedModel,
  onModelSelect,
  autoSave = false,
}: RemoteRuntimeModelManagerProps & { config: RemoteRuntimeProviderConfig }) {
  const prefix = config.prefix ?? config.provider;
  const deleteTitle = config.deleteTitle ?? `Delete ${config.label}`;
  const deleteErrorTitle = config.deleteErrorTitle ?? `Could not delete ${config.label}`;

  const [models, setModels] = useState<RemoteRuntimeModel[]>();
  const [error, setError] = useState<string>();
  const [progress, setProgress] = useState<Progress>();
  const [cancelling, setCancelling] = useState(false);

  const { savingModel, selectModel } = useModelSelection({
    provider: config.provider,
    autoSave,
    onModelSelect,
    displayName: name => models?.find(model => model.name === name)?.display_name ?? config.label,
  });

  const refresh = useCallback(async () => {
    try {
      setModels(await invoke<RemoteRuntimeModel[]>(`${prefix}_get_available_models`));
    } catch (e) {
      setError(String(e));
    }
  }, [prefix]);

  useEffect(() => {
    let disposed = false;
    const listeners = Promise.all([
      listen<Progress>(`${prefix}-download-progress`, e => {
        if (!disposed) setProgress(e.payload);
      }),
      listen(`${prefix}-download-finished`, () => {
        if (!disposed) {
          setProgress(undefined);
          setCancelling(false);
          void refresh();
        }
      }),
    ]);
    void refresh();
    return () => {
      disposed = true;
      void listeners.then(unlisten => unlisten.forEach(fn => fn()));
    };
  }, [prefix, refresh]);

  const download = async (model: RemoteRuntimeModel) => {
    setProgress({ model: model.name, phase: 'Preparing download', percent: 0 });
    setError(undefined);
    try {
      await invoke(`${prefix}_download_model`, { model: model.name });
    } catch (e) {
      const message = String(e);
      if (!message.includes('Download cancelled')) {
        setError(message);
      }
    } finally {
      setProgress(undefined);
      setCancelling(false);
      await refresh();
    }
  };

  const remove = async (model: RemoteRuntimeModel) => {
    if (selectedModel === model.name && model.status === 'Available') {
      toast.error('Select another model before deleting this one');
      return;
    }
    const others = !!models?.some(other => other.name !== model.name && other.status === 'Available');
    const message = config.deleteMessage(model, others);
    if (!(await confirm(message, { title: deleteTitle, kind: 'warning' }))) return;
    try {
      await invoke(`${prefix}_delete_model`, { model: model.name });
      await refresh();
    } catch (e) {
      toast.error(deleteErrorTitle, { description: String(e) });
    }
  };

  const supported = models?.every(model => model.supported) ?? true;
  return (
    <div className="space-y-3">
      <p className="text-sm text-muted-foreground">{config.description}</p>
      <button
        type="button"
        className="text-sm underline"
        onClick={() => void invoke('open_external_url', { url: config.detailsUrl })}
      >
        Model and runtime details
      </button>
      {error && <p role="alert">{error}</p>}
      {!models && <Button onClick={() => { setError(undefined); void refresh(); }}>Load model list</Button>}
      {models && !supported && <p role="status">{config.unsupportedMessage}</p>}
      {supported && models?.map(model => {
        const active = progress?.model === model.name;
        return (
          <TranscriptionModelCard
            key={model.name}
            displayName={model.display_name}
            selected={selectedModel === model.name}
            saving={savingModel === model.name}
            selectionLocked={!!savingModel}
            details={config.formatDetails(model)}
            status={active
              ? { kind: 'downloading', progress: progress.percent, label: progress.phase, cancelling }
              : modelCardStatus(model.status, { partial: model.has_partial_download })}
            onSelect={() => selectModel(model.name)}
            onDownload={() => {
              if (progress) toast.error(`Wait for the current ${config.label} download to finish`);
              else return download(model);
            }}
            onCancel={async () => {
              setCancelling(true);
              await invoke(`${prefix}_cancel_download`);
            }}
            onDelete={() => remove(model)}
          />
        );
      })}
    </div>
  );
}
