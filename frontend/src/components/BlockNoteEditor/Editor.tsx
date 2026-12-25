"use client";

import { useTheme } from '@/contexts/ThemeContext';
import type { PartialBlock, Block } from "@blocknote/core";
import { useCreateBlockNote } from "@blocknote/react";
import { TranscriptReferenceExtension } from '@/lib/transcript-reference-plugin';
import { BlockNoteView } from "@blocknote/shadcn";
import "@blocknote/shadcn/style.css";
import "@blocknote/core/fonts/inter.css";

interface EditorProps {
  initialContent?: Block[];
  onChange?: (blocks: Block[]) => void;
  editable?: boolean;
}

export default function Editor({ initialContent, onChange, editable = true }: EditorProps) {
  const { resolvedTheme } = useTheme();

  const editor = useCreateBlockNote({
    initialContent: initialContent as PartialBlock[] | undefined,
    _tiptapOptions: {
      extensions: [TranscriptReferenceExtension],
    },
  });

  return (
    <BlockNoteView
      editor={editor}
      editable={editable}
      theme={resolvedTheme}
      onChange={onChange ? () => onChange(editor.document) : undefined}
    />
  );
}
