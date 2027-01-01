"use client";

import { useState, useEffect, useCallback, useRef, forwardRef, useImperativeHandle, useId } from 'react';
import { Summary, SummaryDataResponse, SummaryFormat, BlockNoteBlock } from '@/types';
import { AISummary } from './index';
import { Block, PartialBlock } from '@blocknote/core';
import { useCreateBlockNote } from '@blocknote/react';
import { BlockNoteView } from '@blocknote/shadcn';
import { blocksToMarkdownSafely } from '@/lib/blocknote-markdown';
import { useTheme } from '@/contexts/ThemeContext';
import "@blocknote/shadcn/style.css";
import "@blocknote/core/fonts/inter.css";
import { TranscriptReferenceExtension } from '@/lib/transcript-reference-plugin';

interface BlockNoteSummaryViewProps {
  summaryData: SummaryDataResponse | Summary | null;
  onSave?: (data: { markdown?: string; summary_json?: BlockNoteBlock[] }) => Promise<void>;
  onSummaryChange?: (summary: Summary) => void;
  status?: 'idle' | 'processing' | 'summarizing' | 'regenerating' | 'completed' | 'error';
  error?: string | null;
  onRegenerateSummary?: () => void;
  meeting?: {
    id: string;
    title: string;
    created_at: string;
  };
  onDirtyChange?: (isDirty: boolean) => void;
  /** Called when a transcript reference is clicked */
  onTranscriptRefClick?: (startTime: number, endTime: number, fromKeyboard?: boolean) => void;
}

export interface BlockNoteSummaryViewRef {
  saveSummary: () => Promise<void>;
  getMarkdown: () => Promise<string>;
  isDirty: boolean;
}

// Format detection helper
function detectSummaryFormat(data: any): { format: SummaryFormat; data: any } {
  if (!data) {
    return { format: 'legacy', data: null };
  }

  // Priority 1: BlockNote format (has summary_json)
  if (data.summary_json && Array.isArray(data.summary_json)) {
    return { format: 'blocknote', data };
  }

  // Priority 2: Markdown format
  if (data.markdown && typeof data.markdown === 'string') {
    return { format: 'markdown', data };
  }

  // Priority 3: Legacy JSON
  const hasLegacyStructure = data.MeetingName || Object.keys(data).some(key =>
    typeof data[key] === 'object' && data[key]?.title && data[key]?.blocks
  );

  if (hasLegacyStructure) {
    return { format: 'legacy', data };
  }

  return { format: 'legacy', data: null };
}

const contentKeys = new WeakMap<object, number>();
let nextContentKey = 0;

// `useCreateBlockNote` reads its content only at mount. New summary data from the parent
// gets a new key, and thus a new editor without the old document, edits, or undo history.
function getContentKey(data: object): number {
  let key = contentKeys.get(data);
  if (key === undefined) {
    key = ++nextContentKey;
    contentKeys.set(data, key);
  }
  return key;
}

interface ActiveBlockNoteProps {
  format: 'blocknote' | 'markdown';
  data: any;
  onSave?: (data: { markdown?: string; summary_json?: BlockNoteBlock[] }) => Promise<void>;
  onDirtyChange?: (isDirty: boolean) => void;
  onTranscriptRefClick?: (startTime: number, endTime: number, fromKeyboard?: boolean) => void;
}

/**
 * Single BlockNote editor instance for both `blocknote` and `markdown` formats.
 * Mounted only when rendering a non-legacy summary, and keeps edited blocks in a ref
 * so typing does not trigger React re-renders after the initial dirty transition.
 */
