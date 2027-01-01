import { useState, useCallback } from 'react';
import { useTauriEvent } from './useTauriEvent';
import { toast } from 'sonner';
import { TranscriptModelProps } from '@/components/TranscriptSettings';
import type { TranscriptionErrorPayload } from '@/services/transcriptService';

const initialModals = {
  languageSettings: false,
  modelSelector: false,
  chunkDropWarning: false,
};

export type ModalType = keyof typeof initialModals;

export function useModalState(transcriptModelConfig?: TranscriptModelProps) {
  const [modals, setModals] = useState(initialModals);
  const [messages, setMessages] = useState({ chunkDropWarning: '', modelSelector: '' });

  const showModal = useCallback((name: ModalType, message?: string) => {
    setModals(prev => ({ ...prev, [name]: true }));

    // Set message if provided
    if (message && (name === 'chunkDropWarning' || name === 'modelSelector')) {
      setMessages(prev => ({ ...prev, [name]: message }));
    }
  }, []);

  // Hide modal and clear its message
  const hideModal = useCallback((name: ModalType) => {
    setModals(prev => ({ ...prev, [name]: false }));

    // Clear message when closing
    if (name === 'chunkDropWarning' || name === 'modelSelector') {
      setMessages(prev => ({ ...prev, [name]: '' }));
    }
  }, []);

  useTauriEvent<string>('chunk-drop-warning', ({ payload }) => {
    showModal('chunkDropWarning', payload);
  });

  useTauriEvent<TranscriptionErrorPayload>('transcription-error', ({ payload }) => {
    if (payload.actionable) showModal('modelSelector', payload.userMessage);
    else toast.error('', { description: payload.userMessage, duration: 5000 });
  });

  useTauriEvent<{ modelName: string }>('model-download-complete', ({ payload }) => {
    if (transcriptModelConfig?.provider === 'localWhisper' && transcriptModelConfig.model === payload.modelName) {
      toast.success('Model ready! Closing window...', { duration: 1500 });
      setTimeout(() => hideModal('modelSelector'), 1500);
    }
  });

  return { modals, messages, showModal, hideModal };
}
