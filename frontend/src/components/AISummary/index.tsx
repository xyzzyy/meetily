'use client';

import { useState, useEffect, useCallback, useRef, useMemo } from 'react';
import { Summary, Block } from '@/types';
import { Section } from './Section';
import { AlertTriangle } from 'lucide-react';

interface Props {
  summary: Summary | null;
  status: 'idle' | 'processing' | 'summarizing' | 'regenerating' | 'completed' | 'error';
  error: string | null;
  onSummaryChange: (summary: Summary) => void;
  onRegenerateSummary: () => void;
  meeting?: { id: string; title: string; created_at: string };
}

const DEFAULT_SUMMARY: Summary = {
  Agenda: { title: 'Agenda', blocks: [] },
  Decisions: { title: 'Decisions', blocks: [] },
  ActionItems: { title: 'Action Items', blocks: [] },
  ClosingRemarks: { title: 'Closing Remarks', blocks: [] },
};

const generateUniqueId = (sectionKey: string) =>
  `${sectionKey}-${Date.now()}-${Math.random().toString(36).slice(2, 11)}`;

const focusBlockTextarea = (blockId: string, cursorPos = 0) => {
  setTimeout(() => {
    const el = document.querySelector(`[data-block-id="${blockId}"]`) as HTMLTextAreaElement | null;
    if (el) {
      el.focus();
      el.setSelectionRange(cursorPos, cursorPos);
    }
  }, 0);
};