const ActiveBlockNoteEditor = forwardRef<BlockNoteSummaryViewRef, ActiveBlockNoteProps>(({
  format,
  data,
  onSave,
  onDirtyChange,
  onTranscriptRefClick,
}, ref) => {
  const { resolvedTheme } = useTheme();
  const [isDirty, setIsDirty] = useState(false);
  const currentBlocksRef = useRef<Block[]>(
    format === 'blocknote' && Array.isArray(data?.summary_json)
      ? (data.summary_json as Block[])
      : []
  );
  const isDirtyRef = useRef(false);
  const editVersionRef = useRef(0);
  const isContentLoaded = useRef(false);
  const containerRef = useRef<HTMLDivElement>(null);
  const shortcutHelpId = useId();

  const editor = useCreateBlockNote({
    initialContent: format === 'blocknote' ? (data?.summary_json as PartialBlock[] | undefined) : undefined,
    _tiptapOptions: {
      extensions: [TranscriptReferenceExtension],
    },
  });

  // Parse markdown to blocks when format is markdown
  useEffect(() => {
    if (format === 'markdown' && data?.markdown && editor) {
      let cancelled = false;
      isContentLoaded.current = false;
      const loadMarkdown = async () => {
        try {
          const blocks = await editor.tryParseMarkdownToBlocks(data.markdown);
          if (cancelled) return;
          editor.replaceBlocks(editor.document, blocks);
          currentBlocksRef.current = editor.document;
          setTimeout(() => {
            if (!cancelled) isContentLoaded.current = true;
          }, 100);
        } catch (err) {
          console.error('❌ Failed to parse markdown:', err);
        }
      };
      void loadMarkdown();
      return () => { cancelled = true; };
    }
  }, [format, data?.markdown, editor]);

  // Set content loaded flag for blocknote format
  useEffect(() => {
    if (format === 'blocknote' && data?.summary_json) {
      currentBlocksRef.current = data.summary_json as Block[];
      const timer = setTimeout(() => {
        isContentLoaded.current = true;
      }, 100);
      return () => clearTimeout(timer);
    }
  }, [format, data?.summary_json]);

  // Resolve a click target to a valid transcript reference, or null
  const resolveTranscriptRef = useCallback((eventTarget: EventTarget) => {
    const target = (eventTarget as HTMLElement).closest('.transcript-ref');
    if (!(target instanceof HTMLElement) || !containerRef.current?.contains(target)) return null;
    const startTime = Number.parseFloat(target.dataset.start ?? '');
    if (!Number.isFinite(startTime)) return null;
    const endTime = Number.parseFloat(target.dataset.end ?? '');
    return { startTime, endTime: Number.isFinite(endTime) ? endTime : startTime };
  }, []);

  // Handle transcript reference clicks via event delegation on container
  const handleContainerClick = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (window.getSelection()?.isCollapsed === false) return;
    const refTarget = resolveTranscriptRef(e.target);
    if (!refTarget) return;
    e.preventDefault();
    onTranscriptRefClick?.(refTarget.startTime, refTarget.endTime);
  }, [onTranscriptRefClick, resolveTranscriptRef]);

  // Use the caret, not the event target: BlockNote receives keys on its editor root.
  const handleReferenceShortcut = useCallback((event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== 'Enter' || !event.altKey || event.ctrlKey || event.metaKey || event.shiftKey
        || event.nativeEvent.isComposing || !onTranscriptRefClick) return;
    const selection = window.getSelection();
    const anchor = selection?.anchorNode;
    if (!selection?.isCollapsed || !anchor || !containerRef.current?.contains(anchor)) return;
    const element = anchor.nodeType === Node.ELEMENT_NODE ? anchor as Element : anchor.parentElement;
    if (!element) return;
    const reference = resolveTranscriptRef(element);
    if (!reference) return;
    event.preventDefault();
    event.stopPropagation();
    onTranscriptRefClick(reference.startTime, reference.endTime, true);
  }, [onTranscriptRefClick, resolveTranscriptRef]);

  const handleEditorChange = useCallback(() => {
    if (!isContentLoaded.current || !editor) return;
    currentBlocksRef.current = editor.document;
    editVersionRef.current += 1;
    if (!isDirtyRef.current) {
      isDirtyRef.current = true;
      setIsDirty(true);
    }
  }, [editor]);

  // Notify parent of dirty state changes
  useEffect(() => {
    onDirtyChange?.(isDirty);
  }, [isDirty, onDirtyChange]);

  const handleSave = useCallback(async () => {
    if (!onSave || !isDirtyRef.current) return;

    const editVersion = editVersionRef.current;
    const blocks = editor?.document ?? currentBlocksRef.current;
    currentBlocksRef.current = blocks;

    const markdownResult = editor
      ? await blocksToMarkdownSafely(editor, blocks, { source: 'BlockNoteSummaryView.handleSave' })
      : { markdown: undefined, ok: false };

    const saveData: { markdown?: string; summary_json?: BlockNoteBlock[] } = {
      summary_json: blocks as unknown as BlockNoteBlock[],
    };

    if (markdownResult.markdown !== undefined) {
      saveData.markdown = markdownResult.markdown;
    }

    await onSave(saveData);
    // An edit made during the save is not in `saveData`.
    if (editVersionRef.current !== editVersion) return;
    isDirtyRef.current = false;
    setIsDirty(false);
  }, [onSave, editor]);

  useImperativeHandle(ref, () => ({
    saveSummary: handleSave,
    getMarkdown: async () => {
      try {
        const blocks = editor?.document?.length
          ? editor.document
          : currentBlocksRef.current.length > 0
            ? currentBlocksRef.current
            : ((data?.summary_json as unknown as Block[] | undefined) || []);

        if (blocks.length > 0 && editor) {
          const markdownResult = await blocksToMarkdownSafely(editor, blocks, {
            source: `BlockNoteSummaryView.getMarkdown.${format}`,
            fallbackMarkdown: data?.markdown,
          });
          return markdownResult.markdown || '';
        }
        return data?.markdown || '';
      } catch (err) {
        console.error('❌ Failed to generate markdown:', err);
        return '';
      }
    },
    // A getter, so a caller sees the result of a save before the next render.
    get isDirty() { return isDirtyRef.current; },
  }), [handleSave, isDirty, editor, format, data]);

  return (
    <div ref={containerRef} onClick={handleContainerClick} onKeyDownCapture={handleReferenceShortcut}
      role="group" aria-label="Meeting summary editor" aria-describedby={onTranscriptRefClick ? shortcutHelpId : undefined}
      aria-keyshortcuts={onTranscriptRefClick ? 'Alt+Enter' : undefined} className="flex flex-col w-full">
      {onTranscriptRefClick && <p id={shortcutHelpId} className="px-4 py-1 text-xs text-muted-foreground">
        Put the caret in a timestamp reference and press Alt+Enter to open the transcript.
      </p>}
      <div className="w-full">
        <BlockNoteView
          editor={editor}
          editable={true}
          onChange={handleEditorChange}
          theme={resolvedTheme}
        />
      </div>
    </div>
  );
});

