import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { MeetingSummary } from '../../src/types';
import { installFakeTimers } from '../helpers/fake-timers';

// Runs the real save hook with the real summary view. Only the BlockNote library is faked.
const paths = {
  core: '@tauri-apps/api/core',
  toast: 'sonner',
  dynamic: 'next/dynamic',
  blocknote: '@blocknote/react',
  shadcn: '@blocknote/shadcn',
  sidebar: '../../src/components/Sidebar/SidebarProvider',
  theme: '../../src/contexts/ThemeContext',
};
const originals = {
  core: { ...await import('@tauri-apps/api/core') },
  toast: { ...await import('sonner') },
  dynamic: { ...await import('next/dynamic') },
  blocknote: { ...await import('@blocknote/react') },
  shadcn: { ...await import('@blocknote/shadcn') },
  sidebar: { ...await import('../../src/components/Sidebar/SidebarProvider') },
  theme: { ...await import('../../src/contexts/ThemeContext') },
};
afterAll(() => {
  for (const key of Object.keys(paths) as (keyof typeof paths)[]) mock.module(paths[key], () => originals[key]);
});

const block = (text: string) => ({ id: 'a', type: 'paragraph', content: [{ type: 'text', text }], children: [] });
const textOf = (blocks: any[]) => blocks.map(item => item.content[0].text).join('\n');

let convert: (blocks: any[]) => Promise<string>;
const editor = {
  document: [] as any[],
  tryParseMarkdownToBlocks: async (markdown: string) => [block(markdown)],
  replaceBlocks: (_old: any[], blocks: any[]) => { editor.document = blocks; },
  blocksToMarkdownLossy: (blocks: any[]) => convert(blocks),
};
const saves: { summary: any; finish: () => Promise<void>; fail: () => Promise<void> }[] = [];
const invoke = mock((command: string, args: any) => {
  if (command !== 'api_save_meeting_summary') throw new Error(`Unexpected command: ${command}`);
  return new Promise<void>((resolve, reject) => {
    saves.push({
      summary: args.summary,
      finish: () => act(async () => { resolve(); }),
      fail: () => act(async () => { reject(new Error('Disk full')); }),
    });
  });
});
const success = mock(() => {});
const failure = mock(() => {});
const MarkdownEditor = (_props: any) => null;
const JsonEditor = (_props: any) => null;
const sidebar = { setCurrentMeeting: () => {}, setMeetings: () => {}, meetings: [] };

mock.module(paths.core, () => ({ ...originals.core, invoke }));
mock.module(paths.toast, () => ({ toast: { success, error: failure } }));
mock.module(paths.dynamic, () => ({ default: () => JsonEditor }));
mock.module(paths.blocknote, () => ({ ...originals.blocknote, useCreateBlockNote: () => editor }));
mock.module(paths.shadcn, () => ({ ...originals.shadcn, BlockNoteView: MarkdownEditor }));
mock.module(paths.sidebar, () => ({ useSidebar: () => sidebar }));
mock.module(paths.theme, () => ({ useTheme: () => ({ resolvedTheme: 'light' }) }));

const { useMeetingData } = await import('../../src/hooks/meeting-details/useMeetingData');
const { BlockNoteSummaryView } = await import('../../src/components/AISummary/BlockNoteSummaryView');

const meeting = { id: 'meeting-a', title: 'Meeting A', transcripts: [] };
let data: ReturnType<typeof useMeetingData>;
let renderer: ReactTestRenderer;

function Page({ summaryData, editorVisible = true }: { summaryData: MeetingSummary; editorVisible?: boolean }) {
  data = useMeetingData({ meeting, summaryData });
  return editorVisible ? (
    <BlockNoteSummaryView
      ref={data.blockNoteSummaryRef}
      summaryData={data.aiSummary}
      onSave={data.handleSaveSummary}
      onSummaryChange={data.handleSummaryChange}
      onDirtyChange={data.handleEditorDirtyChange}
    />
  ) : null;
}

const originalError = console.error;
let fakeTimers: ReturnType<typeof installFakeTimers>;
beforeEach(() => {
  // The legacy editor needs a document for its listeners.
  fakeTimers = installFakeTimers();
  convert = async blocks => textOf(blocks);
  saves.length = 0;
  success.mockClear();
  failure.mockClear();
  console.error = () => {};
});
afterEach(async () => {
  await act(async () => renderer.unmount());
  fakeTimers.restore();
  console.error = originalError;
});

async function open(summaryData: MeetingSummary) {
  await act(async () => { renderer = create(<Page summaryData={summaryData} />); });
  // The view ignores editor changes for 100 ms while the loaded content settles.
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 120)); });
}
async function show(props: Parameters<typeof Page>[0]) {
  await act(async () => { renderer.update(<Page {...props} />); });
}
async function type(text: string) {
  await act(async () => {
    const json = renderer.root.findAllByType(JsonEditor);
    if (json.length) {
      json[0].props.onChange([block(text)]);
    } else {
      editor.document = [block(text)];
      renderer.root.findByType(MarkdownEditor).props.onChange();
    }
  });
}
async function save() {
  await act(async () => { void data.saveAllChanges(); });
}
const jsonContent = () => textOf(renderer.root.findByType(JsonEditor).props.initialContent);
const markdownEditors = () => renderer.root.findAllByType(MarkdownEditor).length;
const original = { markdown: 'Original' };

