import { expect, test, type Page } from '@playwright/test';
import { collectAppErrors, serveProductionApp } from './support/production-app';

const transcriptText = 'We agreed to review the meeting notes on Friday.';
const summaryText = 'Review the meeting notes. [00:00-00:04]';

async function openMeeting(page: Page, {
  format = 'markdown', segmentCount = 1, summary = summaryText, longRowIndex,
  summaryProvider = 'ollama', refinementDuringLoad = false,
  ollamaModels = [], slowDelete, recentLanguages = [],
}: {
  format?: 'markdown' | 'blocknote' | 'empty';
  segmentCount?: number;
  summary?: string;
  longRowIndex?: number;
  summaryProvider?: 'ollama' | 'openai' | 'custom-openai';
  refinementDuringLoad?: boolean;
  ollamaModels?: { id: string; name: string; size: string; modified: string }[];
  slowDelete?: boolean;
  recentLanguages?: string[];
} = {}) {
    const errors = collectAppErrors(page);

    // Exercise the real production chunks. Only the desktop IPC boundary is
    // replaced; no React components, editors, or extensions are mocked.
    await page.addInitScript(({ format, transcriptText, summaryText, segmentCount, longRowIndex, summaryProvider, refinementDuringLoad, ollamaModels, slowDelete, recentLanguages }) => {
      const meetingTitles = new Map([['saved-meeting', 'Saved planning meeting']]);
      // Only the sidebar tests need a second meeting.
      if (slowDelete !== null) meetingTitles.set('other-meeting', 'Other planning meeting');
      const controls: { finishDelete?: () => void } = {};
      localStorage.setItem('summaryLanguageRecents', JSON.stringify(recentLanguages));
      let callbackId = 0;
      const callbacks = new Map<number, unknown>();
      const testSettings = {
        summaryKey: summaryProvider === 'openai' ? 'saved-test-key' : null as string | null,
        confirmRemoval: false,
        deletedProviders: [] as string[],
        customConfig: { endpoint: 'http://old-server:8000/v1', model: 'old-model', apiKey: null as string | null },
        modelRequests: [] as unknown[],
        modelDiscoveryError: false,
        savedModelConfig: null as unknown,
      };
      const listeners = new Map<number, { event: string; handler: number }>();
      let firstTranscriptRead = true;
      let modelsReady = false;
      let downloadQueries = 0;
      const store = new Map<string, unknown>();
      Object.assign(window, {
        __MEETILY_TEST_SETTINGS__: testSettings,
        __KEYBOARD_TEST__: controls,
        __downloadTest: {
          setReady(value: boolean) { modelsReady = value; },
          startMeasurement(available = true, modelName?: string) {
            const timing = { started: performance.now(), completed: null as number | null, removed: null as number | null };
            const observer = new MutationObserver(() => {
              const notices = [...document.querySelectorAll('[data-sonner-toast]')].filter(notice => !modelName || notice.textContent?.includes(modelName));
              if (timing.completed === null && notices.some(notice => notice.textContent?.includes('Download complete'))) timing.completed = performance.now();
              if (timing.completed !== null && notices.length === 0) { timing.removed = performance.now(); observer.disconnect(); }
            });
            observer.observe(document.body, { childList: true, subtree: true, characterData: true });
            modelsReady = available;
            return timing;
          },
          queries() { return downloadQueries; },
          listenerCount(event: string) { return [...listeners.values()].filter(listener => listener.event === event).length; },
          emit(event: string, payload: unknown) {
            listeners.forEach((listener, id) => {
              if (listener.event === event) (callbacks.get(listener.handler) as Function)?.({ event, id, payload });
            });
          },
        },
        __TAURI_OS_PLUGIN_INTERNALS__: {
          platform: 'macos', version: '15.0', family: 'unix', os_type: 'macos',
          arch: 'aarch64', eol: '\n', exe_extension: '',
        },
        __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener() {} },
        __TAURI_INTERNALS__: {
          metadata: {
            currentWindow: { label: 'main' },
            currentWebview: { label: 'main', windowLabel: 'main' },
          },
          transformCallback(callback: unknown) {
            callbacks.set(++callbackId, callback);
            return callbackId;
          },
          unregisterCallback(id: number) { callbacks.delete(id); },
          convertFileSrc(file: string) { return file; },
          async invoke(command: string, args: Record<string, any> = {}) {
            switch (command) {
              case 'plugin:event|listen': {
                const id = ++callbackId;
                listeners.set(id, { event: args.event, handler: args.handler });
                return id;
              }
              case 'plugin:event|unlisten': listeners.delete(args.eventId); return null;
              case 'plugin:event|emit':
              case 'plugin:window|set_theme':
              case 'set_language_preference':
              case 'plugin:store|save':
              case 'plugin:resources|close': return null;
              case 'plugin:store|load': return 1;
              case 'plugin:store|has': return store.has(args.key);
              case 'plugin:store|get': return [store.get(args.key), store.has(args.key)];
              case 'plugin:store|set': store.set(args.key, args.value); return null;
              case 'get_onboarding_status': return {
                completed: true, current_step: 1,
                model_status: { parakeet: 'downloaded', summary: 'downloaded' },
              };
              case 'check_first_launch': return false;
              case 'plugin:app|version': return '0.4.1';
              case 'api_get_meetings': return [...meetingTitles].map(([id, title]) => ({ id, title }));
              case 'api_delete_meeting':
                if (slowDelete) await new Promise<void>(resolve => { controls.finishDelete = resolve; });
                meetingTitles.delete(args.meetingId); return null;
              case 'api_search_transcripts': return [{ id: 'other-meeting', title: 'Other planning meeting', matchContext: 'An office discussion', timestamp: '10:00:00' }];
              case 'api_save_meeting_title': meetingTitles.set(args.meetingId, args.title); return null;
              case 'api_get_meeting_metadata': return {
                id: args.meetingId, title: meetingTitles.get(args.meetingId) || 'Saved planning meeting',
                created_at: '2026-10-27T10:00:00Z', updated_at: '2026-10-27T10:00:00Z',
                folder_path: null,
              };
              case 'api_get_meeting_transcripts': {
                const stale = refinementDuringLoad && firstTranscriptRead;
                firstTranscriptRead = false;
                if (stale) {
                  listeners.forEach((listener, id) => {
                    if (listener.event === 'diarization-progress') {
                      (callbacks.get(listener.handler) as Function)?.({ event: listener.event, id,
                        payload: { meetingId: args.meetingId, status: 'completed', progress: 100 } });
                    }
                  });
                }
                const offset = args.offset ?? 0;
                const count = Math.min(args.limit ?? 100, segmentCount - offset);
                return {
                  transcripts: Array.from({ length: count }, (_, index) => {
                    const number = offset + index;
                    return {
                      id: `transcript-${number + 1}`,
                      text: number === longRowIndex ? 'A long supporting transcript passage. '.repeat(180)
                        : number === 0 ? transcriptText : `Transcript row ${number + 1}. ${'More meeting detail. '.repeat(number % 3)}`,
                      timestamp: '10:00:00', audio_start_time: number * 10,
                      audio_end_time: number * 10 + 8, confidence: 0.98,
                      speaker_label: stale ? null : 'Speaker 1',
                    };
                  }),
                  has_more: offset + count < segmentCount, total_count: segmentCount,
                };
              }
              case 'api_get_summary': return {
                meeting_id: args.meetingId, meetingName: 'Saved planning meeting',
                status: format === 'empty' ? 'idle' : 'completed',
                start: null, end: null, error: null,
                data: format === 'empty' ? null : format === 'markdown'
                  ? { markdown: summaryText }
                  : { summary_json: [{
                    id: 'summary-1', type: 'paragraph',
                    content: [{ type: 'text', text: summaryText, styles: {} }],
                  }] },
              };
              case 'api_get_meeting_summary_language': return { language: null, storage: 'metadata' };
              case 'api_get_transcript_config': return { provider: 'localWhisper', model: 'large-v3', apiKey: null };
              case 'api_get_model_config': return {
                provider: summaryProvider, model: 'test-model', whisperModel: 'large-v3', apiKey: testSettings.summaryKey,
              };
              case 'api_get_api_key': return args.provider === 'openai' ? testSettings.summaryKey : null;
              case 'api_get_auto_generate_setting': return false;
              case 'api_get_custom_openai_config': return testSettings.customConfig;
              case 'get_custom_openai_models':
                testSettings.modelRequests.push(args);
                if (testSettings.modelDiscoveryError) throw new Error('Server unavailable');
                return ['local-mlx', 'local-gguf'];
              case 'api_save_custom_openai_config': testSettings.customConfig = args as typeof testSettings.customConfig; return null;
              case 'api_save_model_config': testSettings.savedModelConfig = args; return null;
              case 'api_set_auto_generate_setting': return null;
              case 'get_openai_models': return [{ id: 'test-model' }];
              case 'plugin:dialog|message': return testSettings.confirmRemoval ? 'Remove key' : 'Cancel';
              case 'api_delete_api_key':
                testSettings.deletedProviders.push(args.provider);
                if (args.provider === 'openai') testSettings.summaryKey = null;
                return null;
              case 'get_meeting_diarization_status': return null;
              case 'get_recording_preferences': return { preferred_mic_device: null, preferred_system_device: null };
              case 'get_diarization_settings': return { model: 'wespeaker', enabled: false, mode: 'off', showProvisionalLabels: false };
              case 'get_diarization_model_status': downloadQueries++; return { installed: modelsReady, downloading: !modelsReady, embeddingInstalled: modelsReady, installedModels: modelsReady ? ['wespeaker'] : [], refinementSupported: false };
              case 'whisper_get_available_models':
              case 'parakeet_get_available_models':
              case 'funasr_get_available_models':
              case 'nemotron_get_available_models': downloadQueries++; return [{
                name: 'notice-test-model', status: modelsReady ? 'Available' : { Downloading: { progress: 99 } },
              }];
              case 'builtin_ai_list_models': downloadQueries++; return [{
                name: 'notice-test-model', status: { type: modelsReady ? 'available' : 'downloading', progress: 99 },
              }];
              case 'get_ollama_download_status': downloadQueries++; return modelsReady ? 'completed' : 'downloading';
              case 'get_recording_state': return { is_recording: false, is_paused: false };
              case 'get_notification_settings': return { notification_preferences: { show_recording_started: true, show_recording_stopped: true } };
              case 'get_database_directory':
              case 'whisper_get_models_directory':
              case 'get_default_recordings_folder_path': return '/keyboard-test';
              case 'get_audio_devices': return [{ name: 'Test microphone', device_type: 'Input' }];
              case 'get_ollama_models': return ollamaModels;
              case 'get_meeting_speakers':
              case 'list_speaker_profiles':
              case 'api_list_templates': return [];
              default: throw new Error(`Unexpected desktop command: ${command}`);
            }
          },
        },
      });
    }, { format, transcriptText, summaryText: summary, segmentCount, longRowIndex, summaryProvider, refinementDuringLoad, ollamaModels, slowDelete: slowDelete ?? null, recentLanguages });

    await serveProductionApp(page);

    await page.goto('https://meetily.test/meeting-details?id=saved-meeting');
    await expect(page.getByRole('region', { name: 'Transcript', exact: true }).getByText(transcriptText, { exact: true })).toBeVisible();
    await expect(page.locator('main .h-screen > .flex-1 > .h-full')).toHaveCSS('transform', 'none');
    return errors;
}

