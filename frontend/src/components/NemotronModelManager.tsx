import {
  RemoteRuntimeModelManager,
  type RemoteRuntimeModelManagerProps,
  type RemoteRuntimeProviderConfig,
} from './RemoteRuntimeModelManager';

const NEMOTRON_CONFIG: RemoteRuntimeProviderConfig = {
  provider: 'nemotron',
  prefix: 'nemotron',
  label: 'Nemotron',
  deleteTitle: 'Delete Nemotron',
  deleteErrorTitle: 'Could not delete Nemotron',
  description:
    "NVIDIA's full 30B-A4B model, run by NVIDIA's native NeMo-Speech.cpp on the GPU. Audio stays on this device. The model detects the spoken language and, when speaker labels are on, tells speakers apart. Speed depends on your Mac; real-time transcription is not guaranteed.",
  detailsUrl: 'https://huggingface.co/AtomicChat/NVIDIA-Nemotron-3.5-Transcribe-30B-A4B-GGUF',
  unsupportedMessage: 'This runtime requires macOS on Apple silicon.',
  formatDetails: model => [`${(model.size_mb / 1000).toFixed(1)} GB download`, `Apple silicon · ${model.memory}`],
  deleteMessage: (model, hasOtherAvailable) =>
    hasOtherAvailable
      ? `Delete ${model.display_name}? The shared encoder and runtime stay for the other Nemotron model.`
      : `Delete ${model.display_name} with its shared encoder and runtime? This frees about ${Math.round(model.size_mb / 1000)} GB.`,
};

export function NemotronModelManager(props: RemoteRuntimeModelManagerProps) {
  return <RemoteRuntimeModelManager config={NEMOTRON_CONFIG} {...props} />;
}
