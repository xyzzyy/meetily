import { expect, test } from 'bun:test';
import {
  getSummaryModelSizeLabel,
  getSummaryModelSizeMb,
  resolveOnboardingSummaryModelStatus,
} from '../../src/lib/onboarding-summary-model';

test('legacy Gemma availability does not make an undownloaded selected Qwen model ready', () => {
  expect(resolveOnboardingSummaryModelStatus({
    selectedModel: 'qwen3.5:4b',
    recommendedModel: 'qwen3.5:4b',
    selectedModelReady: false,
  })).toEqual({
    selectedSummaryModel: 'qwen3.5:4b',
    summaryModelDownloaded: false,
  });
});

test('explicit selected model wins over a different recommendation', () => {
  expect(resolveOnboardingSummaryModelStatus({
    selectedModel: 'gemma3:1b',
    recommendedModel: 'qwen3.5:4b',
    selectedModelReady: true,
  })).toEqual({
    selectedSummaryModel: 'gemma3:1b',
    summaryModelDownloaded: true,
  });
});

test('recommended Qwen becomes the selected model when no model is selected yet', () => {
  expect(resolveOnboardingSummaryModelStatus({
    selectedModel: '',
    recommendedModel: 'qwen3.5:2b',
    selectedModelReady: true,
  })).toEqual({
    selectedSummaryModel: 'qwen3.5:2b',
    summaryModelDownloaded: true,
  });
});

test('resolves summary model sizes and labels', () => {
  expect(getSummaryModelSizeMb('gemma3:1b')).toBe(1019);
  expect(getSummaryModelSizeMb('unknown:model')).toBe(0);

  expect(getSummaryModelSizeLabel('qwen3.5:2b')).toBe('~1.2 GiB');
  expect(getSummaryModelSizeLabel('qwen3.5:4b')).toBe('~2.6 GiB');
  expect(getSummaryModelSizeLabel('unknown:model')).toBe('');
});
