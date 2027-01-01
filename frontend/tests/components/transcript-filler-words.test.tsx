import { describe, expect, test } from 'bun:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { TooltipProvider } from '../../src/components/ui/tooltip';
import { VirtualizedTranscriptView } from '../../src/components/VirtualizedTranscriptView';

function renderTranscript(text: string) {
  return renderToStaticMarkup(<TooltipProvider><VirtualizedTranscriptView
    enableStreaming={false}
    segments={[{ id: 't1', text, timestamp: 0, endTime: 1 }]}
  /></TooltipProvider>);
}

describe('transcript filler sound removal', () => {
  test('keeps words that are ordinary in supported languages', () => {
    expect(renderTranscript('Um das zu tun')).toContain('Um das zu tun');
    expect(renderTranscript('er ist hier')).toContain('er ist hier');
    expect(renderTranscript('ah ja')).toContain('ah ja');
    expect(renderTranscript('oh nein')).toContain('oh nein');
  });

  test('keeps uppercase letters that can be a name', () => {
    expect(renderTranscript('UH is a name')).toContain('UH is a name');
  });

  test('still removes non-word filler sounds', () => {
    const uh = renderTranscript('uh hello');
    expect(uh).toContain('hello');
    expect(uh).not.toContain('uh hello');
    const hmm = renderTranscript('hmm hello');
    expect(hmm).toContain('hello');
    expect(hmm).not.toContain('hmm hello');
  });
});