test('a saved summary key can be removed from model settings', async ({ page }) => {
  const errors = await openMeeting(page, { summaryProvider: 'openai' });
  const settings = page.getByTitle('Summary Settings');
  await settings.click();
  const dialog = page.getByRole('dialog');
  const key = dialog.getByPlaceholder('Enter your API key');
  const remove = dialog.getByRole('button', { name: 'Remove saved API key' });
  await expect(key).toHaveValue('saved-test-key');
  await remove.click();
  await expect(key).toHaveValue('saved-test-key');

  await page.evaluate(() => {
    (window as any).__MEETILY_TEST_SETTINGS__.confirmRemoval = true;
  });
  await remove.click();
  await expect(key).toHaveValue('');
  await expect(remove).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(await page.evaluate(() => (window as any).__MEETILY_TEST_SETTINGS__.deletedProviders)).toEqual(['openai']);

  await page.keyboard.press('Escape');
  await settings.click();
  const reopened = page.getByRole('dialog');
  await expect(reopened.getByPlaceholder('Enter your API key')).toHaveValue('');
  await expect(reopened.getByRole('button', { name: 'Remove saved API key' })).toHaveCount(0);
  expect(errors).toEqual([]);
});

for (const format of ['markdown', 'blocknote', 'empty'] as const) {
  test(`opens a saved meeting with ${format} summary content`, async ({ page }) => {
    const errors = await openMeeting(page, { format });
    await expect(page.getByText(transcriptText, { exact: true })).toBeVisible();
    if (format === 'empty') {
      await expect(page.getByText('No Summary Generated Yet', { exact: true })).toBeVisible();
    } else {
      const editor = page.locator('.bn-editor');
      await expect(editor).toBeVisible();
      await expect(editor).toContainText(summaryText);
      await expect(editor).toHaveAttribute('contenteditable', 'true');
      await editor.locator('.transcript-ref').click();
      await expect(page.locator('#segment-transcript-1')).toHaveAttribute('data-highlighted', 'true');
      await editor.click();
      await page.keyboard.press('End');
      await page.keyboard.type(' Updated');
      await expect(editor).toContainText('Updated');
    }
    await expect(page.getByText('Application error:', { exact: false })).toHaveCount(0);
    expect(errors).toEqual([]);
  });
}

