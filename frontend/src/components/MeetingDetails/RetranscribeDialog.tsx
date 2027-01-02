import React, { useState, useEffect, useRef, useMemo } from 'react';
import { RefreshCw, Loader2, AlertCircle, X } from 'lucide-react';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '../ui/dialog';
import { Button } from '../ui/button';
import { Switch } from '../ui/switch';
import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { useConfig } from '@/contexts/ConfigContext';
import { useSpeakerRefinementAvailability } from '@/hooks/useSpeakerRefinementAvailability';
import { useTranscriptionModels } from '@/hooks/useTranscriptionModels';
import { useEnhancementRun } from '@/contexts/EnhancementRunContext';
import { readEnhancementPreferences } from '@/lib/enhancement-preferences';
import { compareTranscriptText, transcriptReviewText } from '@/lib/transcript-comparison';
import {
  BatchProgressBar,
  TranscriptionOptionsFields,
  findSelectedModelOption,
  useSupportedLanguage,
} from '../TranscriptionOptionsFields';

interface RetranscribeDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  meetingId: string;
  meetingFolderPath: string | null;
}

interface RetranscriptionResult {
  meeting_id: string;
  segments_count: number;
  duration_seconds: number;
  language: string | null;
  warning?: string | null;
  trimmed?: boolean;
}

interface EnhancementReview {
  id: string;
  original: { transcript: string }[];
  proposed: { text: string }[];
  warnings: string[];
  model?: string;
  applied?: boolean;
}

interface RetranscriptionError {
  meeting_id: string;
  error: string;
  trim?: boolean;
}

