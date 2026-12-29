"use client";

import { useState, useEffect, useCallback, useRef, forwardRef, useImperativeHandle } from 'react';
import dynamic from 'next/dynamic';
import { Summary, SummaryDataResponse, SummaryFormat, BlockNoteBlock } from '@/types';
import { AISummary } from './index';
import { Block } from '@blocknote/core';
import { useCreateBlockNote } from '@blocknote/react';
import { BlockNoteView } from '@blocknote/shadcn';
import { blocksToMarkdownSafely } from '@/lib/blocknote-markdown';
import { useTheme } from '@/contexts/ThemeContext';
import "@blocknote/shadcn/style.css";
import { TranscriptReferenceExtension } from '@/lib/transcript-reference-plugin';

// Dynamically import BlockNote Editor to avoid SSR issues
const Editor = dynamic(() => import('../BlockNoteEditor/Editor'), { ssr: false });

interface BlockNoteSummaryViewProps {
  summaryData: SummaryDataResponse | Summary | null;
  /** `isCurrent` returns false once the editor holds an edit newer than `data`. */
  onSave?: (
    data: { markdown?: string; summary_json?: BlockNoteBlock[] },
    isCurrent: () => boolean,
  ) => Promise<void>;
  onSummaryChange?: (summary: Summary) => void;
  status?: 'idle' | 'processing' | 'summarizing' | 'regenerating' | 'completed' | 'error';
  error?: string | null;
  onDirtyChange?: (isDirty: boolean) => void;
  /** Called when a transcript reference is clicked */
  onTranscriptRefClick?: (startTime: number, endTime: number) => void;
}

