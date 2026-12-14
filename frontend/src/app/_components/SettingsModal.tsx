import type { ReactNode } from 'react';
import { X } from 'lucide-react';
import { ModelConfig } from '@/components/ModelSettingsModal';
import { PreferenceSettings } from '@/components/PreferenceSettings';
import { DeviceSelection } from '@/components/DeviceSelection';
import { cachedDeviceLabel } from '@/lib/audioDevices';
import { LanguageSelection } from '@/components/LanguageSelection';
import { TranscriptSettings } from '@/components/TranscriptSettings';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { toast } from 'sonner';
import { useConfig } from '@/contexts/ConfigContext';
import { useRecordingState } from '@/contexts/RecordingStateContext';

type modalType = 'modelSettings' | 'deviceSettings' | 'languageSettings' | 'modelSelector' | 'errorAlert' | 'chunkDropWarning';

interface SettingsModalsProps {
  modals: Record<modalType, boolean>;
  messages: { errorAlert: string; chunkDropWarning: string; modelSelector: string };
  onClose: (name: modalType) => void;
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
    modelConfig, setModelConfig, models, modelOptions, error,
    selectedDevices, setSelectedDevices, selectedLanguage, setSelectedLanguage,
    transcriptModelConfig, setTranscriptModelConfig, showConfidenceIndicator, toggleConfidenceIndicator,
  } = useConfig();
  const { isRecording } = useRecordingState();

  return (
    <>
      {modals.modelSettings && (
        <ModalFrame
          title="Preferences"
          maxWidth="max-w-4xl"
          scrollable
          onClose={() => onClose('modelSettings')}
          footer={<div className="ml-auto"><button onClick={() => onClose('modelSettings')} className={primaryBtn}>Done</button></div>}
        >
          <div className="space-y-8">
            <PreferenceSettings />
            <div className="border-t pt-8">
              <h4 className="text-lg font-semibold text-gray-900 dark:text-ink-100 mb-4">AI Model Configuration</h4>
              <div className="space-y-4">
                <div>
                  <label className="block text-sm font-medium text-gray-700 dark:text-ink-200 mb-1">Summarization Model</label>
                  <div className="flex space-x-2">
                    <select
                      className="px-3 py-2 text-sm bg-white dark:bg-ink-900 border border-gray-300 dark:border-ink-700 rounded-md shadow-sm"
                      value={modelConfig.provider}
                      onChange={e => {
                        const provider = e.target.value as ModelConfig['provider'];
                        setModelConfig({ ...modelConfig, provider, model: modelOptions[provider][0] });
                      }}
                    >
                      <option value="builtin-ai">Built-in AI</option>
                      <option value="claude">Claude</option>
                      <option value="groq">Groq</option>
                      <option value="ollama">Ollama</option>
                      <option value="openrouter">OpenRouter</option>
                      <option value="openai">OpenAI</option>
                    </select>
                    <select
                      className="flex-1 px-3 py-2 text-sm bg-white dark:bg-ink-900 border border-gray-300 dark:border-ink-700 rounded-md shadow-sm"
                      value={modelConfig.model}
                      onChange={e => setModelConfig((prev: ModelConfig) => ({ ...prev, model: e.target.value }))}
                    >
                      {modelOptions[modelConfig.provider].map(m => <option key={m} value={m}>{m}</option>)}
                    </select>
                  </div>
                </div>
                {modelConfig.provider === 'ollama' && (
                  <div>
                    <h4 className="text-lg font-bold mb-4">Available Ollama Models</h4>
                    {error && <div className="bg-red-100 dark:bg-red-500/15 border border-red-400 text-red-700 dark:text-red-300 px-4 py-3 rounded mb-4">{error}</div>}
                    <div className="grid gap-4 max-h-[400px] overflow-y-auto pr-2">
                      {models.map(model => (
                        <div
                          key={model.id}
                          className={`bg-white dark:bg-ink-900 p-4 rounded-lg shadow cursor-pointer transition-colors ${modelConfig.model === model.name ? 'ring-2 ring-blue-500 bg-blue-50 dark:bg-blue-500/10' : 'hover:bg-gray-50 dark:hover:bg-ink-800/50'}`}
                          onClick={() => setModelConfig((prev: ModelConfig) => ({ ...prev, model: model.name }))}
                        >
                          <h3 className="font-bold">{model.name}</h3>
                          <p className="text-gray-600 dark:text-ink-300">Size: {model.size}</p>
                          <p className="text-gray-600 dark:text-ink-300">Modified: {model.modified}</p>
                        </div>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            </div>
          </div>
        </ModalFrame>
      )}

      {modals.deviceSettings && (
        <ModalFrame
          title="Audio Device Settings"
          onClose={() => onClose('deviceSettings')}
          footer={
            <button
              onClick={() => {
                const micDevice = selectedDevices.micDevice ? cachedDeviceLabel(selectedDevices.micDevice) : 'Default';
                const systemDevice = selectedDevices.systemDevice ? cachedDeviceLabel(selectedDevices.systemDevice) : 'Default';
                toast.success('Devices selected', { description: `Microphone: ${micDevice}, System Audio: ${systemDevice}` });
                onClose('deviceSettings');
              }}
              className={primaryBtn}
            >
              Done
            </button>
          }
        >
          <DeviceSelection selectedDevices={selectedDevices} onDeviceChange={setSelectedDevices} disabled={isRecording} />
        </ModalFrame>
      )}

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

      {modals.errorAlert && (
        <div className="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50">
          <Alert className="max-w-md mx-4 border-red-200 dark:border-red-500/30 bg-white dark:bg-ink-900 shadow-xl">
            <AlertTitle className="text-red-800 dark:text-red-200">Recording Stopped</AlertTitle>
            <AlertDescription className="text-red-700 dark:text-red-300">
              {messages.errorAlert}
              <button onClick={() => onClose('errorAlert')} className="ml-2 text-red-600 dark:text-red-400 underline">Dismiss</button>
            </AlertDescription>
          </Alert>
        </div>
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
