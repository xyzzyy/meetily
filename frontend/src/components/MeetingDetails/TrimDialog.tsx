import { useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Scissors } from 'lucide-react';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '../ui/dialog';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { Switch } from '../ui/switch';
import { useConfig } from '@/contexts/ConfigContext';
import { useEnhancementRun } from '@/contexts/EnhancementRunContext';
import { useSpeakerRefinementAvailability } from '@/hooks/useSpeakerRefinementAvailability';
import { useTranscriptionModels } from '@/hooks/useTranscriptionModels';
import { readEnhancementPreferences } from '@/lib/enhancement-preferences';
import { TranscriptionOptionsFields, findSelectedModelOption, useSupportedLanguage } from '../TranscriptionOptionsFields';

interface TrimDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  meetingId: string;
}

/** Choose the audio to keep. The trim and new transcription then run as an enhancement. */
export function TrimDialog({ open, onOpenChange, meetingId }: TrimDialogProps) {
  const { selectedLanguage, transcriptModelConfig, diarizationSettings, isLoadingDiarizationSettings } = useConfig();
  const { supported: refinementSupported, checking: checkingRefinement, unavailableReason } = useSpeakerRefinementAvailability();
  const { run, markStarted, markStartFailed } = useEnhancementRun();
  const speakerLabelsEnabled = !isLoadingDiarizationSettings && diarizationSettings.enabled;
  const preferences = readEnhancementPreferences();
  const { availableModels, selectedModelKey, setSelectedModelKey, loadingModels, modelNotice, fetchModels, resetSelection }
    = useTranscriptionModels(preferences.model ? preferences : transcriptModelConfig);
  const model = useMemo(() => findSelectedModelOption(selectedModelKey, availableModels), [selectedModelKey, availableModels]);
  const [language, setLanguage] = useState(selectedLanguage || 'auto');
  useSupportedLanguage(model, language, setLanguage);
  const canAssignSpeakers = speakerLabelsEnabled && (refinementSupported || model?.provider === 'nemotron');
  const [assignSpeakers, setAssignSpeakers] = useState(true);
  const [duration, setDuration] = useState<number | null>(null);
  const [start, setStart] = useState('0');
  const [end, setEnd] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);

  useEffect(() => {
    if (!open) return;
    let active = true;
    resetSelection();
    void fetchModels();
    setDuration(null);
    setStart('0');
    setEnd('');
    setError(null);
    invoke<number>('get_recording_trim_info', { meetingId })
      .then(value => { if (active) { setDuration(value); setEnd(String(value)); } })
      .catch(error => { if (active) setError(String(error)); });
    return () => { active = false; };
  }, [open, meetingId]);

  const from = Number(start);
  const to = Number(end);
  const validRange = duration !== null && start.trim() !== '' && end.trim() !== ''
    && Number.isFinite(from) && Number.isFinite(to) && from >= 0 && to > from && to <= duration
    && (from > 0 || to < duration);
  const blocked = starting || run?.status === 'running' || !validRange || loadingModels || !model
    || (speakerLabelsEnabled && checkingRefinement);

  const handleTrim = async () => {
    if (blocked || !model) return;
    setStarting(true);
    setError(null);
    markStarted(meetingId);
    try {
      await invoke('trim_and_retranscribe_command', {
        meetingId,
        range: { start_seconds: from, end_seconds: to },
        language: model.provider === 'parakeet' || language === 'auto' ? null : language,
        model: model.name,
        provider: model.provider,
        assignSpeakers: canAssignSpeakers && assignSpeakers,
      });
      onOpenChange(false);
    } catch (error) {
      markStartFailed(meetingId);
      setError(String(error));
    } finally {
      setStarting(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[450px] max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Scissors className="h-5 w-5 text-blue-600 dark:text-blue-400" />
            Trim recording
          </DialogTitle>
          <DialogDescription>
            Keep the selected range. This deletes the original recording, old speaker audio, transcript, and summary.
            Then the app creates a new transcript. This cannot be undone.
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4 py-4">
          <fieldset className="space-y-2" disabled={duration === null}>
            <legend className="text-sm font-medium">Audio to keep</legend>
            {duration === null ? !error && <p role="status">Loading recording duration...</p> : (
              <>
                <p className="text-xs text-muted-foreground">Recording length: {duration.toFixed(3)} seconds. Times start at zero.</p>
                <div className="grid grid-cols-2 gap-3">
                  <div>
                    <label htmlFor="trim-start" className="text-sm">Start (seconds)</label>
                    <Input id="trim-start" type="number" min="0" max={duration} step="0.001" value={start} onChange={event => setStart(event.target.value)} />
                  </div>
                  <div>
                    <label htmlFor="trim-end" className="text-sm">End (seconds)</label>
                    <Input id="trim-end" type="number" min="0" max={duration} step="0.001" value={end} onChange={event => setEnd(event.target.value)} />
                  </div>
                </div>
                <p className="text-xs text-muted-foreground" role="status">
                  {validRange ? `Keep ${(to - from).toFixed(3)} seconds.` : 'Select a shorter range. The end must be after the start.'}
                </p>
              </>
            )}
          </fieldset>

          <TranscriptionOptionsFields
            selectedModel={model}
            selectedLang={language}
            onLangChange={setLanguage}
            availableModels={availableModels}
            selectedModelKey={selectedModelKey}
            onModelKeyChange={setSelectedModelKey}
            loadingModels={loadingModels}
            modelNotice={modelNotice}
            showLanguageHint
            showModelHint
            spacingClass="space-y-3"
          />

          <div className="flex items-center justify-between gap-4 rounded-md border px-3 py-2">
            <div>
              <label htmlFor="trim-assign-speakers" className="text-sm font-medium">Assign speakers</label>
              <p className="text-xs text-muted-foreground">
                {!speakerLabelsEnabled ? 'Enable speaker labels in Settings to use this.'
                  : canAssignSpeakers ? 'Identify speakers in the new transcript.' : unavailableReason}
              </p>
            </div>
            <Switch id="trim-assign-speakers" checked={canAssignSpeakers && assignSpeakers}
              disabled={!canAssignSpeakers} onCheckedChange={setAssignSpeakers} />
          </div>

          {run?.status === 'running' && !starting && (
            <p className="text-sm text-amber-700 dark:text-amber-300" role="status">A meeting is being enhanced. Trim after it finishes.</p>
          )}
          {error && (
            <div className="bg-red-50 dark:bg-red-500/10 border border-red-200 dark:border-red-500/30 rounded-lg p-3">
              <p className="text-sm text-red-800 dark:text-red-200">{error}</p>
            </div>
          )}
        </div>

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>Cancel</Button>
          <Button className="bg-blue-600 hover:bg-blue-700" disabled={blocked} onClick={handleTrim}>
            <Scissors className="h-4 w-4 mr-2" />
            Trim and transcribe
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
