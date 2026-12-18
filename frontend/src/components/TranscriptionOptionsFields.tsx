import React, { useEffect, useMemo } from 'react';
import { Cpu, Globe } from 'lucide-react';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from './ui/select';
import { LANGUAGES } from '@/constants/languages';
import { languagesForProvider } from '@/lib/funasr';
import type { ModelOption } from '@/hooks/useTranscriptionModels';

export function findSelectedModelOption(
  selectedModelKey: string,
  availableModels: ModelOption[]
): ModelOption | undefined {
  const colonIndex = selectedModelKey.indexOf(':');
  if (colonIndex === -1) return undefined;
  const provider = selectedModelKey.slice(0, colonIndex);
  const name = selectedModelKey.slice(colonIndex + 1);
  return availableModels.find(m => m.provider === provider && m.name === name);
}

/**
 * Reset the language to auto-detect when the selected model cannot use it.
 * Call it from the dialog, not from the fields: the dialogs hide the fields
 * (for example behind an advanced section) but still send the language.
 */
export function useSupportedLanguage(
  selectedModel: ModelOption | undefined,
  selectedLang: string,
  onLangChange: (lang: string) => void
) {
  const isParakeet = selectedModel?.provider === 'parakeet';
  const languageOptions = useMemo(
    () => languagesForProvider(selectedModel?.provider, LANGUAGES),
    [selectedModel?.provider]
  );
  useEffect(() => {
    if ((isParakeet && selectedLang !== 'auto') || !languageOptions.some(l => l.code === selectedLang)) {
      onLangChange('auto');
    }
  }, [isParakeet, languageOptions, onLangChange, selectedLang]);
}

interface TranscriptionOptionsFieldsProps {
  selectedModel: ModelOption | undefined;
  selectedLang: string;
  onLangChange: (lang: string) => void;
  availableModels: ModelOption[];
  selectedModelKey: string;
  onModelKeyChange: (key: string) => void;
  loadingModels: boolean;
  modelNotice: string | null;
  showLanguageHint?: boolean;
  showModelHint?: boolean;
  spacingClass?: string;
}

export function TranscriptionOptionsFields({
  selectedModel,
  selectedLang,
  onLangChange,
  availableModels,
  selectedModelKey,
  onModelKeyChange,
  loadingModels,
  modelNotice,
  showLanguageHint = false,
  showModelHint = false,
  spacingClass = 'space-y-2',
}: TranscriptionOptionsFieldsProps) {
  const isParakeet = selectedModel?.provider === 'parakeet';
  const isNemotron = selectedModel?.provider === 'nemotron';
  const languageOptions = useMemo(
    () => languagesForProvider(selectedModel?.provider, LANGUAGES),
    [selectedModel?.provider]
  );

  return (
    <>
      <div className={spacingClass}>
        <div className="flex items-center gap-2">
          <Globe className="h-4 w-4 text-muted-foreground" />
          <span className="text-sm font-medium">Language</span>
        </div>
        {!isParakeet ? (
          <>
            <Select value={selectedLang} onValueChange={onLangChange}>
              <SelectTrigger className="w-full">
                <SelectValue placeholder="Select language" />
              </SelectTrigger>
              <SelectContent className="max-h-60">
                {languageOptions.map(lang => (
                  <SelectItem key={lang.code} value={lang.code}>{lang.name}</SelectItem>
                ))}
              </SelectContent>
            </Select>
            {(isNemotron || showLanguageHint) && (
              <p className="text-xs text-muted-foreground">
                {isNemotron
                  ? 'Auto sends no language hint. Select the meeting language when you know it.'
                  : 'Select a specific language to improve accuracy, or use auto-detect'}
              </p>
            )}
          </>
        ) : (
          <p className="text-xs text-muted-foreground">
            Language selection isn&apos;t supported for Parakeet. It always uses automatic detection.
          </p>
        )}
      </div>

      {modelNotice && (
        <p className="text-sm text-amber-700 dark:text-amber-300" role="status">{modelNotice}</p>
      )}

      {availableModels.length > 0 && (
        <div className={spacingClass}>
          <div className="flex items-center gap-2">
            <Cpu className="h-4 w-4 text-muted-foreground" />
            <span className="text-sm font-medium">Model</span>
          </div>
          <Select value={selectedModelKey} onValueChange={onModelKeyChange} disabled={loadingModels}>
            <SelectTrigger className="w-full">
              <SelectValue placeholder={loadingModels ? 'Loading models...' : 'Select model'} />
            </SelectTrigger>
            <SelectContent>
              {availableModels.map(model => (
                <SelectItem key={`${model.provider}:${model.name}`} value={`${model.provider}:${model.name}`}>
                  {model.displayName} ({Math.round(model.size_mb)} MB)
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          {showModelHint && (
            <p className="text-xs text-muted-foreground">Choose a transcription model</p>
          )}
        </div>
      )}
    </>
  );
}

export function BatchProgressBar({
  stage,
  progressPercentage,
  message,
}: {
  stage: string;
  progressPercentage: number;
  message: string;
}) {
  return (
    <div className="space-y-2">
      <div className="relative">
        <div className="w-full bg-gray-200 dark:bg-ink-800 rounded-full h-3">
          <div
            className="bg-blue-600 h-3 rounded-full transition-all duration-300 ease-out"
            style={{ width: `${Math.min(progressPercentage, 100)}%` }}
          />
        </div>
        <div className="flex justify-between text-xs text-gray-600 dark:text-ink-300 mt-1">
          <span>{stage}</span>
          <span>{Math.round(progressPercentage)}%</span>
        </div>
      </div>
      <p className="text-sm text-muted-foreground text-center">{message}</p>
    </div>
  );
}