export function RetranscribeDialog({
  open,
  onOpenChange,
  meetingId,
  meetingFolderPath,
}: RetranscribeDialogProps) {
  const { selectedLanguage, transcriptModelConfig, diarizationSettings, isLoadingDiarizationSettings } = useConfig();
  const { supported: refinementSupported, checking: checkingRefinement, unavailableReason } = useSpeakerRefinementAvailability();
  const speakerLabelsEnabled = !isLoadingDiarizationSettings && diarizationSettings.enabled;
  const { run, markStarted, markStartFailed, dismissFailure, cancelEnhancement } = useEnhancementRun();
  // The run continues in the background when the popup is minimized.
  const isProcessing = run?.meetingId === meetingId && run.status === 'running';
  const progress = isProcessing ? run.progress : null;
  const otherMeetingRunning = run?.status === 'running' && run.meetingId !== meetingId;
  const failedRunError = run?.meetingId === meetingId && run.status === 'failed' ? run.error : null;
  const [review, setReview] = useState<EnhancementReview | null>(null);
  const [isApplying, setIsApplying] = useState(false);
  const [loadingReview, setLoadingReview] = useState(false);
  const comparison = useMemo(() => review ? compareTranscriptText(
    transcriptReviewText(review.original.map(row => row.transcript)),
    transcriptReviewText(review.proposed.map(row => row.text))) : null, [review]);
  const [error, setError] = useState<string | null>(null);
  const [selectedLang, setSelectedLang] = useState(selectedLanguage || 'auto');

  const enhancementPreferences = readEnhancementPreferences();

  // Use centralized model fetching hook
  const {
    availableModels,
    selectedModelKey,
    setSelectedModelKey,
    loadingModels,
    modelNotice,
    fetchModels,
    resetSelection,
  } = useTranscriptionModels(enhancementPreferences.model
    ? enhancementPreferences : transcriptModelConfig);

  // Stable refs for callbacks to avoid listener re-registration
  const onOpenChangeRef = useRef(onOpenChange);
  useEffect(() => { onOpenChangeRef.current = onOpenChange; }, [onOpenChange]);

  // Track previous open state to only reset on closed→open transition
  const prevOpenRef = useRef(false);

  const selectedModelDetails = useMemo(
    () => findSelectedModelOption(selectedModelKey, availableModels),
    [selectedModelKey, availableModels]
  );
  const isParakeetModel = selectedModelDetails?.provider === 'parakeet';
  useSupportedLanguage(selectedModelDetails, selectedLang, setSelectedLang);
  const modelFindsSpeakers = selectedModelDetails?.provider === 'nemotron';
  const canAssignSpeakers = speakerLabelsEnabled && (refinementSupported || modelFindsSpeakers);
  const [assignSpeakers, setAssignSpeakers] = useState(canAssignSpeakers);

  // Reset state only when dialog transitions from closed to open
  // This prevents re-initialization when config changes while dialog is already open
  useEffect(() => {
    const wasOpen = prevOpenRef.current;
    prevOpenRef.current = open;

    if (open && !wasOpen) {
      resetSelection();
      // Show why a run that failed while minimized stopped.
      setError(failedRunError);
      if (failedRunError) dismissFailure(meetingId);
      setSelectedLang(selectedLanguage || 'auto');

      // Fetch available models using centralized hook
      fetchModels();
    }
  }, [open, selectedLanguage, transcriptModelConfig, fetchModels]);

  // Default to the app-wide speaker labels setting, including when it finishes
  // loading after the dialog is already open.
  useEffect(() => {
    if (open) setAssignSpeakers(canAssignSpeakers);
  }, [open, canAssignSpeakers]);

  useEffect(() => {
    if (!open) return;
    // Reopened mid-run: the saved review is from an earlier run. Completion loads the new one.
    if (isProcessing) { setReview(null); return; }
    let active = true;
    setLoadingReview(true);
    setReview(null);
    invoke<EnhancementReview | null>('get_enhancement_review', { meetingId })
      // After a failed run, an applied result belongs to an earlier run. Show only a pending one.
      .then(value => { if (active) setReview(failedRunError && value?.applied ? null : value); })
      .catch(error => { if (active) setError(String(error)); })
      .finally(() => { if (active) setLoadingReview(false); });
    return () => { active = false; };
  }, [open, meetingId]);

  const handleApplyReview = async () => {
    if (!review || isApplying) return;
    setIsApplying(true);
    setError(null);
    try {
      const warning = await invoke<string | null>('apply_enhancement_review', { meetingId, reviewId: review.id });
      if (warning) toast.warning(warning); else toast.success('Proposed transcript applied.');
      setReview(null);
      onOpenChangeRef.current(false);
    } catch (error) { setError(String(error)); }
    finally { setIsApplying(false); }
  };

  const handleKeepSaved = async () => {
    if (!review || isApplying) return;
    setIsApplying(true);
    try {
      if (review.applied) {
        const warning=await invoke<string | null>('undo_enhancement', {meetingId,reviewId:review.id});
        if (warning) toast.warning(warning); else toast.success('Enhancement undone.');
      } else await invoke('discard_enhancement_review', { meetingId, reviewId: review.id });
      setReview(null);
      onOpenChangeRef.current(false);
    } catch (error) { setError(String(error)); }
    finally { setIsApplying(false); }
  };

  // Listen for retranscription events
  useEffect(() => {
    if (!open) return;

    const unlisteners: UnlistenFn[] = [];
    const cleanedUpRef = { current: false };

    // Progress is tracked by EnhancementRunProvider so it survives minimizing.
    const setupListeners = async () => {
      // Completion event
      const unlistenComplete = await listen<RetranscriptionResult>(
        'retranscription-complete',
        async (event) => {
          if (event.payload.meeting_id === meetingId) {
            // A trim keeps no review: the removed text cannot come back.
            if (event.payload.trimmed) {
              if (event.payload.warning) toast.warning(event.payload.warning);
              else toast.success('The recording was trimmed and transcribed.');
              onOpenChangeRef.current(false);
              return;
            }
            try {
              const proposed = await invoke<EnhancementReview | null>('get_enhancement_review', { meetingId });
              if (event.payload.warning) toast.warning(event.payload.warning);
              else toast.success('Enhancement applied. Undo is available.');
              setReview(proposed);
              if (!proposed) setError('The proposed transcript could not be loaded. The saved transcript was kept.');
            } catch (error) { setError(String(error)); }
          }
        }
      );
      if (cleanedUpRef.current) {
        unlistenComplete();
        unlisteners.forEach(u => u());
        return;
      }
      unlisteners.push(unlistenComplete);

      // Error event
      const unlistenError = await listen<RetranscriptionError>(
        'retranscription-error',
        async (event) => {
          if (event.payload.meeting_id === meetingId) {
            // A failed trim is not a failed enhancement; its own notice reports it.
            if (event.payload.trim) {
              onOpenChangeRef.current(false);
              return;
            }
            setError(event.payload.error);
            setLoadingReview(true);
            try {
              const pending = await invoke<EnhancementReview | null>('get_enhancement_review', { meetingId });
              if (!cleanedUpRef.current) setReview(pending?.applied ? null : pending);
            } catch (error) {
              console.warn('Failed to load the pending enhancement:', error);
            } finally {
              if (!cleanedUpRef.current) setLoadingReview(false);
            }
          }
        }
      );
      if (cleanedUpRef.current) {
        unlistenError();
        unlisteners.forEach(u => u());
        return;
      }
      unlisteners.push(unlistenError);
    };

    setupListeners();

    return () => {
      cleanedUpRef.current = true;
      unlisteners.forEach((unlisten) => unlisten());
    };
  }, [open, meetingId]);

  const handleStartRetranscription = async () => {
    if (!meetingFolderPath) {
      setError('Meeting folder path not available');
      return;
    }

    if (review || loadingReview || otherMeetingRunning || (speakerLabelsEnabled && checkingRefinement)) return;

    if (loadingModels || !selectedModelDetails) {
      setError(loadingModels ? 'Wait for the models to load.' : 'Select an available transcription model.');
      return;
    }

    markStarted(meetingId);
    setError(null);

    try {
      const languageToSend = isParakeetModel ? null : selectedLang === 'auto' ? null : selectedLang;
      await invoke('start_retranscription_command', {
        meetingId,
        meetingFolderPath,
        language: languageToSend,
        model: selectedModelDetails.name,
        provider: selectedModelDetails.provider,
        assignSpeakers: canAssignSpeakers && assignSpeakers,
      });
    } catch (err: any) {
      markStartFailed(meetingId);
      const errorMsg = typeof err === 'string' ? err : (err?.message || String(err));
      setError(errorMsg);
    }
  };

  const handleCancel = async () => {
    if (isProcessing) {
      if (!(await cancelEnhancement())) return;
      toast.info('Retranscription cancelled');
    }
    onOpenChange(false);
  };

  // Closing during processing minimizes the popup; the run keeps going.
  const handleOpenChange = (newOpen: boolean) => {
    if (!newOpen && isApplying) {
      return;
    }
    onOpenChange(newOpen);
  };

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent
        className={review ? "sm:max-w-5xl" : "sm:max-w-[450px]"}
        minimizable={isProcessing}
      >
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            {review ? (review.applied ? 'Enhancement applied' : 'Enhancement result') : isProcessing ? (
              <>
                <Loader2 className="h-5 w-5 animate-spin text-blue-600 dark:text-blue-400" />
                Retranscribing...
              </>
            ) : error ? (
              <>
                <AlertCircle className="h-5 w-5 text-red-600 dark:text-red-400" />
                Enhancement failed
              </>
            ) : (
              <>
                <RefreshCw className="h-5 w-5 text-blue-600 dark:text-blue-400" />
                Enhance meeting
              </>
            )}
          </DialogTitle>
          <DialogDescription>
            {review ? (review.applied ? 'Compare the changes or undo this enhancement.' : 'This result was not applied. Your saved transcript was kept.') : isProcessing
              ? progress?.message || 'Processing audio...'
              : error
                ? 'The enhancement could not finish'
                : 'Improve text and timing from the recording. The result is applied automatically, and Undo is available.'}
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4 py-4">
          {!isProcessing && !error && !review && (
            <>
              {otherMeetingRunning && (
                <p className="text-sm text-amber-700 dark:text-amber-300" role="status">Another meeting is being enhanced. Start this one after it finishes.</p>
              )}
              <TranscriptionOptionsFields
                selectedModel={selectedModelDetails}
                selectedLang={selectedLang}
                onLangChange={setSelectedLang}
                availableModels={availableModels}
                selectedModelKey={selectedModelKey}
                onModelKeyChange={setSelectedModelKey}
                loadingModels={loadingModels}
                modelNotice={modelNotice}
                showLanguageHint
                showModelHint
                spacingClass="space-y-3"
              />
            </>
          )}

          {!isProcessing && !error && !review && (
            <div className="flex items-center justify-between gap-4 rounded-md border px-3 py-2">
              <div>
                <label htmlFor="enhance-assign-speakers" className="text-sm font-medium">Assign speakers</label>
                <p className="text-xs text-muted-foreground">
                  {!speakerLabelsEnabled ? 'Enable speaker labels in Settings to use this.' : modelFindsSpeakers ? 'Nemotron identifies speakers while it transcribes.' : unavailableReason || 'Identify speakers in the new transcript.'}
                </p>
              </div>
              <Switch id="enhance-assign-speakers" checked={canAssignSpeakers && assignSpeakers}
                disabled={!canAssignSpeakers} onCheckedChange={setAssignSpeakers} />
            </div>
          )}

          {isProcessing && progress && (
            <BatchProgressBar
              stage={progress.stage}
              progressPercentage={progress.progress_percentage}
              message={progress.message}
            />
          )}

          {review && comparison && (
            <>
              {review.model && <p className="text-sm">Model: {review.model}</p>}
              {review.warnings.map(warning => <p key={warning} className="text-sm text-amber-700 dark:text-amber-300">{warning}</p>)}
              <div className="grid max-h-[55vh] grid-cols-1 gap-4 overflow-y-auto md:grid-cols-2">
                <section aria-label="Previous transcript" className="rounded-md border p-3">
                  <h3 className="mb-3 font-medium">Previous transcript</h3>
                  <p className="whitespace-pre-wrap text-sm">{comparison.before.map((part, i) => <span key={i} className={part.changed ? 'bg-red-100 text-red-900 dark:bg-red-900/40 dark:text-red-100' : undefined}>{part.text}</span>)}</p>
                </section>
                <section aria-label="Enhanced transcript" className="rounded-md border p-3">
                  <h3 className="mb-3 font-medium">Enhanced transcript</h3>
                  <p className="whitespace-pre-wrap text-sm">{comparison.after.map((part, i) => <span key={i} className={part.changed ? 'bg-green-100 text-green-900 dark:bg-green-900/40 dark:text-green-100' : undefined}>{part.text}</span>)}</p>
                </section>
              </div>
            </>
          )}

          {error && (
            <div className="bg-red-50 dark:bg-red-500/10 border border-red-200 dark:border-red-500/30 rounded-lg p-3">
              <p className="text-sm text-red-800 dark:text-red-200">{error}</p>
            </div>
          )}
        </div>

        <DialogFooter>
          {review && (
            <>
              <Button variant="outline" disabled={isApplying} onClick={handleKeepSaved}>{review.applied ? 'Undo enhancement' : 'Keep saved transcript'}</Button>
              {review.applied && <Button variant="outline" disabled={isApplying} onClick={() => {setReview(null);setError(null);}}>Enhance again</Button>}
              {review.applied
                ? <Button disabled={isApplying} onClick={() => onOpenChange(false)}>Done</Button>
                : <Button disabled={isApplying} onClick={handleApplyReview}>{isApplying ? 'Applying...' : 'Apply proposed transcript'}</Button>}
            </>
          )}
          {!isProcessing && !error && !review && (
            <>
              <Button variant="outline" onClick={() => onOpenChange(false)}>
                Cancel
              </Button>
              <Button
                onClick={handleStartRetranscription}
                className="bg-blue-600 hover:bg-blue-700"
                disabled={loadingReview || otherMeetingRunning || !meetingFolderPath || loadingModels || !selectedModelDetails || (speakerLabelsEnabled && checkingRefinement)}
              >
                <RefreshCw className="h-4 w-4 mr-2" />
                Start enhancement
              </Button>
            </>
          )}
          {isProcessing && (
            <Button variant="outline" onClick={handleCancel}>
              <X className="h-4 w-4 mr-2" />
              Cancel
            </Button>
          )}
          {error && !review && (
            <>
              <Button variant="outline" onClick={() => onOpenChange(false)}>
                Close
              </Button>
              <Button
                disabled={loadingReview}
                onClick={() => setError(null)}
                variant="outline"
              >
                Try Again
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** The one Enhance popup. It lives above the pages so a minimized run can be reopened from anywhere. */
export function EnhancementDialog() {
  const { dialog, setDialogOpen } = useEnhancementRun();
  if (!dialog) return null;
  return (
    <RetranscribeDialog
      key={dialog.meetingId}
      open={dialog.open}
      onOpenChange={setDialogOpen}
      meetingId={dialog.meetingId}
      meetingFolderPath={dialog.meetingFolderPath}
    />
  );
}