ActiveBlockNoteEditor.displayName = 'ActiveBlockNoteEditor';

const LegacySummaryView = forwardRef<BlockNoteSummaryViewRef, {
  summary: Summary;
  status: 'idle' | 'processing' | 'summarizing' | 'regenerating' | 'completed' | 'error';
  error: string | null;
  onSummaryChange: (summary: Summary) => void;
  onRegenerateSummary: () => void;
  meeting?: { id: string; title: string; created_at: string };
}>(({ summary, status, error, onSummaryChange, onRegenerateSummary, meeting }, ref) => {
  useImperativeHandle(ref, () => ({
    saveSummary: async () => {},
    getMarkdown: async () => '',
    isDirty: false,
  }), []);

  return (
    <AISummary
      summary={summary}
      status={status}
      error={error}
      onSummaryChange={onSummaryChange}
      onRegenerateSummary={onRegenerateSummary}
      meeting={meeting}
    />
  );
});

LegacySummaryView.displayName = 'LegacySummaryView';

export const BlockNoteSummaryView = forwardRef<BlockNoteSummaryViewRef, BlockNoteSummaryViewProps>(({
  summaryData,
  onSave,
  onSummaryChange,
  status = 'idle',
  error = null,
  onRegenerateSummary,
  meeting,
  onDirtyChange,
  onTranscriptRefClick
}, ref) => {
  const { format, data } = detectSummaryFormat(summaryData);

  if (format === 'legacy') {
    return (
      <LegacySummaryView
        ref={ref}
        summary={summaryData as Summary}
        status={status}
        error={error}
        onSummaryChange={onSummaryChange || (() => {})}
        onRegenerateSummary={onRegenerateSummary || (() => {})}
        meeting={meeting}
      />
    );
  }

  return (
    <ActiveBlockNoteEditor
      key={getContentKey(data)}
      ref={ref}
      format={format}
      data={data}
      onSave={onSave}
      onDirtyChange={onDirtyChange}
      onTranscriptRefClick={onTranscriptRefClick}
    />
  );
});

BlockNoteSummaryView.displayName = 'BlockNoteSummaryView';