export const AISummary = ({ summary, status, error, onSummaryChange }: Props) => {
  const currentSummary = useMemo(() => {
    if (!summary) return DEFAULT_SUMMARY;
    const updated: Summary = {};
    for (const [key, section] of Object.entries(summary)) {
      updated[key] = section && Array.isArray(section.blocks)
        ? { ...section, blocks: section.blocks.map(b => ({ ...b, id: b.id.includes(key) ? b.id : generateUniqueId(key) })) }
        : { title: section?.title || key, blocks: [] };
    }
    return updated;
  }, [summary]);

  const [selectedBlocks, setSelectedBlocks] = useState<string[]>([]);
  const [lastSelectedBlock, setLastSelectedBlock] = useState<string | null>(null);
  const [isDragging, setIsDragging] = useState(false);
  const [dragStartBlock, setDragStartBlock] = useState<string | null>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const hiddenInputRef = useRef<HTMLTextAreaElement>(null);

  const [history, setHistory] = useState<Summary[]>([currentSummary]);
  const [currentHistoryIndex, setCurrentHistoryIndex] = useState(0);
  const [isUndoRedoing, setIsUndoRedoing] = useState(false);
  const [contextMenu, setContextMenu] = useState({ x: 0, y: 0, visible: false });

  useEffect(() => {
    if (!isUndoRedoing && summary) {
      const next = [...history.slice(0, currentHistoryIndex + 1), summary];
      setHistory(next);
      setCurrentHistoryIndex(next.length - 1);
    }
    setIsUndoRedoing(false);
  }, [summary]);

  const stepHistory = useCallback((delta: -1 | 1) => {
    const nextIndex = currentHistoryIndex + delta;
    if (nextIndex < 0 || nextIndex >= history.length) return;
    setIsUndoRedoing(true);
    setCurrentHistoryIndex(nextIndex);
    onSummaryChange(history[nextIndex]);
  }, [currentHistoryIndex, history, onSummaryChange]);

  const findBlock = (blockId: string): { sectionKey: string; index: number } | null => {
    for (const [sectionKey, section] of Object.entries(currentSummary)) {
      const index = section.blocks.findIndex(b => b.id === blockId);
      if (index !== -1) return { sectionKey, index };
    }
    return null;
  };

  const getAllBlockIds = () =>
    Object.values(currentSummary).flatMap(section => section.blocks.map(b => b.id));

  const getBlockRange = (startId: string, endId: string) => {
    const ids = getAllBlockIds();
    const a = ids.indexOf(startId);
    const b = ids.indexOf(endId);
    return a === -1 || b === -1 ? [] : ids.slice(Math.min(a, b), Math.max(a, b) + 1);
  };

  const getSelectedBlocksContent = useCallback(() => {
    const byId = new Map(Object.values(currentSummary).flatMap(s => s.blocks.map(b => [b.id, b.content] as const)));
    return selectedBlocks.map(id => byId.get(id) ?? '').filter(Boolean).join('\n');
  }, [selectedBlocks, currentSummary]);

  const updateSection = (sectionKey: keyof Summary, blocks: Block[]) =>
    onSummaryChange({ ...currentSummary, [sectionKey]: { ...currentSummary[sectionKey], blocks } });

  const handleDeleteSelectedBlocks = () => {
    const toDelete = new Set(selectedBlocks);
    const next: Summary = {};
    for (const [key, section] of Object.entries(currentSummary)) {
      next[key] = { ...section, blocks: section.blocks.filter(b => !toDelete.has(b.id)) };
    }
    onSummaryChange(next);
    setSelectedBlocks([]);
    setLastSelectedBlock(null);
  };

  const handleBlockNavigate = (blockId: string, direction: 'up' | 'down') => {
    const ids = getAllBlockIds();
    const idx = ids.indexOf(blockId);
    if (idx === -1) return;
    const target = Math.max(0, Math.min(ids.length - 1, idx + (direction === 'up' ? -1 : 1)));
    if (target !== idx) {
      setSelectedBlocks([ids[target]]);
      setLastSelectedBlock(ids[target]);
    }
  };

  const handleBlockChange = (sectionKey: keyof Summary, blockId: string, content: string) =>
    updateSection(sectionKey, currentSummary[sectionKey].blocks.map(b => (b.id === blockId ? { ...b, content } : b)));

  const handleBlockTypeChange = (blockId: string, type: Block['type']) => {
    const loc = findBlock(blockId);
    if (loc) updateSection(loc.sectionKey, currentSummary[loc.sectionKey].blocks.map(b => (b.id === blockId ? { ...b, type } : b)));
  };

  const handleTitleChange = (sectionKey: keyof Summary, title: string) =>
    onSummaryChange({ ...currentSummary, [sectionKey]: { ...currentSummary[sectionKey], title } });

  const handleCreateNewBlock = (blockId: string, newBlockContent: string, blockType: Block['type'], currentBlockContent?: string) => {
    const loc = findBlock(blockId);
    if (!loc) return;
    const updated = [...currentSummary[loc.sectionKey].blocks];
    const current = updated[loc.index];
    if (currentBlockContent !== undefined) updated[loc.index] = { ...current, content: currentBlockContent };
    const newId = generateUniqueId(loc.sectionKey);
    updated.splice(loc.index + 1, 0, {
      id: newId,
      type: blockType === 'bullet' ? 'bullet' : 'text',
      content: newBlockContent,
      color: current.color || 'default',
    });
    updateSection(loc.sectionKey, updated);
    setSelectedBlocks([newId]);
    setLastSelectedBlock(newId);
    focusBlockTextarea(newId, 0);
  };

  const handleBlockDelete = (blockId: string, mergeContent?: string) => {
    const loc = findBlock(blockId);
    if (!loc) return;
    const updated = [...currentSummary[loc.sectionKey].blocks];
    if (mergeContent && loc.index > 0) {
      const prev = updated[loc.index - 1];
      const cursor = prev.content.length;
      updated[loc.index - 1] = { ...prev, content: prev.content + mergeContent };
      updated.splice(loc.index, 1);
      updateSection(loc.sectionKey, updated);
      setSelectedBlocks([prev.id]);
      setLastSelectedBlock(prev.id);
      focusBlockTextarea(prev.id, cursor);
    } else {
      updated.splice(loc.index, 1);
      updateSection(loc.sectionKey, updated);
      const next = updated[Math.max(0, loc.index - 1)];
      setSelectedBlocks(next ? [next.id] : []);
      setLastSelectedBlock(next ? next.id : null);
    }
  };

  useEffect(() => {
    if (hiddenInputRef.current && selectedBlocks.length > 1) {
      hiddenInputRef.current.value = getSelectedBlocksContent();
      hiddenInputRef.current.select();
    }
  }, [selectedBlocks, getSelectedBlocksContent]);

  useEffect(() => {
    const onMouseUp = () => setIsDragging(false);
    const onClick = () => setContextMenu(prev => ({ ...prev, visible: false }));
    const onKeyDown = (e: KeyboardEvent) => {
      // These shortcuts belong to the summary. Elsewhere they keep their usual effect.
      const inside = (node: Node | null) => Boolean(node && containerRef.current?.contains(node));
      if (!inside(e.target as Node | null) && !inside(document.activeElement)) return;
      if (e.metaKey || e.ctrlKey) {
        if (e.key === 'z') {
          e.preventDefault();
          stepHistory(e.shiftKey ? 1 : -1);
        } else if (e.key === 'c' && selectedBlocks.length > 1) {
          e.preventDefault();
          navigator.clipboard.writeText(getSelectedBlocksContent());
        }
      } else if ((e.key === 'Delete' || e.key === 'Backspace') && selectedBlocks.length > 1) {
        e.preventDefault();
        handleDeleteSelectedBlocks();
      }
    };
    document.addEventListener('mouseup', onMouseUp);
    document.addEventListener('click', onClick);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mouseup', onMouseUp);
      document.removeEventListener('click', onClick);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [selectedBlocks, currentSummary, stepHistory, getSelectedBlocksContent]);

  const handleContextMenu = (e: React.MouseEvent) => {
    e.preventDefault();
    setContextMenu({
      x: Math.max(10, Math.min(e.clientX, window.innerWidth - 170)),
      y: Math.max(10, Math.min(e.clientY, window.innerHeight - 90)),
      visible: true,
    });
  };

  if (error) {
    return (
      <div className="w-full p-4 bg-red-50 dark:bg-red-500/10 border border-red-200 dark:border-red-500/30 rounded-lg">
        <div className="flex items-center mb-2">
          <AlertTriangle className="h-5 w-5 text-red-500 dark:text-red-400 mr-2" />
          <h3 className="text-red-700 dark:text-red-300 font-medium">Error Generating Summary</h3>
        </div>
        <p className="text-red-600 dark:text-red-400 text-sm">{error}</p>
        <p className="text-red-500 dark:text-red-400 text-xs mt-2">Please check your model configuration and API keys, or try again.</p>
      </div>
    );
  }

  if (status === 'processing' || status === 'summarizing' || status === 'regenerating') {
    return (
      <div className="w-full p-4 bg-blue-50 dark:bg-blue-500/10 border border-blue-200 dark:border-blue-500/30 rounded-lg">
        <div className="flex items-center space-x-3">
          <div className="animate-spin rounded-full h-5 w-5 border-2 border-blue-500 border-t-transparent" />
          <div>
            <h3 className="text-blue-700 dark:text-blue-300 font-medium">
              {status === 'processing' ? 'Processing Transcript' : 'Generating Summary'}
            </h3>
            <p className="text-blue-600 dark:text-blue-400 text-sm">
              {status === 'processing' ? 'Analyzing your transcript...' : 'Creating a detailed summary of your meeting...'}
            </p>
          </div>
        </div>
      </div>
    );
  }

  const hasContent = Object.values(currentSummary).some(s => s?.blocks?.some(b => b.content.trim()));
  if (!hasContent && status === 'completed') {
    return (
      <div className="w-full p-4 bg-gray-50 dark:bg-ink-800/50 border border-gray-200 dark:border-ink-800 rounded-lg text-center">
        <p className="text-gray-600 dark:text-ink-300">No summary content available.</p>
        <p className="text-gray-500 dark:text-ink-400 text-sm mt-1">Try generating a new summary.</p>
      </div>
    );
  }

  return (
    <div ref={containerRef} className="relative">
      {selectedBlocks.length > 1 && (
        <textarea ref={hiddenInputRef} className="sr-only" readOnly value={getSelectedBlocksContent()} tabIndex={-1} />
      )}

      {contextMenu.visible && selectedBlocks.length > 0 && (
        <div
          className="fixed z-50 bg-white dark:bg-ink-900 shadow-lg rounded-lg py-1 min-w-[160px] border border-gray-200 dark:border-ink-800 animate-in fade-in zoom-in-95 duration-150"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onClick={e => e.stopPropagation()}
        >
          <button
            className="w-full px-4 py-2 text-left hover:bg-gray-100 dark:hover:bg-ink-800 flex items-center space-x-2"
            onClick={() => { navigator.clipboard.writeText(getSelectedBlocksContent()); setContextMenu(p => ({ ...p, visible: false })); }}
          >
            <span className="text-gray-600 dark:text-ink-300">📋</span>
            <span>Copy {selectedBlocks.length > 1 ? `${selectedBlocks.length} blocks` : 'block'}</span>
          </button>
          <button
            className="w-full px-4 py-2 text-left hover:bg-gray-100 dark:hover:bg-ink-800 text-red-600 dark:text-red-400 flex items-center space-x-2"
            onClick={() => { handleDeleteSelectedBlocks(); setContextMenu(p => ({ ...p, visible: false })); }}
          >
            <span>🗑️</span>
            <span>Delete {selectedBlocks.length > 1 ? `${selectedBlocks.length} blocks` : 'block'}</span>
          </button>
        </div>
      )}

      {Object.keys(currentSummary)
        .filter(key => currentSummary[key]?.blocks?.length > 0)
        .map(key => (
          <Section
            key={key}
            section={currentSummary[key]}
            sectionKey={key}
            selectedBlocks={selectedBlocks}
            onBlockTypeChange={handleBlockTypeChange}
            onBlockChange={(blockId, content) => handleBlockChange(key, blockId, content)}
            onBlockMouseDown={(blockId, e) => {
              if (!e.shiftKey) { setDragStartBlock(blockId); setLastSelectedBlock(blockId); setSelectedBlocks([blockId]); }
              setIsDragging(true);
            }}
            onBlockMouseEnter={blockId => { if (isDragging && dragStartBlock) setSelectedBlocks(getBlockRange(dragStartBlock, blockId)); }}
            onBlockMouseUp={(blockId, e) => {
              if (e.shiftKey && lastSelectedBlock) setSelectedBlocks(getBlockRange(lastSelectedBlock, blockId));
              setIsDragging(false);
            }}
            onKeyDown={e => {
              if ((e.key === 'Delete' || e.key === 'Backspace') && selectedBlocks.length > 1) {
                e.preventDefault();
                handleDeleteSelectedBlocks();
              }
            }}
            onTitleChange={handleTitleChange}
            onSectionDelete={sectionKey => { const next = { ...currentSummary }; delete next[sectionKey]; onSummaryChange(next); }}
            onBlockDelete={handleBlockDelete}
            onContextMenu={handleContextMenu}
            onBlockNavigate={handleBlockNavigate}
            onCreateNewBlock={handleCreateNewBlock}
          />
        ))}
    </div>
  );
};
