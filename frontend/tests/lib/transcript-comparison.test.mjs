import { expect, test } from 'bun:test';
import { compareTranscriptText } from '../../src/lib/transcript-comparison';

test('preserves full text and marks only changed spans', () => {
  for (const [before, after] of [
    ['Andrew, feel free to drop or stay.', 'Enter feel free to drop.'],
    ['thank you', 'thank thank you'],
    ['', 'hello'],
    ['hello', ''],
    ['  hello\n\nworld ', 'hello world'],
    [Array(2000).fill('old ').join(''), Array(2000).fill('new ').join('')],
  ]) {
    const parts = compareTranscriptText(before, after);
    expect(parts.before.map(p => p.text).join('')).toBe(before);
    expect(parts.after.map(p => p.text).join('')).toBe(after);
  }
  const diff = compareTranscriptText('Andrew feel free to drop or stay', 'Enter feel free to drop');
  expect(diff.before.filter(p => p.changed).map(p => p.text).join('')).toMatch(/Andrew/);
  expect(diff.before.filter(p => p.changed).map(p => p.text).join('')).toMatch(/or stay/);
  expect(diff.after.filter(p => p.changed).map(p => p.text).join('')).toMatch(/Enter/);
  expect(diff.after.find(p => p.text.trim() === 'free')?.changed).toBe(false);
});
