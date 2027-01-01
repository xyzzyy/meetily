import { expect, test, type Page } from '@playwright/test';
import { collectAppErrors, serveProductionApp } from './support/production-app';
import { installUsageDesktop, summaryText, transcriptText } from './support/usage-desktop';

async function openMeeting(page: Page, {
  format = 'markdown', segmentCount = 1, summary = summaryText, longRowIndex,
  summaryProvider = 'ollama', refinementDuringLoad = false,
}: {
  format?: 'markdown' | 'blocknote' | 'empty';
  segmentCount?: number;
  summary?: string;
  longRowIndex?: number;
  summaryProvider?: 'ollama' | 'openai' | 'custom-openai';
  refinementDuringLoad?: boolean;
} = {}) {
    const errors = collectAppErrors(page);

    // Exercise the real production chunks. Only the desktop IPC boundary is
    // replaced; no React components, editors, or extensions are mocked.
    await installUsageDesktop(page);
    await page.addInitScript(({ format, transcriptText, summaryText, segmentCount, longRowIndex, summaryProvider, refinementDuringLoad }) => {
      const testSettings = {
        summaryKey: summaryProvider === 'openai' ? 'saved-test-key' : null as string | null,
        confirmRemoval: false,
        deletedProviders: [] as string[],
        customConfig: { endpoint: 'http://old-server:8000/v1', model: 'old-model', apiKey: null as string | null },
        modelRequests: [] as unknown[],
        modelDiscoveryError: false,
        savedModelConfig: null as unknown,
      };
      const fixture = (window as any).__meetilyUsageFixture;
      const desktop = (window as any).__TAURI_INTERNALS__;
      const original = desktop.invoke;
      let firstTranscriptRead = true;
      let modelsReady = false;
      let downloadQueries = 0;
      Object.assign(window, {
        __MEETILY_TEST_SETTINGS__: testSettings,
        __downloadTest: {
          setReady(value: boolean) { modelsReady = value; },
          queries() { return downloadQueries; },
          listenerCount(event: string) { return fixture.listenerCount(event); },
          emit(event: string, payload: unknown) { fixture.emit(event, payload); },
        },
      });
      desktop.invoke = async (command: string, args: Record<string, any> = {}) => {
        switch (command) {
          case 'api_get_meetings': return [{ id: 'saved-meeting', title: 'Saved planning meeting' }];
          case 'api_get_meeting_metadata': return {
            id: args.meetingId, title: 'Saved planning meeting',
            created_at: '2026-10-27T10:00:00Z', updated_at: '2026-10-27T10:00:00Z',
            folder_path: null,
          };
          case 'api_get_meeting_transcripts': {
            const stale = refinementDuringLoad && firstTranscriptRead;
            firstTranscriptRead = false;
            if (stale) {
              fixture.emit('diarization-progress', { meetingId: args.meetingId, status: 'completed', progress: 100 });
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
          case 'get_openai_models': return [{ id: 'test-model' }];
          case 'plugin:dialog|message': return testSettings.confirmRemoval ? 'Remove key' : 'Cancel';
          case 'api_delete_api_key':
            testSettings.deletedProviders.push(args.provider);
            if (args.provider === 'openai') testSettings.summaryKey = null;
            return null;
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
          case 'get_ollama_models':
          case 'api_list_templates': return [];
          default: return original(command, args);
        }
      };
    }, { format, transcriptText, summaryText: summary, segmentCount, longRowIndex, summaryProvider, refinementDuringLoad });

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
  test(`highlight keeps visible transcript rows in place (${segmentCount} rows)`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: segmentCount === 130 ? 'dark' : 'light' });
    const errors = await openMeeting(page, { segmentCount, summary: 'Follow-up [00:10-00:18]' });
    const target = page.locator('#segment-transcript-2');
    await expect(target).toBeVisible();
    const before = await transcriptPosition(page, 'segment-transcript-2');
    await page.locator('.transcript-ref').click();
    await expect(target).toHaveAttribute('data-highlighted', 'true');
    await expect(target).toHaveCSS('box-shadow', 'none');
    expectSamePosition(await transcriptPosition(page, 'segment-transcript-2'), before);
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
  { provider: 'Built-in summary', event: 'builtin-ai-download-progress', payload: { model: 'notice-test-model', progress: 99, status: 'downloading' } },
];
for (const download of downloadCases) {
  test(`${download.provider} notice recovers from a missed completion event`, async ({ page }) => {
    const errors = await openMeeting(page);
    await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
    await page.evaluate(download => (window as any).__downloadTest.emit(download.event, download.payload), download);
    const notice = page.locator('[data-sonner-toast]').filter({ has: page.getByRole('button', { name: 'Close download notice' }) });
    await expect(notice).toContainText('99%');
    await page.evaluate(() => (window as any).__downloadTest.setReady(true));
    await expect(notice).toContainText('Download complete', { timeout: 5000 });
    await expect(notice).toHaveCount(0, { timeout: 6000 });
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
  const download = downloadCases[1];
  await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
  const queries = await page.evaluate(() => (window as any).__downloadTest.queries());
  await page.evaluate(download => (window as any).__downloadTest.emit(download.event, { ...download.payload, progress: 100 }), download);
  await page.waitForFunction(count => (window as any).__downloadTest.queries() > count, queries);
  await expect(page.getByText('Download complete', { exact: true })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Close download notice' })).toBeVisible();
  expect(errors).toEqual([]);
});


test('a completion event updates the notice without waiting for the status poll', async ({ page }) => {
  const errors = await openMeeting(page);
  const download = downloadCases[0];
  await page.waitForFunction(event => (window as any).__downloadTest.listenerCount(event) > 0, download.event);
  const modelName = 'notice-event-sample';
  await page.evaluate(({ event, modelName }) => (window as any).__downloadTest.emit(event,
    { modelName, progress: 99, status: 'downloading' }), { event: download.event, modelName });
  const notice = page.locator('[data-sonner-toast]').filter({ hasText: modelName });
  await expect(notice).toContainText('99%');
  await page.evaluate(modelName => {
    (window as any).__downloadTest.setReady(false);
    (window as any).__downloadTest.emit('parakeet-model-download-complete', { modelName });
  }, modelName);
  await expect(notice).toContainText('Download complete');
  await notice.getByRole('button', { name: 'Close download notice' }).click();
  await expect(notice).toHaveCount(0);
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