describe('editing a summary while a save is in flight', () => {
  test('the first save of a Markdown summary keeps a newer edit open and dirty', async () => {
    await open(original);
    await type('Edit A');
    await save();
    await type('Edit B');
    await saves[0].finish();

    expect(textOf(saves[0].summary.summary_json)).toBe('Edit A');
    expect(markdownEditors()).toBe(1);
    expect(textOf(editor.document)).toBe('Edit B');
    expect(data.isSummaryDirty).toBe(true);
    expect(data.blockNoteSummaryRef.current?.isDirty).toBe(true);
    expect(data.isSaving).toBe(false);

    await save();
    await saves[1].finish();
    expect(textOf(saves[1].summary.summary_json)).toBe('Edit B');
    expect(jsonContent()).toBe('Edit B');
    expect(data.isSummaryDirty).toBe(false);
    expect(data.blockNoteSummaryRef.current?.isDirty).toBe(false);
  });

  test('a Markdown summary saved without a newer edit keeps the saved content', async () => {
    await open(original);
    await type('Edit A');
    expect(data.isSummaryDirty).toBe(true);
    await save();
    await saves[0].finish();
    expect(jsonContent()).toBe('Edit A');
    expect(data.isSummaryDirty).toBe(false);
    expect(success).toHaveBeenCalledTimes(1);

    await show({ summaryData: original, editorVisible: false });
    await show({ summaryData: original });
    expect(jsonContent()).toBe('Edit A');
    await save();
    await saves[1].finish();
    expect(textOf(saves[1].summary.summary_json)).toBe('Edit A');
  });

  test('an edit made during the Markdown conversion is newer than the save', async () => {
    await open(original);
    await type('Edit A');
    let finishConversion!: () => void;
    convert = blocks => new Promise(resolve => { finishConversion = () => resolve(textOf(blocks)); });
    await save();
    await type('Edit B');
    await act(async () => { finishConversion(); });
    await saves[0].finish();
    expect(textOf(saves[0].summary.summary_json)).toBe('Edit A');
    expect(textOf(editor.document)).toBe('Edit B');
    expect(markdownEditors()).toBe(1);
    expect(data.isSummaryDirty).toBe(true);
  });

  test('a BlockNote summary stays dirty until its newer edit is saved', async () => {
    await open({ summary_json: [block('Original')] } as unknown as MeetingSummary);
    await type('Edit A');
    await save();
    await type('Edit B');
    await saves[0].finish();
    expect(data.isSummaryDirty).toBe(true);
    await save();
    await saves[1].finish();
    expect(textOf(saves[1].summary.summary_json)).toBe('Edit B');
    expect(data.isSummaryDirty).toBe(false);
  });

  test('an editor that mounts again after a newer edit was discarded shows the saved content', async () => {
    await open(original);
    await type('Edit A');
    await save();
    await type('Edit B');
    await saves[0].finish();
    await show({ summaryData: original, editorVisible: false });
    await show({ summaryData: original });
    expect(jsonContent()).toBe('Edit A');
    expect(data.isSummaryDirty).toBe(false);
  });

  test('a failed save keeps the newest edit dirty and can be retried', async () => {
    await open(original);
    await type('Edit A');
    await save();
    await type('Edit B');
    await saves[0].fail();
    expect(failure).toHaveBeenCalledTimes(1);
    expect(data.isSummaryDirty).toBe(true);
    await save();
    await saves[1].finish();
    expect(jsonContent()).toBe('Edit B');
    expect(data.isSummaryDirty).toBe(false);
  });

  test('a second save does not overlap the first', async () => {
    await open(original);
    await type('Edit A');
    await act(async () => { void data.saveAllChanges(); void data.saveAllChanges(); });
    expect(saves).toHaveLength(1);
    await saves[0].finish();
    expect(data.isSummaryDirty).toBe(false);
  });

  test('a summary that arrives during a save is not replaced by the saved content', async () => {
    await open(original);
    await type('Edit A');
    await save();
    await type('Edit B');
    await show({ summaryData: { markdown: 'Regenerated' } });
    await saves[0].finish();
    expect(data.aiSummary).toEqual({ markdown: 'Regenerated' });
    await show({ summaryData: data.aiSummary!, editorVisible: false });
    await show({ summaryData: data.aiSummary! });
    expect(data.aiSummary).toEqual({ markdown: 'Regenerated' });
  });

  test('a legacy edit made during a save stays visible and dirty', async () => {
    const legacy = (content: string) => ({
      Agenda: { title: 'Agenda', blocks: [{ id: 'a', type: 'paragraph', color: 'default', content }] },
    });
    await open(legacy('Original'));
    await act(async () => { data.handleSummaryChange(legacy('Edit A')); });
    await save();
    await act(async () => { data.handleSummaryChange(legacy('Edit B')); });
    await saves[0].finish();
    expect(data.aiSummary).toEqual(legacy('Edit B'));
    expect(data.isSummaryDirty).toBe(true);
    await save();
    await saves[1].finish();
    expect(JSON.stringify(saves[1].summary)).toContain('Edit B');
    expect(data.isSummaryDirty).toBe(false);
  });
});
