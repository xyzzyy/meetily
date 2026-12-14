import { expect, test } from 'bun:test';
import { languagesForProvider } from '../../src/lib/funasr';
import { LANGUAGES } from '../../src/constants/languages';

test('Cohere Transcribe 2 offers its 14 supported languages plus native Auto Detect', () => {
  const choices = languagesForProvider('cohere', LANGUAGES);
  expect(choices.find(l => l.code === 'auto')?.name).toBe('Auto Detect (Original Language)');
  expect(choices.map(l => l.code).sort()).toEqual([
    'ar', 'auto', 'de', 'el', 'en', 'es', 'fr', 'it', 'ja', 'ko', 'nl', 'pl', 'pt', 'vi', 'zh',
  ]);
  expect(choices.some(l => l.code === 'auto-translate' || l.code === 'ru')).toBe(false);
});