async function transcriptPosition(page: Page, targetId: string) {
  return page.locator(`#${targetId}`).evaluate(row => {
    const container = row.closest('[data-transcript-scroll-container]') as HTMLElement;
    const rect = row.getBoundingClientRect();
    const viewport = container.getBoundingClientRect();
    const text = row.querySelector('p')!.getBoundingClientRect();
    return {
      scrollTop: container.scrollTop,
      scrollHeight: container.scrollHeight,
      left: rect.left - viewport.left,
      top: rect.top - viewport.top,
      width: rect.width,
      height: rect.height,
      textLeft: text.left - viewport.left,
      textTop: text.top - viewport.top,
    };
  });
}

function expectSamePosition(actual: Record<string, number>, expected: Record<string, number>) {
  for (const key of Object.keys(expected)) expect(actual[key], key).toBeCloseTo(expected[key], 0);
}

for (const segmentCount of [4, 130]) {
  test(`highlight keeps visible transcript rows in place (${segmentCount} rows)`, async ({ page }, testInfo) => {
    await page.emulateMedia({ colorScheme: segmentCount === 130 ? 'dark' : 'light' });
    const errors = await openMeeting(page, { segmentCount, summary: 'Follow-up [00:10-00:18]' });
    const target = page.locator('#segment-transcript-2');
    await expect(target).toBeVisible();
    const before = await transcriptPosition(page, 'segment-transcript-2');
    await page.locator('.transcript-ref').click();
    await expect(target).toHaveAttribute('data-highlighted', 'true');
    await expect(target).toHaveCSS('box-shadow', 'none');
    expectSamePosition(await transcriptPosition(page, 'segment-transcript-2'), before);
    await page.screenshot({ path: testInfo.outputPath('reference-highlight.png') });
    await expect(target).not.toHaveAttribute('data-highlighted', 'true', { timeout: 1500 });
    expectSamePosition(await transcriptPosition(page, 'segment-transcript-2'), before);
    expect(errors).toEqual([]);
  });
}

