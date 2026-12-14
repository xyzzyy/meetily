import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { confirm } from '@tauri-apps/plugin-dialog';
import { toast } from 'sonner';
import { useModelSelection } from '@/hooks/useModelSelection';
import { Button } from './ui/button';
import { TranscriptionModelCard, modelCardStatus } from './TranscriptionModelCard';

interface Model {
  name: string;
  display_name: string;
  size_mb: number;
  memory: string;
  supported: boolean;
  status: 'Available' | 'Missing' | { Downloading: { progress: number } };
}
interface Progress { model: string; phase: string; percent: number }

function formatSize(sizeMb: number): string {
  return sizeMb >= 1000 ? `${(sizeMb / 1000).toFixed(1)} GB` : `${sizeMb} MB`;
}

export function CohereModelManager({ selectedModel, onModelSelect, autoSave = false }: {
  selectedModel?: string;
  onModelSelect?: (model: string) => void;
  autoSave?: boolean;
}) {
  const [models, setModels] = useState<Model[]>();
  const [error, setError] = useState<string>();
  const [progress, setProgress] = useState<Progress>();
  const [cancelling, setCancelling] = useState(false);
  const { savingModel, selectModel } = useModelSelection({
    provider: 'cohere',
    autoSave,
    onModelSelect,
    displayName: name => models?.find(model => model.name === name)?.display_name ?? 'Cohere Transcribe 2',
  });
  const refresh = useCallback(async () => {
    try { setModels(await invoke<Model[]>('cohere_get_available_models')); }
    catch (e) { setError(String(e)); }
  }, []);
  useEffect(() => {
    let disposed = false;
    const listeners = Promise.all([
      listen<Progress>('cohere-download-progress', e => { if (!disposed) setProgress(e.payload); }),
      listen('cohere-download-finished', () => {
        if (!disposed) { setProgress(undefined); setCancelling(false); void refresh(); }
      }),
    ]);
    void refresh();
    return () => { disposed = true; void listeners.then(unlisten => unlisten.forEach(fn => fn())); };
  }, [refresh]);
  const download = async (model: Model) => {
    setProgress({ model: model.name, phase: 'Preparing download', percent: 0 });
    setError(undefined);
    try { await invoke('cohere_download_model', { model: model.name }); }
    catch (e) { setError(String(e)); }
    finally { setProgress(undefined); setCancelling(false); await refresh(); }
  };
  const remove = async (model: Model) => {
    // The saved selection would point at missing files until it is downloaded again.
    if (selectedModel === model.name && model.status === 'Available') {
      toast.error('Select another model before deleting this one');
      return;
    }
    const others = models?.some(other => other.name !== model.name && other.status === 'Available');
    const message = others
      ? `Delete ${model.display_name}? The shared runtime stays for the other Cohere Transcribe 2 model.`
      : `Delete ${model.display_name} with its runtime? This frees about ${formatSize(model.size_mb)}.`;
    if (!await confirm(message, { title: 'Delete Cohere Transcribe 2', kind: 'warning' })) return;
    try { await invoke('cohere_delete_model', { model: model.name }); await refresh(); }
    catch (e) { toast.error('Could not delete Cohere Transcribe 2', { description: String(e) }); }
  };
  const supported = models?.every(model => model.supported) ?? true;
  return <div className="space-y-3">
    <p className="text-sm text-muted-foreground">Cohere&apos;s open-weight Transcribe 2 models (Apache 2.0), run locally by CrispASR with no Python required. Audio stays on this device. Supports 14 languages, automatic language detection, and native word timestamps.</p>
    <button type="button" className="text-sm underline" onClick={() => void invoke('open_external_url', { url: 'https://huggingface.co/CohereLabs/cohere-transcribe-2.0' })}>Model and runtime details</button>
    {error && <p role="alert">{error}</p>}
    {!models && <Button onClick={() => { setError(undefined); void refresh(); }}>Load model list</Button>}
    {models && !supported && <p role="status">Cohere Transcribe 2 is not available on this platform yet.</p>}
    {supported && models?.map(model => {
      const active = progress?.model === model.name;
      return <TranscriptionModelCard key={model.name}
        displayName={model.display_name} selected={selectedModel === model.name}
        saving={savingModel === model.name} selectionLocked={!!savingModel}
        details={[`${formatSize(model.size_mb)} download`, model.memory]}
        status={active ? { kind: 'downloading', progress: progress.percent, label: progress.phase, cancelling } : modelCardStatus(model.status)}
        onSelect={() => selectModel(model.name)}
        onDownload={() => { if (progress) toast.error('Wait for the current Cohere Transcribe 2 download to finish'); else return download(model); }}
        onCancel={async () => { setCancelling(true); await invoke('cohere_cancel_download'); }}
        onDelete={() => remove(model)}
      />;
    })}
  </div>;
}
