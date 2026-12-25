'use client';

import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { message } from '@tauri-apps/plugin-dialog';
import { Switch } from '@/components/ui/switch';
import { Button } from '@/components/ui/button';
import { SettingsSection } from '@/components/settings/SettingsSection';
import { SettingsRow } from '@/components/settings/SettingsRow';
import { SettingsStatusBadge } from '@/components/settings/SettingsStatusBadge';
import { useConfig } from '@/contexts/ConfigContext';
import { useSpeakerRefinementAvailability } from '@/hooks/useSpeakerRefinementAvailability';
import { RememberedVoices } from '@/components/RememberedVoices';
import type { SpeakerModel } from '@/types/diarization';

const models = {
  wespeaker: ['WeSpeaker + Meetily preset', 'Use WeSpeaker CAM++ live and Community-1 with Meetily’s clustering settings after recording.'],
  nemotronInt8: ['Nemotron 3 INT8', 'Post-call analysis with 99 MB of model files. Supports up to eight speakers.'],
  nemotronFp16: ['Nemotron 3 FP16', 'Post-call analysis with 193 MB of model files. Supports up to eight speakers.'],
  pyannote: ['Pyannote Community-1', 'Use the same files as the Meetily preset with Pyannote’s default clustering settings.'],
} satisfies Record<SpeakerModel, [string, string]>;

type ModelStatus = { installedModels: SpeakerModel[]; embeddingInstalled: boolean };

