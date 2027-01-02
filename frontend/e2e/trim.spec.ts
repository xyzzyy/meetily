import { expect, test, type Page } from '@playwright/test';
import { serveProductionApp } from './support/production-app';
import { installUsageDesktop, meetingId, summaryText, transcriptText } from './support/usage-desktop';

const newText = 'Only the selected meeting audio.';

/** Open a saved meeting that has audio, a transcript, and a summary. */
async function openSavedMeeting(page: Page) {
  await page.addInitScript(({ transcriptText, summaryText }) => {
    localStorage.setItem('meetily-usage-fixture', JSON.stringify({
      recording: false, paused: false, title: '', history: [], calls: [], unexpected: [],
      meeting: { title: 'Saved planning meeting', transcripts: [
        { id: 'old', text: transcriptText, timestamp: '00:00', audio_start_time: 0, audio_end_time: 4 },
      ] },
      summary: { markdown: summaryText },
    }));
  }, { transcriptText, summaryText });
  await installUsageDesktop(page);
  await page.addInitScript(({ newText }) => {
    const desktop = (window as any).__TAURI_INTERNALS__;
    const original = desktop.invoke;
    let trimmed = false;
    let transcribed = false;
    let meetingId = '';
    const emit = (event: string, payload: Record<string, unknown>) =>
      original('plugin:event|emit', { event, payload: { meeting_id: meetingId, ...payload } });
    Object.assign(window, { __trimTest: {
      async finish(failure: boolean) {
        transcribed = !failure;
        if (failure) await emit('retranscription-error', { trim: true, trimmed: false, cancelled: false,
          error: 'The trim did not finish: Test model failure. The saved recording and transcript were kept.' });
        else {
          trimmed = true;
          await emit('recording-trimmed', {});
          await emit('retranscription-complete', { trimmed: true, warning: null });
        }
        await original('plugin:event|emit', { event: 'diarization-progress', payload: { meetingId, status: 'completed', progress: 100 } });
      },
    } });
    desktop.invoke = async (command: string, args: any = {}) => {
      if (command === 'whisper_get_available_models') return [{ name: 'large-v3', status: 'Available', size_mb: 3000 }];
      if (['funasr_init', 'nemotron_init', 'cohere_init'].includes(command)) return null;
      if (['funasr_get_available_models', 'nemotron_get_available_models', 'cohere_get_available_models'].includes(command)) return [];
      if (command === 'get_recording_trim_info') return 120;
      if (command === 'trim_and_retranscribe_command') {
        meetingId = args.meetingId;
        Object.assign(window, { __trimArgs: args });
        await emit('retranscription-progress', { stage: 'transcribing', progress_percentage: 25, message: 'Transcribing audio...' });
        return { meeting_id: meetingId };
      }
      const result = await original(command, args);
      if (command === 'api_get_meeting_metadata') return { ...result, folder_path: '/recordings/saved' };
      if (trimmed && command === 'api_get_summary') return { ...result, status: 'idle', data: null, start: null };
      if (trimmed && command === 'api_get_meeting_transcripts') return { has_more: false, total_count: transcribed ? 1 : 0,
        transcripts: transcribed ? [{ id: 'new', text: newText, timestamp: '00:00', audio_start_time: 0, audio_end_time: 40 }] : [] };
      return result;
    };
  }, { newText });
  await serveProductionApp(page);
  await page.goto(`https://meetily.test/meeting-details?id=${meetingId}`);
}

for (const failure of [false, true]) {
  test(`trim a saved recording and ${failure ? 'report a failed transcription' : 'show the new transcript'}`, async ({ page }) => {
    await openSavedMeeting(page);
    await expect(page.getByText(transcriptText, { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Trim saved recording', exact: true }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText('This cannot be undone.');
    const start = dialog.getByRole('spinbutton', { name: 'Start (seconds)', exact: true });
    const end = dialog.getByRole('spinbutton', { name: 'End (seconds)', exact: true });
    const submit = dialog.getByRole('button', { name: 'Trim and transcribe', exact: true });
    await expect(end).toHaveValue('120');
    await expect(submit).toBeDisabled();
    await start.fill('70');
    await end.fill('50');
    await expect(submit).toBeDisabled();
    await start.fill('10');
    await expect(dialog).toContainText('Keep 40.000 seconds.');
    await submit.click();
    await expect(dialog).toHaveCount(0);
    // Nothing is removed while the selected range is transcribed.
    await expect(page.getByText(transcriptText, { exact: true })).toBeVisible();
    expect(await page.evaluate(() => (window as any).__trimArgs.range)).toEqual({ start_seconds: 10, end_seconds: 50 });
    await page.evaluate(fail => (window as any).__trimTest.finish(fail), failure);
    if (failure) {
      await expect(page.getByText('Trim failed', { exact: true })).toBeVisible();
      await expect(page.getByText('The saved recording and transcript were kept', { exact: false })).toBeVisible();
      await expect(page.getByText(transcriptText, { exact: true })).toBeVisible();
    } else {
      await expect(page.getByText('Trim finished', { exact: true })).toBeVisible();
      await expect(page.getByText(newText, { exact: true })).toBeVisible();
      await expect(page.getByText(transcriptText, { exact: true })).toHaveCount(0);
      await expect(page.getByText(summaryText)).toHaveCount(0);
    }
  });
}
