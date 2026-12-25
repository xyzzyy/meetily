import { useState, useCallback, useEffect, useRef } from 'react';
import { toast } from 'sonner';
import { TranscriptModelProps } from '@/components/TranscriptSettings';
import type { TranscriptionErrorPayload } from '@/services/transcriptService';
import { useTauriEvent } from './useTauriEvent';

export type ModalType =
  | 'modelSettings'
  | 'deviceSettings'
  | 'languageSettings'
  | 'modelSelector'
  | 'errorAlert'
  | 'chunkDropWarning';

interface ModalState {
  modelSettings: boolean;
  deviceSettings: boolean;
  languageSettings: boolean;
  modelSelector: boolean;
  errorAlert: boolean;
  chunkDropWarning: boolean;
}

interface ModalMessages {
  errorAlert: string;
  chunkDropWarning: string;
  modelSelector: string;
}

interface UseModalStateReturn {
  modals: ModalState;
  messages: ModalMessages;
  showModal: (name: ModalType, message?: string) => void;
  hideModal: (name: ModalType) => void;
}

export function useModalState(transcriptModelConfig?: TranscriptModelProps): UseModalStateReturn {
  // All six modal keys stay until SettingsModal drops the unused modal blocks.
  const [modals, setModals] = useState<ModalState>({
    modelSettings: false,
    deviceSettings: false,
    languageSettings: false,
    modelSelector: false,
    errorAlert: false,
    chunkDropWarning: false,
  });

  const [messages, setMessages] = useState<ModalMessages>({
    errorAlert: '',
    chunkDropWarning: '',
    modelSelector: '',
  });

  const autoCloseTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => {
    if (autoCloseTimerRef.current) clearTimeout(autoCloseTimerRef.current);
  }, []);

  const showModal = useCallback((name: ModalType, message?: string) => {
    setModals(prev => ({ ...prev, [name]: true }));

    if (message && (name === 'errorAlert' || name === 'chunkDropWarning' || name === 'modelSelector')) {
      setMessages(prev => ({ ...prev, [name]: message }));
    }
  }, []);

  const hideModal = useCallback((name: ModalType) => {
    setModals(prev => ({ ...prev, [name]: false }));

    if (name === 'errorAlert' || name === 'chunkDropWarning' || name === 'modelSelector') {
      setMessages(prev => ({ ...prev, [name]: '' }));
    }
  }, []);

  useTauriEvent<TranscriptionErrorPayload>('transcription-error', (event) => {
    const { userMessage, actionable } = event.payload;

    if (actionable) {
      showModal('modelSelector', userMessage);
    } else {
      toast.error('', {
        description: userMessage,
        duration: 5000,
      });
    }
  });

  useTauriEvent<{ modelName: string }>('model-download-complete', (event) => {
    const { modelName } = event.payload;
    if (transcriptModelConfig?.provider === 'localWhisper' && transcriptModelConfig?.model === modelName) {
      toast.success('Model ready! Closing window...', { duration: 1500 });
      if (autoCloseTimerRef.current) clearTimeout(autoCloseTimerRef.current);
      autoCloseTimerRef.current = setTimeout(() => hideModal('modelSelector'), 1500);
    }
  });

  return {
    modals,
    messages,
    showModal,
    hideModal,
  };
}
