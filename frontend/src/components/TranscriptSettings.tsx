import { useEffect, useState } from 'react';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from './ui/select';
import { Label } from './ui/label';
import { ModelManager } from './WhisperModelManager';
import { ParakeetModelManager } from './ParakeetModelManager';
import { FunAsrModelManager } from './FunAsrModelManager';
import { NemotronModelManager } from './NemotronModelManager';
import { CohereModelManager } from './CohereModelManager';
import { EnhancementSettings } from './EnhancementSettings';
import { SpeakerDiarizationSettings } from './SpeakerDiarizationSettings';

export interface TranscriptModelProps {
    provider: '' | 'localWhisper' | 'parakeet' | 'funasr' | 'nemotron' | 'cohere' | 'deepgram' | 'elevenLabs' | 'groq' | 'openai';
    model: string;
    apiKey?: string | null;
}

export interface TranscriptSettingsProps {
    transcriptModelConfig: TranscriptModelProps;
    setTranscriptModelConfig: (config: TranscriptModelProps) => void;
    onModelSelect?: () => void;
}

type LocalProvider = 'localWhisper' | 'parakeet' | 'funasr' | 'nemotron' | 'cohere';
const LOCAL_PROVIDERS = new Set<string>(['localWhisper', 'parakeet', 'funasr', 'nemotron', 'cohere']);
const isLocalProvider = (provider: string): provider is LocalProvider => LOCAL_PROVIDERS.has(provider);

/** What sets each local engine apart, shown above its models. */
const LOCAL_ENGINE_NOTES: Record<LocalProvider, string> = {
    localWhisper: 'Runs on this device and uses GPU acceleration when available. Larger models are more accurate but slower and need more disk space.',
    parakeet: 'Runs on this device and is fast enough for real-time transcription. Precise is larger and more accurate; Lightning and Compact are smaller and faster.',
    cohere: 'Runs on this device with the native CrispASR runtime (Metal on Apple silicon, CPU elsewhere). Supports 14 languages with auto-detection and native 10 ms word timestamps. Nano is smaller and faster; 2B Q5_K and Q8_0 are more accurate.',
    nemotron: 'Runs on Apple silicon with NVIDIA\'s native NeMo-Speech.cpp runtime. Q2_0_M needs about 15.2 GB of disk space and a Mac with at least 24 GB of unified memory; IQ4_NL needs about 21.4 GB and at least 32 GB. Loading the model can take a minute or more.',
    funasr: 'Runs on this device on the CPU (no GPU acceleration yet). Supports auto-detect, English, Chinese and Japanese. Needs a one-time download of about 950 MB: a shared speech encoder plus the decoder you choose.',
};

export function TranscriptSettings({ transcriptModelConfig, setTranscriptModelConfig, onModelSelect }: TranscriptSettingsProps) {
    const [uiProvider, setUiProvider] = useState<TranscriptModelProps['provider']>(transcriptModelConfig.provider);

    useEffect(() => {
        setUiProvider(transcriptModelConfig.provider);
    }, [transcriptModelConfig.provider]);

    // The managers save a selection before reporting it; mirror it and close the modal.
    const handleLocalModelSelect = (provider: LocalProvider) => (modelName: string) => {
        setTranscriptModelConfig({
            ...transcriptModelConfig,
            provider,
            model: modelName
        });
        if (onModelSelect) {
            onModelSelect();
        }
    };

    const localManagerProps = (provider: LocalProvider) => ({
        selectedModel: transcriptModelConfig.provider === provider ? transcriptModelConfig.model : undefined,
        onModelSelect: handleLocalModelSelect(provider),
        autoSave: true,
    });

    return (
        <div>
            <div className="space-y-4 pb-6">
                <div>
                    <Label className="block text-sm font-medium text-gray-700 dark:text-ink-200 mb-1">
                        Transcript Model
                    </Label>
                    <div className="flex space-x-2 mx-1">
                        <Select
                            value={uiProvider}
                            onValueChange={(value) => {
                                setUiProvider(value as TranscriptModelProps['provider']);
                            }}
                        >
                            <SelectTrigger aria-label="Transcript model" className='focus:ring-1 focus:ring-blue-500 focus:border-blue-500'>
                                <SelectValue placeholder="Select provider" />
                            </SelectTrigger>
                            <SelectContent>
                                <SelectItem value="parakeet">⚡ Parakeet (Recommended - Real-time / Accurate)</SelectItem>
                                <SelectItem value="localWhisper">🏠 Local Whisper (High Accuracy)</SelectItem>
                                <SelectItem value="funasr">🌏 FUN-ASR Nano (English, Chinese, Japanese)</SelectItem>
                                <SelectItem value="cohere">Cohere Transcribe 2 (14 languages, local)</SelectItem>
                                <SelectItem value="nemotron">Nemotron 3.5 Transcribe (Apple silicon)</SelectItem>
                            </SelectContent>
                        </Select>
                    </div>
                </div>

                {!transcriptModelConfig.provider && (
                    <p className="text-sm text-muted-foreground" role="status">
                        No transcription model is selected. Choose a provider, then select a model.
                    </p>
                )}

                {!!uiProvider && isLocalProvider(uiProvider) && (
                    <div className="mt-6 space-y-3">
                        <p className="text-sm text-muted-foreground">
                            {LOCAL_ENGINE_NOTES[uiProvider]}
                        </p>
                        {uiProvider === 'localWhisper' && <ModelManager {...localManagerProps('localWhisper')} />}
                        {uiProvider === 'parakeet' && <ParakeetModelManager {...localManagerProps('parakeet')} />}
                        {uiProvider === 'cohere' && <CohereModelManager {...localManagerProps('cohere')} />}
                        {uiProvider === 'nemotron' && <NemotronModelManager {...localManagerProps('nemotron')} />}
                        {uiProvider === 'funasr' && <FunAsrModelManager {...localManagerProps('funasr')} />}
                    </div>
                )}

                <EnhancementSettings />
                <SpeakerDiarizationSettings />
            </div>
        </div>
    );
}
