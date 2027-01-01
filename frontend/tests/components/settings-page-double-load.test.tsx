import { afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const invoke = mock(async (_command: string, _args?: unknown) => ({
  provider: 'localWhisper',
  model: 'large-v3',
  apiKey: null,
}));
mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('next/navigation', () => ({ useRouter: () => ({ back: () => {} }) }));
mock.module('framer-motion', () => ({ motion: { div: (props: any) => <div>{props.children}</div> } }));
mock.module('lucide-react', () => {
  const Icon = () => null;
  return { ArrowLeft: Icon, Settings2: Icon, Mic: Icon, Database: Icon, SparkleIcon: Icon, FlaskConical: Icon };
});

const setTranscriptModelConfig = mock((_config: any) => {});
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({
    transcriptModelConfig: { provider: 'parakeet', model: 'parakeet-tdt-0.6b-v3', apiKey: null },
    setTranscriptModelConfig,
  }),
}));

const Empty = () => null;
for (const path of [
  '../../src/components/TranscriptSettings',
  '../../src/components/RecordingSettings',
  '../../src/components/PreferenceSettings',
  '../../src/components/SummaryModelSettings',
  '../../src/components/BetaSettings',
]) {
  mock.module(path, () => ({
    TranscriptSettings: Empty,
    RecordingSettings: Empty,
    PreferenceSettings: Empty,
    SummaryModelSettings: Empty,
    BetaSettings: Empty,
  }));
}
mock.module('../../src/components/ui/tabs', () => ({
  Tabs: (props: any) => <div>{props.children}</div>,
  TabsList: (props: any) => <div>{props.children}</div>,
  TabsTrigger: (props: any) => <button>{props.children}</button>,
  TabsContent: (props: any) => <div>{props.children}</div>,
}));

const { default: SettingsPage } = await import('../../src/app/settings/page');
let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  invoke.mockClear();
  setTranscriptModelConfig.mockClear();
});

test('opening settings does not reload and overwrite the current transcript config', async () => {
  await act(async () => { renderer = create(<SettingsPage />); });
  await act(async () => {});
  expect(invoke.mock.calls.filter(([command]) => command === 'api_get_transcript_config')).toEqual([]);
  expect(setTranscriptModelConfig).not.toHaveBeenCalled();
});
