import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import ts from 'typescript';
const source = fs.readFileSync(new URL('../../src/hooks/useTranscriptRecovery.ts', import.meta.url), 'utf8');
const saved = [];
const row = { id: 1, text: 'Hello', timestamp: '00:01', confidence: 0.9, sequenceId: 1,
  audio_start_time: 1, audio_end_time: 2, duration: 1, speaker_id: null, speaker_label: 'Multiple speakers',
  speaker_profile_id: null, speaker_source: 'mixed', speaker_color: '#ea580c', is_overlap: true,
  candidate_speaker_ids: ['alice', 'bob'], diarization_status: 'provisional',
  diarization_method: 'live_source_wespeaker', diarization_confidence: 0.7 };
// A different meeting is recording while the old one is recovered.
const liveFolder = '/recordings/Live meeting';
const calls = [];
const makeRequire = (metadata, recoverAudio, storage = {}) => name => {
  if (name === 'react') return { useState: value => [value, () => {}], useCallback: fn => fn };
  if (name === '@tauri-apps/api/core') return { invoke: async (command, args) => {
    calls.push({ command, folder: args?.meetingFolder });
    if (command === 'get_meeting_folder_path') return liveFolder;
    if (command === 'recover_audio_from_checkpoints') return recoverAudio();
    return undefined;
  } };
  if (name === '@/services/indexedDBService') return { indexedDBService: {
    getMeetingMetadata: async () => metadata, getTranscripts: async () => [row], markMeetingSaved: async () => {},
    ...storage,
  } };
  if (name === '@/services/storageService') return { storageService: { saveMeeting: async (...args) => {
    saved.push(args); return { meeting_id: args[0] };
  } } };
  if (name === '@/lib/summary-language-preferences') return { applyPinnedSummaryLanguageToMeeting: async () => {} };
  return {};
};
const compiled = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS } });
const recover = (metadata, recoverAudio = async () => ({ status: 'success', chunk_count: 1 }), testConsole = console, storage) => {
  const module = { exports: {} };
  vm.runInNewContext(compiled.outputText, {
    module,
    exports: module.exports,
    require: makeRequire(metadata, recoverAudio, storage),
    console: testConsole,
  });
  return module.exports.useTranscriptRecovery().recoverMeeting('meeting');
};
const result = await recover({ title: 'Recovered meeting' });
assert.equal(result.success, true);
assert.equal(saved[0][0], 'meeting', 'Recovery must save under the recording ID');
const restored = saved[0][2][0];
for (const field of ['speaker_id', 'speaker_label', 'speaker_profile_id', 'speaker_source', 'speaker_color',
  'is_overlap', 'candidate_speaker_ids', 'diarization_status', 'diarization_method', 'diarization_confidence']) {
  assert.deepEqual(restored[field], row[field], `Recovery lost ${field}`);
}
console.log('Transcript recovery preserves speaker metadata: passed');

// A meeting saved without a folder must never touch the live recording's checkpoints.
calls.length = 0;
saved.length = 0;
const withoutFolder = await recover({ title: 'Recovered meeting' });
assert.equal(withoutFolder.success, true);
const touched = calls.filter(call => call.folder === liveFolder).map(call => call.command);
assert.deepEqual(touched, [], `Recovery used the live recording's folder for: ${touched.join(', ')}`);
assert.equal(saved[0][3], null, 'Recovery saved the meeting with the live recording folder');
assert.equal(withoutFolder.audioRecoveryStatus.status, 'none');

// A saved folder is still used for audio recovery and cleanup.
calls.length = 0;
saved.length = 0;
await recover({ title: 'Recovered meeting', folderPath: '/recordings/Old meeting' });
assert.deepEqual(calls.filter(call => call.folder).map(call => [call.command, call.folder]), [
  ['recover_audio_from_checkpoints', '/recordings/Old meeting'],
  ['cleanup_checkpoints', '/recordings/Old meeting'],
]);
assert.equal(saved[0][3], '/recordings/Old meeting');
console.log('Transcript recovery only uses the folder saved with the meeting: passed');

// Failed audio recovery (failure status or rejected invoke) must keep checkpoints.
for (const [label, recoverAudio] of [
  ['failed status', async () => ({ status: 'failed', chunk_count: 2, estimated_duration_seconds: 60, message: 'FFmpeg failed' })],
  ['rejected invoke', async () => { throw new Error('FFmpeg not found'); }],
  ['none status', async () => ({ status: 'none', chunk_count: 0, estimated_duration_seconds: 0, message: 'No audio checkpoints found' })],
]) {
  calls.length = 0;
  saved.length = 0;
  const outcome = await recover(
    { title: 'Recovered meeting', folderPath: '/recordings/Old meeting' },
    recoverAudio,
    { ...console, error: () => {} },
  );
  assert.equal(outcome.success, true);
  assert.deepEqual(
    calls.filter(call => call.folder).map(call => [call.command, call.folder]),
    [['recover_audio_from_checkpoints', '/recordings/Old meeting']],
    `Cleanup ran despite ${label}`,
  );
}
console.log('Transcript recovery keeps checkpoints when audio recovery does not succeed: passed');

// A read failure is not an empty meeting. A failed mark does not undo a save.
const failing = async () => { throw new Error('storage unavailable'); };
const quiet = { ...console, error: () => {}, warn: () => {} };
saved.length = 0;
await assert.rejects(recover({ title: 'Recovered meeting' }, undefined, quiet, { getTranscripts: failing }), /storage unavailable/);
assert.equal(saved.length, 0);
assert.equal((await recover({ title: 'Recovered meeting' }, undefined, quiet, { markMeetingSaved: failing })).success, true);
console.log('Transcript recovery reports read failures and keeps a completed save: passed');

// A stored copy that is active or already in the database is not offered for recovery.
{
  const now = Date.now();
  const marked = [];
  let offered;
  const module = { exports: {} };
  vm.runInNewContext(compiled.outputText, {
    module, exports: module.exports, console: { ...console, warn: () => {} },
    require: name => {
      if (name === 'react') return { useState: value => [value, next => { if (Array.isArray(next)) offered = next; }], useCallback: fn => fn };
      if (name === '@/services/indexedDBService') return { indexedDBService: {
        getAllMeetings: async () => ['active', 'saved', 'lost'].map(meetingId => ({ meetingId, lastUpdated: now }))
          .concat({ meetingId: 'expired', lastUpdated: now - 8 * 24 * 60 * 60 * 1000 }),
        markMeetingSaved: async id => { marked.push(id); throw new Error('storage unavailable'); },
      } };
      if (name === '@/services/recordingService') return { recordingService: { getRecordingState: async () => ({ meeting_id: 'active' }) } };
      if (name === '@/services/storageService') return { storageService: { getMeetings: async () => [{ id: 'saved', title: 'Saved' }] } };
      return {};
    },
  });
  await module.exports.useTranscriptRecovery().checkForRecoverableTranscripts();
  assert.deepEqual(Array.from(offered, meeting => meeting.meetingId), ['lost']);
  assert.deepEqual(marked, ['saved']);
  console.log('Transcript recovery offers only lost recordings: passed');
}
