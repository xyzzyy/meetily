import { describe, expect, test } from 'bun:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { ConfidenceIndicator } from '../../src/components/ConfidenceIndicator';

describe('ConfidenceIndicator', () => {
  test('renders nothing when the engine gives no confidence', () => {
    expect(renderToStaticMarkup(<ConfidenceIndicator />)).toBe('');
    expect(renderToStaticMarkup(<ConfidenceIndicator confidence={undefined} />)).toBe('');
    expect(renderToStaticMarkup(<ConfidenceIndicator confidence={null} />)).toBe('');
  });
  test('renders the confidence dot when a score is present', () => {
    const html = renderToStaticMarkup(<ConfidenceIndicator confidence={0.85} />);
    expect(html).toContain('aria-label="Transcription confidence: 85%"');
    expect(html).toContain('bg-green-500');
  });
});
