import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';

function nodes(node) {
  if (!node || typeof node !== 'object') return [];
  if (Array.isArray(node)) return node.flatMap(nodes);
  return [node, ...nodes(node.props?.children)];
}

function compile(relativePath) {
  return ts.transpileModule(fs.readFileSync(new URL(relativePath, import.meta.url), 'utf8'), {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2020,
      jsx: ts.JsxEmit.ReactJSX,
      esModuleInterop: true,
    },
  }).outputText;
}

const jsx = (type, props) => ({ type, props: props || {} });
const jsxRuntime = { jsx, jsxs: jsx, Fragment: 'Fragment' };
const quietConsole = { log() {}, warn() {}, error() {} };

function loadModule(relativePath, mockRequire) {
  const module = { exports: {} };
  vm.runInNewContext(compile(relativePath), {
    module, exports: module.exports, require: mockRequire,
    console: quietConsole, Set, Date,
  });
  return module.exports;
}

function renderLivePanel(showConfidenceIndicator) {
  const module = loadModule('../../src/app/_components/TranscriptPanel.tsx', name => {
    if (name === 'react') return { useMemo: fn => fn() };
    if (name === 'react/jsx-runtime') return jsxRuntime;
    if (name === '@/contexts/TranscriptContext') return { useTranscripts: () => ({
      transcripts: [], transcriptContainerRef: { current: null }, copyTranscript() {},
    }) };
    if (name === '@/contexts/ConfigContext') return { useConfig: () => ({
      transcriptModelConfig: { provider: 'localWhisper' }, showConfidenceIndicator,
    }) };
    if (name === '@/contexts/RecordingStateContext') return { useRecordingState: () => ({
      isRecording: false, isPaused: false,
    }) };
    if (name === '@/hooks/usePlatform') return { useIsLinux: () => false };
    if (name === '@/hooks/usePaginatedTranscripts') return { toSegment: segment => segment };
    if (name === '@/components/VirtualizedTranscriptView') return { VirtualizedTranscriptView: 'VirtualizedTranscriptView' };
    return new Proxy({}, { get: (_, key) => String(key) });
  });
  const tree = module.TranscriptPanel({
    isProcessingStop: false, isStopping: false, showModal() {},
    permissions: { checkPermissions() {}, isChecking: false, hasSystemAudio: true, hasMicrophone: true },
  });
  return nodes(tree).find(node => node.type === 'VirtualizedTranscriptView');
}

function renderMeetingDetailsPanel(showConfidenceIndicator) {
  const hooks = {
    useState(initial) { return [typeof initial === 'function' ? initial() : initial, () => {}]; },
    useRef(initial) { return { current: initial }; },
    useMemo: fn => fn(),
    useCallback: fn => fn,
    useEffect() {},
  };
  const module = loadModule('../../src/components/MeetingDetails/TranscriptPanel.tsx', name => {
    if (name === 'react') return hooks;
    if (name === 'react/jsx-runtime') return jsxRuntime;
    if (name === '@/contexts/ConfigContext') return { useConfig: () => ({
      diarizationSettings: { enabled: false, mode: 'live_plus_post_call' },
      isLoadingDiarizationSettings: false,
      betaFeatures: { importAndRetranscribe: false },
      showConfidenceIndicator,
    }) };
    if (name === '@/contexts/EnhancementRunContext') return { useEnhancementRun: () => ({
      run: null, openEnhancement() {},
    }) };
    if (name === '@/hooks/useSpeakerRefinementAvailability') return {
      useSpeakerRefinementAvailability: () => ({ supported: true, unavailableReason: null }),
    };
    if (name === '@tauri-apps/api/core') return { invoke: async () => undefined };
    if (name === '@tauri-apps/api/event') return { listen: async () => () => {} };
    if (name === '@tauri-apps/plugin-dialog') return { confirm: async () => true };
    if (name === 'sonner') return { toast: new Proxy({}, { get: () => () => {} }) };
    if (name === '@/components/VirtualizedTranscriptView') return { VirtualizedTranscriptView: 'VirtualizedTranscriptView' };
    return new Proxy({}, { get: (_, key) => String(key) });
  });
  const tree = module.TranscriptPanel({
    meetingId: 'meeting-a', meetingFolderPath: '/recordings/a', isRecording: false,
    segments: [{ id: 'r1', text: 'Hello', audio_start_time: 0 }],
    customPrompt: '', onPromptChange() {}, onCopyTranscript() {}, onOpenMeetingFolder() {},
  });
  return nodes(tree).find(node => node.type === 'VirtualizedTranscriptView');
}

for (const [label, render] of [
  ['live transcript panel', renderLivePanel],
  ['meeting details transcript panel', renderMeetingDetailsPanel],
]) {
  test(`${label} follows the confidence indicator setting`, () => {
    assert.equal(render(false).props.showConfidence, false);
    assert.equal(render(true).props.showConfidence, true);
  });
}