export interface BlockNoteSummaryViewRef {
  /** Resolves to false when a newer edit arrived during the save and is still unsaved. */
  saveSummary: () => Promise<boolean>;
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

export const BlockNoteSummaryView = forwardRef<BlockNoteSummaryViewRef, BlockNoteSummaryViewProps>(({
  summaryData,
  onSave,
  onSummaryChange,
  status = 'idle',
  error = null,
  onDirtyChange,
  onTranscriptRefClick
}, ref) => {
  const { resolvedTheme } = useTheme();
  const { format, data } = detectSummaryFormat(summaryData);
  const [isDirty, setIsDirty] = useState(false);
  // Refs keep the blocks and their revision in step, so a save cannot pair old blocks
  // with a newer revision.
  const currentBlocksRef = useRef<Block[]>([]);
  const editRevisionRef = useRef(0);
  const isContentLoaded = useRef(false);
  const containerRef = useRef<HTMLDivElement>(null);

  // Create BlockNote editor for markdown parsing with transcript reference decoration extension
  const editor = useCreateBlockNote({
    initialContent: undefined,
    _tiptapOptions: {
      extensions: [TranscriptReferenceExtension],
    },
  });

  // Parse markdown to blocks when format is markdown
  useEffect(() => {
    if (format === 'markdown' && data?.markdown && editor) {
      const loadMarkdown = async () => {
        try {
          const blocks = await editor.tryParseMarkdownToBlocks(data.markdown);
          editor.replaceBlocks(editor.document, blocks);

          // Delay to ensure editor has finished rendering before allowing onChange
          setTimeout(() => {
            isContentLoaded.current = true;
          }, 100);
        } catch (err) {
          console.error('❌ Failed to parse markdown:', err);
        }
      };
      loadMarkdown();
    }
  }, [format, data?.markdown, editor]);

  // Set content loaded flag for blocknote format
  useEffect(() => {
    if (format === 'blocknote' && data?.summary_json) {
      // Delay to ensure editor has finished rendering
      setTimeout(() => {
        isContentLoaded.current = true;
      }, 100);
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
    // Dragging a text selection across a reference must not navigate away
    if (window.getSelection()?.isCollapsed === false) return;
    const ref = resolveTranscriptRef(e.target);
    if (!ref) return;
    e.preventDefault();
    onTranscriptRefClick?.(ref.startTime, ref.endTime);
  }, [onTranscriptRefClick, resolveTranscriptRef]);

  const handleEditorChange = useCallback((blocks: Block[]) => {
    // Only set dirty flag if content has finished loading
    if (isContentLoaded.current) {
      currentBlocksRef.current = blocks;
      editRevisionRef.current += 1;
      setIsDirty(true);
    }
  }, []);

  // Notify parent of dirty state changes
  useEffect(() => {
    // Legacy edits belong to the parent state, not this editor's dirty flag.
    if (format !== 'legacy' && onDirtyChange) {
      onDirtyChange(isDirty);
    }
  }, [format, isDirty, onDirtyChange]);

  const handleSave = useCallback(async () => {
    if (!onSave || !isDirty) return true;

    const currentBlocks = currentBlocksRef.current;
    const savedRevision = editRevisionRef.current;
    const isCurrent = () => editRevisionRef.current === savedRevision;

    // Generate markdown from current blocks; preserve BlockNote JSON even if markdown conversion fails.
    const markdownResult = await blocksToMarkdownSafely(editor, currentBlocks, {
      source: 'BlockNoteSummaryView.handleSave',
    });

    const saveData: { markdown?: string; summary_json?: BlockNoteBlock[] } = {
      summary_json: currentBlocks as unknown as BlockNoteBlock[]
    };

    if (markdownResult.markdown !== undefined) {
      saveData.markdown = markdownResult.markdown;
    }

    await onSave(saveData, isCurrent);
    if (!isCurrent()) return false;
    setIsDirty(false);
    return true;
  }, [onSave, isDirty, editor]);

  // Expose methods to parent via ref
  useImperativeHandle(ref, () => ({
    saveSummary: handleSave,
    getMarkdown: async () => {
      try {
        // For markdown format - use the main editor
        if (format === 'markdown' && editor) {
          const markdownResult = await blocksToMarkdownSafely(editor, editor.document, {
            source: 'BlockNoteSummaryView.getMarkdown.markdown',
            fallbackMarkdown: data?.markdown,
          });
          return markdownResult.markdown || '';
        }

        // For blocknote format - use the latest edited blocks
        if (format === 'blocknote') {
          const currentBlocks = currentBlocksRef.current;
          const blocks = currentBlocks.length > 0
            ? currentBlocks
            : (data?.summary_json as unknown as Block[] | undefined) || [];

          if (blocks.length > 0 && editor) {
            const markdownResult = await blocksToMarkdownSafely(editor, blocks, {
              source: 'BlockNoteSummaryView.getMarkdown.blocknote',
              fallbackMarkdown: data?.markdown,
            });
            return markdownResult.markdown || '';
          }
          // Fallback: if we have the original data with markdown
          if (data?.markdown) {
            return data.markdown;
          }
        }

        // For legacy format - return empty (handled by parent)
        console.warn('⚠️ Cannot generate markdown for legacy format, returning empty');
        return '';
      } catch (err) {
        console.error('❌ Failed to generate markdown:', err);
        return '';
      }
    },
    isDirty
  }), [handleSave, isDirty, editor, format, data]);

  // Render legacy format
  if (format === 'legacy') {
    return (
      <AISummary
        summary={summaryData as Summary}
        status={status}
        error={error}
        onSummaryChange={onSummaryChange || (() => { })}
      />
    );
  }

  // Render BlockNote format (has summary_json)
  if (format === 'blocknote') {
    return (
      <div ref={containerRef} onClick={handleContainerClick} className="flex flex-col w-full">
        <div className="w-full">
          <Editor
            initialContent={data.summary_json}
            onChange={handleEditorChange}
            editable={true}
          />
        </div>
      </div>
    );
  }

  // Render Markdown format (parse and display in BlockNote)
  return (
    <div ref={containerRef} onClick={handleContainerClick} className="flex flex-col w-full">
      <div className="w-full">
        <BlockNoteView
          editor={editor}
          editable={true}
          onChange={() => handleEditorChange(editor.document)}
          theme={resolvedTheme}
        />
      </div>
    </div>
  );
});

BlockNoteSummaryView.displayName = 'BlockNoteSummaryView';
