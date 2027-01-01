import type { ReactNode } from 'react';
import { X } from 'lucide-react';
import { LanguageSelection } from '@/components/LanguageSelection';
import { TranscriptSettings } from '@/components/TranscriptSettings';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { useConfig } from '@/contexts/ConfigContext';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import type { ModalType } from '@/hooks/useModalState';

interface SettingsModalsProps {
  modals: Record<ModalType, boolean>;
  messages: { chunkDropWarning: string; modelSelector: string };
  onClose: (name: ModalType) => void;
}

const primaryBtn = 'px-4 py-2 text-sm font-medium text-white bg-blue-600 rounded-md hover:bg-blue-700 focus:outline-none focus:ring-2 focus:ring-offset-2 focus:ring-blue-500';

function ModalFrame({
  title, onClose, maxWidth = 'max-w-md', scrollable = false, footer, children,
}: {
  title: string; onClose: () => void; maxWidth?: string; scrollable?: boolean; footer: ReactNode; children: ReactNode;
}) {
  return (
    <div className="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-4">
      <div className={`bg-white dark:bg-ink-900 rounded-lg shadow-xl ${maxWidth} w-full ${scrollable ? 'max-h-[90vh] flex flex-col overflow-hidden' : 'p-6'}`}>
        <div className={`flex justify-between items-center ${scrollable ? 'p-6 pb-4 border-b border-gray-200 dark:border-ink-800' : 'mb-4'}`}>
          <h3 className="text-lg font-semibold text-gray-900 dark:text-ink-100">{title}</h3>
          <button onClick={onClose} className="text-gray-500 dark:text-ink-400 hover:text-gray-700 dark:hover:text-ink-200">
            <X className="h-5 w-5" />
          </button>
        </div>
        <div className={scrollable ? 'flex-1 overflow-y-auto p-6 pt-4' : ''}>{children}</div>
        <div className={scrollable ? 'p-6 pt-4 border-t border-gray-200 dark:border-ink-800 flex items-center justify-between' : 'mt-6 flex justify-end'}>
          {footer}
        </div>
      </div>
    </div>
  );
}

export function SettingsModals({ modals, messages, onClose }: SettingsModalsProps) {
  const {
    selectedLanguage, setSelectedLanguage,
    transcriptModelConfig, setTranscriptModelConfig, showConfidenceIndicator, toggleConfidenceIndicator,
  } = useConfig();
  const { isRecording } = useRecordingState();

  return (
    <>
      {modals.languageSettings && (
        <ModalFrame
          title="Language Settings"
          onClose={() => onClose('languageSettings')}
          footer={<button onClick={() => onClose('languageSettings')} className={primaryBtn}>Done</button>}
        >
          <LanguageSelection
            selectedLanguage={selectedLanguage}
            onLanguageChange={setSelectedLanguage}
            disabled={isRecording}
            provider={transcriptModelConfig.provider || undefined}
          />
        </ModalFrame>
      )}

      {modals.modelSelector && (
        <ModalFrame
          title={messages.modelSelector ? 'Speech Recognition Setup Required' : 'Transcription Model Settings'}
          maxWidth="max-w-4xl"
          scrollable
          onClose={() => onClose('modelSelector')}
          footer={
            <>
              <div className="flex items-center gap-3">
                <label className="relative inline-flex items-center cursor-pointer">
                  <input type="checkbox" checked={showConfidenceIndicator} onChange={e => toggleConfidenceIndicator(e.target.checked)} className="sr-only peer" />
                  <div className="w-11 h-6 bg-gray-200 dark:bg-ink-800 peer-focus:outline-none peer-focus:ring-2 peer-focus:ring-blue-300 dark:peer-focus:ring-blue-500/30 rounded-full peer peer-checked:after:translate-x-full rtl:peer-checked:after:-translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:start-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-600" />
                </label>
                <div>
                  <p className="text-sm font-medium text-gray-700 dark:text-ink-200">Show Confidence Indicators</p>
                  <p className="text-xs text-gray-500 dark:text-ink-400">Display colored dots showing transcription confidence quality</p>
                </div>
              </div>
              <button onClick={() => onClose('modelSelector')} className="px-4 py-2 text-sm font-medium text-gray-700 dark:text-ink-200 bg-gray-100 dark:bg-ink-800 rounded-md hover:bg-gray-200 dark:hover:bg-ink-700">
                {messages.modelSelector ? 'Cancel' : 'Done'}
              </button>
            </>
          }
        >
          <TranscriptSettings
            transcriptModelConfig={transcriptModelConfig}
            setTranscriptModelConfig={setTranscriptModelConfig}
            onModelSelect={() => onClose('modelSelector')}
          />
        </ModalFrame>
      )}

      {modals.chunkDropWarning && (
        <div className="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50">
          <Alert className="max-w-lg mx-4 border-yellow-200 dark:border-yellow-500/30 bg-white dark:bg-ink-900 shadow-xl">
            <AlertTitle className="text-yellow-800 dark:text-yellow-200">Transcription Performance Warning</AlertTitle>
            <AlertDescription className="text-yellow-700 dark:text-yellow-300">
              {messages.chunkDropWarning}
              <button onClick={() => onClose('chunkDropWarning')} className="ml-2 text-yellow-600 dark:text-yellow-400 underline">Dismiss</button>
            </AlertDescription>
          </Alert>
        </div>
      )}
    </>
  );
}