export function SpeakerDiarizationSettings() {
  const { supported: refinementSupported, unavailableReason } = useSpeakerRefinementAvailability();
  const [status, setStatus] = useState<ModelStatus>({ installedModels: [], embeddingInstalled: false });
  const installed = status.installedModels;
  const [pending, setPending] = useState<SpeakerModel | null>(null);
  const [modelBusy, setModelBusy] = useState(false);
  const [downloadPercent, setDownloadPercent] = useState<number | null>(null);
  const {
    diarizationSettings,
    isLoadingDiarizationSettings,
    updateDiarizationSettings,
  } = useConfig();

  const active = refinementSupported ? diarizationSettings.model : 'wespeaker';
  const selected = pending ?? active;

  useEffect(() => {
    let disposed = false;
    const refreshStatus = () => {
      invoke<ModelStatus>('get_diarization_model_status')
        .then(status => { if (!disposed) setStatus(status); })
        .catch(error => console.error('[SpeakerDiarizationSettings] Model status failed:', error));
    };
    refreshStatus();

    const listenersPromise = Promise.all([
      listen<{ percent: number }>('diarization-model-download-progress', event => {
        if (!disposed) setDownloadPercent(event.payload.percent);
      }),
      listen('diarization-model-download-finished', () => {
        if (!disposed) {
          setDownloadPercent(null);
          refreshStatus();
        }
      }),
    ]);
    return () => {
      disposed = true;
      void listenersPromise.then(unlisteners => unlisteners.forEach(unlisten => unlisten()));
    };
  }, []);

  const downloadModel = async () => {
    setModelBusy(true);
    setDownloadPercent(0);
    try {
      await invoke('download_diarization_model', { model: selected });
      const status = await invoke<ModelStatus>('get_diarization_model_status');
      if (!status.installedModels.includes(selected)) {
        throw new Error('The speaker model is incomplete. Download it again.');
      }
      setStatus(status);
      if (selected !== active) update({ model: selected });
      setPending(null);
      setDownloadPercent(null);
    } catch (error) {
      setDownloadPercent(null);
      await message(String(error), { title: 'Speaker model download failed', kind: 'error' });
    } finally {
      setModelBusy(false);
    }
  };

  const deleteModel = async () => {
    setModelBusy(true);
    try {
      await invoke('delete_diarization_model');
      setStatus({ installedModels: [], embeddingInstalled: false });
    } catch (error) {
      await message(String(error), { title: 'Could not delete speaker model', kind: 'error' });
    } finally {
      setModelBusy(false);
    }
  };

  const update = (patch: Partial<typeof diarizationSettings>) => {
    updateDiarizationSettings({ ...diarizationSettings, ...patch })
      .catch(error => {
        console.error('[SpeakerDiarizationSettings] Failed to save:', error);
        void message(String(error), { title: 'Could not save speaker label settings', kind: 'error' });
      });
  };

  const showLiveLabels = diarizationSettings.showProvisionalLabels
    && diarizationSettings.mode !== 'post_call_only';
  const handleEnabledChange = (enabled: boolean) => update({
    enabled,
    mode: showLiveLabels ? 'live_plus_post_call' : 'post_call_only',
  });

  return (
    <SettingsSection
      title="Speaker labels"
      description="Identify who spoke. You can correct speaker labels after the meeting."
      badge={<SettingsStatusBadge tone="beta">Beta</SettingsStatusBadge>}
    >
      {refinementSupported && (
        <SettingsRow
          title="Diarization model"
          description={`${models[selected][1]} Enhance with Nemotron Transcribe uses its own speaker labels.`}
          control={
            <select
              aria-label="Diarization model"
              className="rounded-md border border-border bg-background px-3 py-2 text-sm"
              disabled={modelBusy || isLoadingDiarizationSettings}
              value={selected}
              onChange={event => {
                const model = event.target.value as SpeakerModel;
                if (installed.includes(model) || model === active) {
                  setPending(null);
                  if (model !== active) update({ model });
                } else {
                  setPending(model);
                }
              }}
            >
              {(Object.keys(models) as SpeakerModel[]).map(model => (
                <option key={model} value={model}>
                  {models[model][0]}{installed.includes(model) ? ' · Installed' : ''}
                </option>
              ))}
            </select>
          }
        />
      )}
      <SettingsRow
        title="Local speaker models"
        description={pending
          ? `Download to switch models. Current selection is ${models[active][0]}.`
          : 'WeSpeaker CAM++ provides live labels and recognizes remembered voices.'}
        control={installed.includes(selected) ? (
          <div className="flex items-center gap-2">
            <SettingsStatusBadge tone="local">Installed</SettingsStatusBadge>
            <Button variant="outline" size="sm" disabled={modelBusy} onClick={deleteModel}>Delete speaker models</Button>
          </div>
        ) : (
          <Button size="sm" disabled={modelBusy || isLoadingDiarizationSettings} onClick={downloadModel}>
            {downloadPercent !== null ? (downloadPercent === 0 || downloadPercent === 100 ? 'Preparing…' : `Downloading ${downloadPercent}%`) : pending ? 'Download and use' : 'Download model'}
          </Button>
        )}
      />

      <SettingsRow
        title="Enable speaker labels"
        description="Separate speakers in the transcript. Remembered voices can use names from earlier meetings."
        control={
          <Switch
            checked={diarizationSettings.enabled}
            disabled={modelBusy || isLoadingDiarizationSettings || (!status.embeddingInstalled && !diarizationSettings.enabled)}
            onCheckedChange={handleEnabledChange}
          />
        }
      />

      <SettingsRow
        title="Show speaker labels during recording"
        description="Show temporary labels during recording. Turn this off to hide all live speaker labels."
        control={
          <Switch
            checked={showLiveLabels}
            disabled={modelBusy || !diarizationSettings.enabled || isLoadingDiarizationSettings}
            onCheckedChange={(showProvisionalLabels) => update({
              showProvisionalLabels,
              mode: showProvisionalLabels ? 'live_plus_post_call' : 'post_call_only',
            })}
          />
        }
      />

      <SettingsRow
        title="Run post-call refinement automatically"
        description={unavailableReason || "Identify speakers when recording stops. If this is off, use Identify speakers in the meeting transcript."}
        control={
          <Switch
            checked={refinementSupported && diarizationSettings.postCallRefinementEnabled}
            disabled={modelBusy || !refinementSupported || !diarizationSettings.enabled || isLoadingDiarizationSettings}
            onCheckedChange={(postCallRefinementEnabled) => update({ postCallRefinementEnabled })}
          />
        }
      />

      <p className="text-sm text-muted-foreground">
        After a meeting, use Correct rows, Attribute or Merge in its transcript to fix who said what.
      </p>

      <RememberedVoices />
    </SettingsSection>
  );
}
