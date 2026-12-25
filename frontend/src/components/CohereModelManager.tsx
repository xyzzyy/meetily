import { formatFileSize } from '@/lib/parakeet';
import {
  RemoteRuntimeModelManager,
  type RemoteRuntimeModelManagerProps,
  type RemoteRuntimeProviderConfig,
} from './RemoteRuntimeModelManager';

const COHERE_CONFIG: RemoteRuntimeProviderConfig = {
  provider: 'cohere',
  label: 'Cohere Transcribe 2',
  description:
    "Cohere's open-weight Transcribe 2 models (Apache 2.0), run locally by CrispASR with no Python required. Audio stays on this device. Supports 14 languages, automatic language detection, and native word timestamps.",
  detailsUrl: 'https://huggingface.co/CohereLabs/cohere-transcribe-2.0',
  unsupportedMessage: 'Cohere Transcribe 2 is not available on this platform yet.',
  formatDetails: model => [`${formatFileSize(model.size_mb, true)} download`, model.memory],
  deleteMessage: (model, hasOtherAvailable) =>
    hasOtherAvailable
      ? `Delete ${model.display_name}? The shared runtime stays for the other Cohere Transcribe 2 model.`
      : `Delete ${model.display_name} with its runtime? This frees about ${formatFileSize(model.size_mb, true)}.`,
};

export function CohereModelManager(props: RemoteRuntimeModelManagerProps) {
  return <RemoteRuntimeModelManager config={COHERE_CONFIG} {...props} />;
}