test('a reference on a later page scrolls only the transcript and stays put on a second click', async ({ page }) => {
  const errors = await openMeeting(page, { segmentCount: 130, summary: 'Later discussion [20:00-20:08]' });
  const summary = page.getByRole('region', { name: 'Summary', exact: true });
  const before = await summary.boundingBox();
  await page.locator('.transcript-ref').click();
  const target = page.locator('#segment-transcript-121');
  await expect(target).toHaveAttribute('data-highlighted', 'true');
  await expect(target).toBeInViewport({ ratio: 1 });
  expect(await summary.boundingBox()).toEqual(before);
  const position = await transcriptPosition(page, 'segment-transcript-121');
  expect(position.scrollTop).toBeGreaterThan(0);
  await page.locator('.transcript-ref').click();
  expectSamePosition(await transcriptPosition(page, 'segment-transcript-121'), position);
  expect(errors).toEqual([]);
});

test('action item tables keep supporting text separate from the timestamp', async ({ page }) => {
  const errors = await openMeeting(page, { summary: [
    '| Owner | Task | Due | Reference Transcript Segment | Segment Time stamp |',
    '| --- | --- | --- | --- | --- |',
    '| Andrew | Review notes | Friday | We agreed to review the meeting notes on Friday. | [00:00-00:04] |',
  ].join('\n') });
  const table = page.locator('.bn-editor table');
  const cells = table.locator('tr').nth(1).locator('td');
  await expect(cells).toHaveCount(5);
  await expect(cells.nth(3)).toContainText(transcriptText);
  await expect(cells.nth(3).locator('.transcript-ref')).toHaveCount(0);
  await expect(cells.nth(4).locator('.transcript-ref')).toHaveCount(1);
  await cells.nth(4).locator('.transcript-ref').click();
  await expect(page.locator('#segment-transcript-1')).toHaveAttribute('data-highlighted', 'true');
  expect(errors).toEqual([]);
});

for (const { segmentCount, longRowIndex, timestamp } of [
  { segmentCount: 4, longRowIndex: 3, timestamp: '00:30' },
  { segmentCount: 130, longRowIndex: 120, timestamp: '20:00' },
]) {
  test(`long reference rows reveal their timestamp (${segmentCount} rows)`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 400 });
    const errors = await openMeeting(page, {
      segmentCount, longRowIndex, summary: `Long discussion [${timestamp}]`,
    });
    const target = page.locator(`#segment-transcript-${longRowIndex + 1}`);
    const label = target.getByText(`[${timestamp}]`, { exact: true });
    await expect(label).not.toBeInViewport();
    await page.locator('.transcript-ref').click();
    await expect(label).toBeInViewport({ ratio: 1 });
    const container = page.locator('[data-transcript-scroll-container]');
    await container.evaluate(element => { element.scrollTop += 40; });
    const position = await transcriptPosition(page, `segment-transcript-${longRowIndex + 1}`);
    await page.locator('.transcript-ref').click();
    expectSamePosition(await transcriptPosition(page, `segment-transcript-${longRowIndex + 1}`), position);
    expect(errors).toEqual([]);
  });
}


