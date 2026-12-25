import assert from 'node:assert/strict';
import test from 'node:test';
import { createFakeHooks, extractUseStateNames, loadTsModule, nodes, settle } from '../helpers/load-ts-module.mjs';

const sourcePath = new URL('../../src/components/MeetingDetails/TranscriptButtonGroup.tsx', import.meta.url);
const stateNames = extractUseStateNames(sourcePath, 'TranscriptButtonGroup.tsx');

function render(id, { beta = false, run = null, reviewResult = null } = {}) {
  const opened = [];
  const calls = [];
  const listeners = new Map();
  const fakeHooks = createFakeHooks(stateNames, { undoReviewId: id });
  const jsx = (type, props) => ({ type, props: props || {} });
  const { TranscriptButtonGroup } = loadTsModule(sourcePath, name => {
    if (name === 'react') return fakeHooks.hooks;
    if (name === 'react/jsx-runtime') return { jsx, jsxs: jsx };
    if (name === '@/contexts/ConfigContext') return { useConfig: () => ({ betaFeatures: { importAndRetranscribe: beta } }) };
    if (name === '@/contexts/EnhancementRunContext') return { useEnhancementRun: () => ({ run, openEnhancement: (...args) => opened.push(args) }) };
    if (name === '@tauri-apps/api/core') {
      return {
        invoke: async (command, args) => {
          calls.push({ command, args });
          if (command === 'get_enhancement_review') return reviewResult;
          return null;
        },
      };
    }
    if (name === '@tauri-apps/api/event') {
      return {
        listen: async (event, handler) => {
          listeners.set(event, handler);
          return () => listeners.delete(event);
        },
      };
    }
    if (name === 'sonner') return { toast: { success() {}, warning() {}, error() {} } };
    return new Proxy({}, { get: (_, key) => String(key) });
  });
  const renderTree = () => {
    fakeHooks.reset();
    return TranscriptButtonGroup({
      transcriptCount: 3,
      onCopyTranscript() {},
      onOpenMeetingFolder: async () => {},
      meetingId: 'meeting',
      meetingFolderPath: '/audio',
    });
  };
  const tree = renderTree();
  return { tree, renderTree, effects: fakeHooks.effects, calls, opened, listeners };
}

test('Undo remains available without beta Enhance and refreshes via enhancement review events', async () => {
  assert.equal(nodes(render(null).tree).some(n => n.props.title === 'Undo last enhancement'), false);

  const instance = render('run-1', { reviewResult: null });
  const undo = nodes(instance.tree).find(n => n.props.title === 'Undo last enhancement');
  assert.ok(undo, 'Undo remains available even when the beta Enhance setting is disabled');
  for (const effect of instance.effects) effect();
  await settle();
  assert.ok(instance.listeners.has('diarization-progress'));

  await undo.props.onClick();
  assert.equal(instance.calls[1].command, 'undo_enhancement');
  assert.equal(instance.calls[1].args.meetingId, 'meeting');
  assert.equal(instance.calls[1].args.reviewId, 'run-1');
  assert.equal(instance.calls.filter(c => c.command === 'get_enhancement_review').length, 2);

  await instance.listeners.get('diarization-progress')({ payload: { meetingId: 'other', status: 'completed' } });
  await settle();
  assert.equal(instance.calls.filter(c => c.command === 'get_enhancement_review').length, 2);

  await instance.listeners.get('diarization-progress')({ payload: { meetingId: 'meeting', status: 'completed' } });
  await settle();
  assert.equal(instance.calls.filter(c => c.command === 'get_enhancement_review').length, 3);
});

test('another meeting run greys out Enhance and explains why on hover', () => {
  const enhanceButton = tree => nodes(tree).find(n => n.type === 'Button' && nodes(n.props.children).some(c => c.props?.children === 'Enhance'));
  const busy = render(null, { beta: true, run: { meetingId: 'other', status: 'running', progress: null, error: null } });
  const blocked = enhanceButton(busy.tree);
  assert.equal(blocked.props['aria-disabled'], true);
  assert.match(blocked.props.className, /opacity-50/);
  blocked.props.onClick();
  assert.equal(busy.opened.length, 0, 'a greyed-out Enhance must not open the popup');
  assert.ok(nodes(busy.tree).some(n => n.type === 'TooltipContent' && n.props.children === 'Another meeting is being enhanced. Start this one after it finishes.'));

  const idle = render(null, { beta: true });
  const open = enhanceButton(idle.tree);
  assert.equal(open.props['aria-disabled'], undefined);
  open.props.onClick();
  assert.deepEqual(idle.opened, [['meeting', '/audio']]);
  assert.equal(nodes(idle.tree).some(n => n.type === 'TooltipContent'), false);
});
