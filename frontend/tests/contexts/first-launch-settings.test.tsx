import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const notices = { ...await import('sonner') };
const handlers = new Map<string, Set<() => void>>();
let ready = false;
let loadError: string | null = null;
let setup: () => Promise<void> = async () => {};
let onboardingStatus: unknown = null;
let parakeetAvailable = false;
const calls: string[] = [];
const toastError = mock((_title: string, _options?: { description: string }) => 'toast');

// Like Tauri, reject every command that needs the database before it is managed.
const needsDatabase = ['api_get_transcript_config', 'api_get_model_config', 'api_get_api_key', 'get_diarization_settings'];
const invoke = mock(async (command: string) => {
  if (command === 'is_database_ready') return ready;
  if (command === 'check_first_launch') return true;
  if (command === 'initialize_fresh_database') return setup();
  if (command === 'get_onboarding_status') return onboardingStatus;
  if (command === 'parakeet_init') return null;
  if (command === 'parakeet_has_available_models') return parakeetAvailable;
  if (command === 'complete_onboarding') calls.push(command);
  if (!needsDatabase.includes(command)) return null;
  calls.push(command);
  if (!ready) throw `state not managed for field \`state\` on command \`${command}\``;
  if (command === 'api_get_transcript_config') {
    if (loadError) throw loadError;
    return { provider: 'parakeet', model: 'synthetic-model' };
  }
  return null;
});
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async (name: string, handler: () => void) => {
  const set = handlers.get(name) ?? new Set();
  handlers.set(name, set.add(handler));
  return () => set.delete(handler);
} }));
mock.module('sonner', () => ({ ...notices, toast: { error: toastError, info: mock(() => 'toast') } }));

const { ConfigProvider, useConfig } = await import('../../src/contexts/ConfigContext');
const { OnboardingProvider, useOnboarding } = await import('../../src/contexts/OnboardingContext');
const { DownloadProgressStep } = await import('../../src/components/onboarding/steps/DownloadProgressStep');
let config: ReturnType<typeof useConfig>;
function Probe() { config = useConfig(); return null; }
let renderer: ReactTestRenderer;
const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
async function mount() {
  await act(async () => { renderer = create(<ConfigProvider><Probe /></ConfigProvider>); });
  await settle();
}
async function initializeDatabase() {
  ready = true;
  await act(async () => { handlers.get('database-initialized')?.forEach(handler => handler()); });
  await settle();
}

beforeEach(() => { ready = false; loadError = null; setup = async () => {}; onboardingStatus = null; parakeetAvailable = false; calls.length = 0; handlers.clear(); toastError.mockClear(); });
afterEach(async () => { await act(async () => renderer.unmount()); });
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('sonner', () => notices);
});

test('first launch waits for the database, then loads settings without an error', async () => {
  await mount();
  expect(calls).toEqual([]);
  expect(toastError).not.toHaveBeenCalled();

  await initializeDatabase();
  expect([...new Set(calls)].sort()).toEqual([...needsDatabase].sort());
  expect(config.transcriptModelConfig).toMatchObject({ provider: 'parakeet', model: 'synthetic-model' });
  expect(toastError).not.toHaveBeenCalled();
});

test('a load error after initialization still shows', async () => {
  loadError = 'synthetic read failure';
  await mount();
  await initializeDatabase();
  expect(toastError).toHaveBeenCalledWith('Could not load transcription settings', { description: 'synthetic read failure' });
});

let onboarding: ReturnType<typeof useOnboarding>;
function OnboardingProbe() { onboarding = useOnboarding(); return null; }
async function mountOnboarding() {
  await act(async () => { renderer = create(<OnboardingProvider><OnboardingProbe /></OnboardingProvider>); });
  await settle();
}

test('finishing setup without a database explains what to do', async () => {
  setup = async () => { throw 'synthetic import failure'; };
  await mountOnboarding();
  expect(toastError).toHaveBeenCalledWith('Could not set up your meeting database', expect.objectContaining({ description: 'synthetic import failure' }));

  let failure: unknown;
  await act(async () => { await onboarding.completeOnboarding().catch(error => { failure = error; }); });
  expect(String(failure)).toContain('Restart Meetily Branch');
  expect(calls).not.toContain('complete_onboarding');
});

test('a failed database setup on the download step shows only the restart instruction', async () => {
  setup = async () => { throw 'synthetic import failure'; };
  parakeetAvailable = true;
  onboardingStatus = {
    version: '1.0', completed: false, current_step: 3,
    model_status: { parakeet: 'downloaded', summary: 'downloaded', selected_summary_model: 'synthetic-model' },
    last_updated: '2027-01-01T00:00:00.000Z',
  };
  await act(async () => { renderer = create(<OnboardingProvider><DownloadProgressStep /></OnboardingProvider>); });
  await settle();
  toastError.mockClear();

  const continueButton = renderer.root.findAllByType('button').find(button => button.children.includes('Continue'));
  expect(continueButton?.props.disabled).toBe(false);
  await act(async () => { await continueButton!.props.onClick(); });

  expect(toastError).toHaveBeenCalledWith('Could not finish setup', {
    description: 'The meeting database is not set up. Restart Meetily Branch to try again.',
  });
  expect(toastError).not.toHaveBeenCalledWith('Failed to complete setup', { description: 'Please try again.' });
  expect(toastError).toHaveBeenCalledTimes(1);
});

test('finishing setup waits for the database that is still being set up', async () => {
  let finishSetup!: () => void;
  setup = () => new Promise(resolve => { finishSetup = () => { ready = true; resolve(); }; });
  await mountOnboarding();
  let done!: Promise<void>;
  await act(async () => { done = onboarding.completeOnboarding(); });
  expect(calls).not.toContain('complete_onboarding');
  await act(async () => { finishSetup(); await done; });
  expect(calls).toContain('complete_onboarding');
});