const downloadCases = [
  { provider: 'Parakeet', event: 'parakeet-model-download-progress', payload: { modelName: 'notice-test-model', progress: 99, status: 'downloading' } },
  { provider: 'Whisper', event: 'model-download-progress', payload: { modelName: 'notice-test-model', progress: 99 } },
  { provider: 'FUN-ASR', event: 'funasr-model-download-progress', payload: { modelName: 'notice-test-model', progress: 99, status: 'downloading' } },
  { provider: 'Nemotron', event: 'nemotron-download-progress', payload: { model: 'notice-test-model', percent: 99, phase: 'Install' } },
  { provider: 'Built-in summary', event: 'builtin-ai-download-progress', payload: { model: 'notice-test-model', progress: 99, status: 'downloading' } },
  { provider: 'Ollama', event: 'ollama-model-download-progress', payload: { modelName: 'notice-test-model', progress: 99 } },
  { provider: 'Speaker models', event: 'diarization-model-download-progress', payload: { percent: 99 } },
];
for (const download of downloadCases) {
  test(`${download.provider} notice recovers from a missed completion event`, async ({ page }, info) => {
    const errors = await openMeeting(page);
    await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
    await page.evaluate(download => (window as any).__downloadTest.emit(download.event, download.payload), download);
    const notice = page.locator('[data-sonner-toast]').filter({ has: page.getByRole('button', { name: 'Close download notice' }) });
    await expect(notice).toContainText('99%');
    await page.evaluate(() => { (window as any).__noticeTiming = (window as any).__downloadTest.startMeasurement(); });
    await expect(notice).toContainText('Download complete', { timeout: 5000 });
    await expect(notice).toHaveCount(0, { timeout: 6000 });
    const timing = await page.evaluate(() => (window as any).__noticeTiming);
    expect(timing.completed).not.toBeNull();
    expect(timing.removed).not.toBeNull();
    await info.attach('download-notice-latency', { body: JSON.stringify({
      provider: download.provider, browser: info.project.name, kind: 'status-recovery',
      ready_to_complete_ms: timing.completed - timing.started, ready_to_removed_ms: timing.removed - timing.started,
      boundary: 'Production DOM and Sonner; Tauri status replies mocked; no network transfer',
    }), contentType: 'application/json' });
    expect(errors).toEqual([]);
  });
}

test('closing a notice does not reopen it on the next progress update', async ({ page }) => {
  const errors = await openMeeting(page);
  const download = downloadCases[0];
  await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
  await page.evaluate(download => (window as any).__downloadTest.emit(download.event, download.payload), download);
  const close = page.getByRole('button', { name: 'Close download notice' });
  await expect(close).toBeVisible();
  await close.focus();
  await expect(close).toBeFocused();
  await page.keyboard.press('Enter');
  await page.evaluate(download => (window as any).__downloadTest.emit(download.event, { ...download.payload, progress: 99 }), download);
  await expect(close).toHaveCount(0);
  expect(errors).toEqual([]);
});

test('a completion in the same commit as another notice closing still updates', async ({ page }) => {
  const errors = await openMeeting(page);
  const download = downloadCases[0];
  await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
  for (const modelName of ['closing-notice', 'completing-notice']) {
    await page.evaluate(({ event, modelName }) => (window as any).__downloadTest.emit(event,
      { modelName, progress: 99, status: 'downloading' }), { event: download.event, modelName });
    await expect(page.locator('[data-sonner-toast]').filter({ hasText: modelName })).toContainText('99%');
  }
  // Sonner applies a dismissal two frames later. Emit in those frames so both updates share one commit.
  await page.evaluate(() => {
    const closing = [...document.querySelectorAll('[data-sonner-toast]')].find(notice => notice.textContent?.includes('closing-notice'));
    closing!.querySelector<HTMLButtonElement>('button[aria-label="Close download notice"]')!.click();
    requestAnimationFrame(() => requestAnimationFrame(() => (window as any).__downloadTest.emit(
      'parakeet-model-download-complete', { modelName: 'completing-notice' })));
  });
  await expect(page.locator('[data-sonner-toast]').filter({ hasText: 'completing-notice' })).toContainText('Download complete');
  expect(errors).toEqual([]);
});

