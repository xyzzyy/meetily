import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from '../helpers/load-ts-module.mjs';

const sourcePath = new URL('../../src/hooks/useTranscriptRecovery.ts', import.meta.url);
const row = {
  id: 1, text: 'Hello', timestamp: '00:01', confidence: 0.9, sequence_id: 1,
  audio_start_time: 1, audio_end_time: 2, duration: 1, speaker_id: null, speaker_label: 'Multiple speakers',
  speaker_profile_id: null, speaker_source: 'mixed', speaker_color: '#ea580c', is_overlap: true,
  candidate_speaker_ids: ['alice', 'bob'], diarization_status: 'provisional',
  diarization_method: 'live_source_wespeaker', diarization_confidence: 0.7,
};
// A different meeting is recording while the old one is recovered.
const liveFolder = '/recordings/Live meeting';

function createHarness(metadata, recoverAudio = async () => ({ status: 'success', chunk_count: 1 }), testConsole = console) {
  const saved = [];
  const calls = [];
  const requireFn = name => {
    if (name === 'react') return { useState: value => [value, () => {}], useCallback: fn => fn };
    if (name === '@tauri-apps/api/core') return { invoke: async (command, args) => {
      calls.push({ command, folder: args?.meetingFolder });
      if (command === 'recover_audio_from_checkpoints') return recoverAudio();
      return undefined;
    } };
    if (name === '@/services/indexedDBService') return { indexedDBService: {
      getMeetingMetadata: async () => metadata, getTranscripts: async () => [row], markMeetingSaved: async () => {},
    } };
    if (name === '@/services/storageService') return { storageService: { saveMeeting: async (...args) => {
      saved.push(args); return { meeting_id: 'restored' };
    } } };
    if (name === '@/lib/summary-language-preferences') return { applyPinnedSummaryLanguageToMeeting: async () => {} };
    return {};
  };
  const { useTranscriptRecovery } = loadTsModule(sourcePath, requireFn, { console: testConsole });
  return {
    saved,
    calls,
    recover: () => useTranscriptRecovery().recoverMeeting('meeting'),
  };
}

test('transcript recovery preserves speaker metadata', async () => {
  const harness = createHarness({ title: 'Recovered meeting' });
  const result = await harness.recover();
  assert.equal(result.success, true);
  const restored = harness.saved[0][1][0];
  for (const field of ['speaker_id', 'speaker_label', 'speaker_profile_id', 'speaker_source', 'speaker_color',
    'is_overlap', 'candidate_speaker_ids', 'diarization_status', 'diarization_method', 'diarization_confidence']) {
    assert.deepEqual(restored[field], row[field], `Recovery lost ${field}`);
  }
});

test('transcript recovery only uses the folder saved with the meeting', async () => {
  const withoutFolderHarness = createHarness({ title: 'Recovered meeting' });
  const withoutFolder = await withoutFolderHarness.recover();
  assert.equal(withoutFolder.success, true);
  const touched = withoutFolderHarness.calls.filter(call => call.folder === liveFolder).map(call => call.command);
  assert.deepEqual(touched, [], `Recovery used the live recording's folder for: ${touched.join(', ')}`);
  assert.equal(withoutFolderHarness.saved[0][2], null, 'Recovery saved the meeting with the live recording folder');
  assert.equal(withoutFolder.audioRecoveryStatus.status, 'none');

  const withFolderHarness = createHarness({ title: 'Recovered meeting', folderPath: '/recordings/Old meeting' });
  await withFolderHarness.recover();
  assert.deepEqual(withFolderHarness.calls.filter(call => call.folder).map(call => [call.command, call.folder]), [
    ['recover_audio_from_checkpoints', '/recordings/Old meeting'],
    ['cleanup_checkpoints', '/recordings/Old meeting'],
  ]);
  assert.equal(withFolderHarness.saved[0][2], '/recordings/Old meeting');
});

test('transcript recovery keeps checkpoints when audio recovery does not succeed', async () => {
  for (const [label, recoverAudio] of [
    ['failed status', async () => ({ status: 'failed', chunk_count: 2, message: 'FFmpeg failed' })],
    ['rejected invoke', async () => { throw new Error('FFmpeg not found'); }],
    ['none status', async () => ({ status: 'none', chunk_count: 0, message: 'No audio checkpoints found' })],
  ]) {
    const harness = createHarness(
      { title: 'Recovered meeting', folderPath: '/recordings/Old meeting' },
      recoverAudio,
      { ...console, error: () => {} },
    );
    const outcome = await harness.recover();
    assert.equal(outcome.success, true);
    assert.deepEqual(
      harness.calls.filter(call => call.folder).map(call => [call.command, call.folder]),
      [['recover_audio_from_checkpoints', '/recordings/Old meeting']],
      `Cleanup ran despite ${label}`,
    );
  }
});