test('100% summary progress waits for readiness confirmation', async ({ page }) => {
  const errors = await openMeeting(page);
  const download = downloadCases[4];
  await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
  const queries = await page.evaluate(() => (window as any).__downloadTest.queries());
  await page.evaluate(download => (window as any).__downloadTest.emit(download.event, { ...download.payload, progress: 100 }), download);
  await page.waitForFunction(count => (window as any).__downloadTest.queries() > count, queries);
  await expect(page.getByText('Download complete', { exact: true })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Close download notice' })).toBeVisible();
  expect(errors).toEqual([]);
});


test('a completion event updates the notice without waiting for the status poll', async ({ page }, info) => {
  const errors = await openMeeting(page);
  const download = downloadCases[0];
  await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
  const samples = process.env.CI ? 3 : 20;
  for (let sample = 0; sample < samples; sample++) {
    const modelName = `notice-event-sample-${sample}`;
    await page.evaluate(({ event, modelName }) => (window as any).__downloadTest.emit(event,
      { modelName, progress: 99, status: 'downloading' }), { event: download.event, modelName });
    const notice = page.locator('[data-sonner-toast]').filter({ hasText: modelName });
    await expect(notice).toContainText('99%');
    await page.evaluate(modelName => {
      (window as any).__noticeTiming = (window as any).__downloadTest.startMeasurement(false, modelName);
      (window as any).__downloadTest.emit('parakeet-model-download-complete', { modelName });
    }, modelName);
    await expect(notice).toContainText('Download complete');
    const timing = await page.evaluate(() => (window as any).__noticeTiming);
    expect(timing.completed).not.toBeNull();
    await info.attach('download-notice-latency', { body: JSON.stringify({
      provider: 'Parakeet', browser: info.project.name, kind: 'completion-event', sample,
      event_to_complete_ms: timing.completed - timing.started,
      boundary: 'Production DOM and Sonner; desktop event injected; no network transfer',
    }), contentType: 'application/json' });
    await notice.getByRole('button', { name: 'Close download notice' }).click();
    await expect(notice).toHaveCount(0);
  }
  expect(errors).toEqual([]);
});


test('LM Studio preset discovers and saves a local summary model', async ({ page }) => {
  const errors = await openMeeting(page, { summaryProvider: 'custom-openai' });
  await page.getByTitle('Summary Settings').click();
  await expect(page.locator('#custom-endpoint')).toHaveValue('http://old-server:8000/v1');
  await page.getByRole('button', { name: 'Use LM Studio', exact: true }).click();
  await expect(page.locator('#custom-endpoint')).toHaveValue('http://localhost:1234/v1');
  await expect(page.locator('#custom-api-key')).toHaveValue('');
  await page.getByRole('button', { name: 'Fetch Models', exact: true }).click();
  await page.locator('#custom-model-list').selectOption('local-mlx');
  await expect(page.locator('#custom-model')).toHaveValue('local-mlx');
  await page.screenshot({ path: test.info().outputPath('lm-studio-settings.png') });
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const saved = await page.evaluate(() => (window as any).__MEETILY_TEST_SETTINGS__);
  expect(saved.modelRequests).toEqual([{ endpoint: 'http://localhost:1234/v1', apiKey: null }]);
  expect(saved.customConfig).toMatchObject({ endpoint: 'http://localhost:1234/v1', model: 'local-mlx', apiKey: null });
  expect(saved.savedModelConfig).toMatchObject({ provider: 'custom-openai', model: 'local-mlx' });
  await page.getByTitle('Summary Settings').click();
  await expect(page.locator('#custom-model')).toHaveValue('local-mlx');
  await page.evaluate(() => { (window as any).__MEETILY_TEST_SETTINGS__.modelDiscoveryError = true; });
  await page.getByRole('button', { name: 'Fetch Models', exact: true }).click();
  await expect(page.getByRole('status').filter({ hasText: 'Cannot fetch models' })).toBeVisible();
  await expect(page.locator('#custom-model')).toHaveValue('local-mlx');
  await page.locator('#custom-model').fill('manual-model');
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();
  expect(errors.filter(error => !error.includes('Server unavailable'))).toEqual([]);
});

test('first transcript page shows labels when refinement finishes during its read', async ({ page }) => {
  const errors = await openMeeting(page, { segmentCount: 230, refinementDuringLoad: true });
  await expect(page.locator('#segment-transcript-1')).toContainText('Speaker 1');
  expect(errors).toEqual([]);
});

for (const slowDelete of [false, true]) {
  test(`keyboard navigation, title editing, and delete confirmation preserve focus (slow=${slowDelete})`, async ({ page, browserName }) => {
    // WebKit follows macOS policy: Option+Tab includes native buttons.
    const tab = (reverse = false) => page.keyboard.press(`${reverse ? 'Shift+' : ''}${browserName === 'webkit' ? 'Alt+' : ''}Tab`);
    const errors = await openMeeting(page, { slowDelete });
    await page.getByRole('button', { name: 'Expand sidebar', exact: true }).focus();
    await page.keyboard.press('Enter');
    const other = page.getByRole('button', { name: 'Other planning meeting', exact: true });
    await other.focus(); await page.keyboard.press('Space');
    await expect(page).toHaveURL(/id=other-meeting/);
    await expect(other).toHaveAttribute('aria-current', 'page');
    await other.focus(); await tab();
    const edit = page.getByRole('button', { name: 'Edit meeting title', exact: true }).last();
    await expect(edit).toBeFocused(); await page.keyboard.press('Enter');
    await expect(page.getByRole('dialog').getByLabel('Meeting Title')).toBeFocused();
    await page.keyboard.press('Escape'); await expect(edit).toBeFocused();
    await tab();
    const remove = page.getByRole('button', { name: 'Delete meeting', exact: true }).last();
    await expect(remove).toBeFocused(); await page.keyboard.press('Enter');
    const confirmation = page.getByRole('dialog', { name: 'Confirm Delete' });
    await expect(confirmation.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused();
    await tab(true);
    expect(await confirmation.evaluate(dialog => dialog.contains(document.activeElement))).toBe(true);
    await page.keyboard.press('Escape'); await expect(remove).toBeFocused();
    await page.keyboard.press('Enter'); await tab();
    await expect(confirmation.getByRole('button', { name: 'Delete', exact: true })).toBeFocused();
    await page.keyboard.press('Enter'); await expect(confirmation).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Collapse sidebar', exact: true })).toBeFocused();
    if (slowDelete) {
      await expect(other).toHaveCount(1);
      await page.evaluate(() => (window as any).__KEYBOARD_TEST__.finishDelete());
    }
    await expect(other).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Collapse sidebar', exact: true })).toBeFocused();
    expect(errors).toEqual([]);
  });
}

test('mouse-opened delete confirmation keeps focus off body and Settings clears meeting aria-current', async ({ page }) => {
  const errors = await openMeeting(page, { slowDelete: false });
  const toggle = page.getByRole('button', { name: 'Expand sidebar', exact: true });
  await toggle.click();
  const other = page.getByRole('button', { name: 'Other planning meeting', exact: true });
  await other.click();
  await expect(page).toHaveURL(/id=other-meeting/);
  await expect(other).toHaveAttribute('aria-current', 'page');

  await other.hover();
  const remove = page.getByRole('button', { name: 'Delete meeting', exact: true }).last();
  const focusedOnClick = remove.evaluate(button => new Promise<boolean>(resolve => {
    let focused = document.activeElement === button;
    const onFocus = () => { focused = true; };
    button.addEventListener('focus', onFocus, { once: true });
    button.addEventListener('click', () => {
      button.removeEventListener('focus', onFocus);
      resolve(focused);
    }, { once: true });
  }));
  await remove.click();
  const confirmation = page.getByRole('dialog', { name: 'Confirm Delete' });
  await expect(confirmation.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(confirmation).toHaveCount(0);
  expect(await page.evaluate(() => document.activeElement !== document.body && document.activeElement !== document.documentElement)).toBe(true);
  const expectedFocus = (await focusedOnClick)
    ? remove
    : page.getByRole('button', { name: 'Collapse sidebar', exact: true });
  await expect(expectedFocus).toBeFocused();

  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await expect(page).toHaveURL(/\/settings/);
  await expect(other).not.toHaveAttribute('aria-current', 'page');
  expect(errors).toEqual([]);
});

for (const format of ['markdown', 'blocknote'] as const) {
  test(`Alt+Enter follows the reference under the caret without changing ${format} text`, async ({ page }) => {
    const errors = await openMeeting(page, { format });
    const editor = page.locator('.bn-editor');
    const before = await editor.innerText();
    await editor.locator('.transcript-ref').first().evaluate(reference => {
      (reference.closest('.bn-editor') as HTMLElement).focus();
      const range = document.createRange(); range.setStart(reference.firstChild!, 3); range.collapse(true);
      const selection = window.getSelection()!; selection.removeAllRanges(); selection.addRange(range);
    });
    await page.keyboard.press('Alt+Enter');
    await expect(page.locator('#segment-transcript-1')).toHaveAttribute('data-highlighted', 'true');
    await expect(page.getByRole('region', { name: 'Transcript text', exact: true })).toBeFocused();
    expect(await editor.innerText()).toBe(before);
    await editor.focus(); await page.keyboard.press('ControlOrMeta+End');
    const beforeSpace = await editor.textContent();
    await page.keyboard.press('Space');
    expect(await editor.evaluate(element => element.contains(document.activeElement))).toBe(true);
    await expect.poll(() => editor.textContent()).not.toBe(beforeSpace);
    const beforeEnter = await editor.innerText();
    await page.keyboard.press('Enter');
    expect(await editor.evaluate(element => element.contains(document.activeElement))).toBe(true);
    await expect.poll(() => editor.innerText()).not.toBe(beforeEnter);
    expect(errors).toEqual([]);
  });
}

test('summary settings sections and password visibility work with the keyboard', async ({ page }) => {
  const errors = await openMeeting(page);
  await page.getByTitle('Summary Settings').focus(); await page.keyboard.press('Enter');
  const dialog = page.getByRole('dialog');
  const endpoint = dialog.getByRole('button', { name: 'Custom Endpoint (optional)', exact: true });
  await endpoint.focus(); await page.keyboard.press('Space');
  await expect(endpoint).toHaveAttribute('aria-expanded', 'true');
  await dialog.getByRole('combobox').first().focus(); await page.keyboard.press('Enter');
  await page.getByRole('option', { name: 'OpenAI', exact: true }).press('Enter');
  await expect(page.getByRole('listbox')).toHaveCount(0);
  await expect(dialog.getByRole('combobox').first()).toBeFocused();
  const visibility = dialog.getByRole('button', { name: 'Show API key', exact: true });
  await expect(visibility).not.toHaveAttribute('aria-pressed', /.*/);
  await visibility.focus(); await page.keyboard.press('Space');
  await expect(dialog.getByPlaceholder('Enter your API key')).toHaveAttribute('type', 'text');
  await expect(dialog.getByRole('button', { name: 'Hide API key', exact: true })).not.toHaveAttribute('aria-pressed', /.*/);
  await page.keyboard.press('Enter');
  await expect(dialog.getByPlaceholder('Enter your API key')).toHaveAttribute('type', 'password');
  await expect(dialog.getByRole('button', { name: 'Show API key', exact: true })).not.toHaveAttribute('aria-pressed', /.*/);
  // WebKit can report this browser notice when the provider list closes. It is not an app failure.
  expect(errors.filter(error => !error.startsWith('ResizeObserver loop'))).toEqual([]);
});


test('language picker focuses search and returns focus on Escape', async ({ page }) => {
  const errors = await openMeeting(page);
  const trigger = page.getByRole('button', { name: 'Set summary language' });
  await trigger.focus(); await page.keyboard.press('Enter');
  const picker = page.getByRole('dialog', { name: 'Pick summary language' });
  await expect(picker.getByRole('textbox', { name: 'Search summary languages' })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(picker).toHaveCount(0); await expect(trigger).toBeFocused();
  expect(errors).toEqual([]);
});

test('Ollama model selection works from card padding, size, Enter, and Space', async ({ page }) => {
  const errors = await openMeeting(page, { ollamaModels: [
    { id: 'one', name: 'test-model', size: '1 GB', modified: 'today' },
    { id: 'two', name: 'other-model', size: '2 GB', modified: 'today' },
  ] });
  await page.getByTitle('Summary Settings').focus(); await page.keyboard.press('Enter');
  const dialog = page.getByRole('dialog');
  const first = dialog.getByRole('button', { name: /test-model with a size of/ });
  const second = dialog.getByRole('button', { name: /other-model with a size of/ });
  await expect(first).toHaveAttribute('aria-pressed', 'true');
  const secondCard = dialog.locator('.bg-card').filter({ hasText: 'other-model' });
  await secondCard.click({ position: { x: 2, y: 2 } });
  await expect(second).toHaveAttribute('aria-pressed', 'true');
  await first.click();
  await secondCard.getByText('2 GB', { exact: true }).click();
  await expect(second).toHaveAttribute('aria-pressed', 'true');
  await first.click();
  await second.focus(); await page.keyboard.press('Space');
  await expect(second).toHaveAttribute('aria-pressed', 'true');
  await expect(first).toHaveAttribute('aria-pressed', 'false');
  await first.focus(); await page.keyboard.press('Enter');
  await expect(first).toHaveAttribute('aria-pressed', 'true');
  await expect(second).toHaveAttribute('aria-pressed', 'false');
  await page.evaluate(() => (window as any).__downloadTest.emit('ollama-model-download-progress', { modelName: 'other-model', progress: 42 }));
  await expect(second).toBeDisabled();
  await expect(second).toContainText('42%');
  await secondCard.click({ position: { x: 2, y: 2 }, force: true });
  await expect(first).toHaveAttribute('aria-pressed', 'true');
  await expect(second).toHaveAttribute('aria-pressed', 'false');
  expect(errors).toEqual([]);
});

for (const area of ['snippet', 'padding']) {
  test(`meeting search result ${area} opens the matching meeting`, async ({ page }) => {
    const errors = await openMeeting(page, { slowDelete: false });
    await page.getByRole('button', { name: 'Expand sidebar', exact: true }).click();
    const sidebar = page.locator('.fixed.top-0.left-0.h-screen');
    await expect(sidebar.locator(':scope > div.h-screen')).toHaveCSS('width', '256px');
    await sidebar.getByPlaceholder('Search meeting content...').fill('office');
    const snippet = sidebar.getByText('Match:', { exact: true }).locator('..');
    await expect(snippet).toContainText('An office discussion');
    // Hit the displayed snippet or padding, including the native button's stretched hit area.
    if (area === 'snippet') await snippet.click({ force: true });
    else await sidebar.locator('.group').filter({ hasText: 'Other planning meeting' }).click({ position: { x: 2, y: 2 }, force: true });
    await expect(page).toHaveURL(/id=other-meeting/);
    if (area === 'snippet') {
      await sidebar.getByRole('button', { name: 'Edit meeting title', exact: true }).click();
      await expect(page.getByRole('dialog').getByLabel('Meeting Title')).toBeFocused();
      await page.keyboard.press('Escape');
      await sidebar.getByRole('button', { name: 'Delete meeting', exact: true }).click();
      await expect(page.getByRole('dialog', { name: 'Confirm Delete' })).toBeVisible();
      await page.keyboard.press('Escape');
    }
    expect(errors).toEqual([]);
  });
}

test('adding the fifth quick language returns focus to the new language control', async ({ page }) => {
  const errors = await openMeeting(page, { recentLanguages: ['en', 'fr', 'de', 'es'] });
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('tab', { name: 'Summary', exact: true }).click();
  const add = page.getByRole('button', { name: 'Add language' });
  await add.focus(); await page.keyboard.press('Enter');
  const picker = page.getByRole('dialog', { name: 'Pick summary language' });
  await picker.getByRole('textbox', { name: 'Search summary languages' }).fill('Italian');
  await picker.getByRole('button', { name: /Italian/ }).press('Enter');
  await expect(add).toBeDisabled();
  await expect(page.getByRole('button', { name: 'Pin Italian as default', exact: true })).toBeFocused();
  expect(errors).toEqual([]);
});
