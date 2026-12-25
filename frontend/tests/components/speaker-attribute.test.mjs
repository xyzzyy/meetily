import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import * as jsxRuntime from 'react/jsx-runtime';
import { act, create } from 'react-test-renderer';
import { loadTsModule } from '../helpers/load-ts-module.mjs';

const sourcePath = new URL('../../src/components/MeetingDetails/SpeakerAttributeButton.tsx', import.meta.url);
const { SpeakerAttributeButton } = loadTsModule(sourcePath, name => {
  if (name === 'react') return React;
  if (name === 'react/jsx-runtime') return jsxRuntime;
  return new Proxy({}, { get: (_, key) => String(key) });
});

const text = node => {
  if (Array.isArray(node)) return node.map(text).join('');
  if (node === null || node === undefined || typeof node === 'boolean') return '';
  if (typeof node !== 'object') return String(node);
  return text(node.children ?? node.props?.children);
};

async function mountButton(profiles) {
  const attributed = [];
  const speaker = { speakerId: 'speaker-1', speakerLabel: 'Speaker 1', segmentCount: 4 };
  let renderer;
  await act(async () => {
    renderer = create(React.createElement(SpeakerAttributeButton, {
      speaker,
      profiles,
      disabled: false,
      busy: false,
      onAttribute: (target, attribution) => attributed.push({ target, attribution }),
    }));
  });
  const items = () => renderer.root.findAllByType('CommandItem');
  const type = query => act(() => {
    renderer.root.findByType('CommandInput').props.onValueChange(query);
  });
  return {
    attributed,
    items,
    type,
    root: renderer.root,
    unmount: () => act(async () => renderer.unmount()),
  };
}

const madior = { id: 'profile-1', name: 'Scrum Master Madior', speechSeconds: 30, recordingCount: 1 };

test('remembered voices are listed and choosing one attributes by id', async t => {
  const button = await mountButton([madior]);
  t.after(button.unmount);
  const [voice] = button.items();
  assert.ok(text(voice).includes('Scrum Master Madior'));
  await act(async () => voice.props.onSelect());
  assert.equal(JSON.stringify(button.attributed[0].attribution), JSON.stringify({ profileId: 'profile-1' }));
  assert.equal(button.attributed[0].target.speakerId, 'speaker-1');
});

test('a new name offers to remember a new person and attributes by name', async t => {
  const button = await mountButton([madior]);
  t.after(button.unmount);
  button.type('  Alice ');
  const offer = button.items().find(item => text(item).includes('as a new person'));
  assert.ok(offer, 'A new name must offer to remember a new person');
  assert.ok(text(offer).includes('Alice'));
  await act(async () => offer.props.onSelect());
  assert.equal(JSON.stringify(button.attributed[0].attribution), JSON.stringify({ name: 'Alice' }));
});

test('typing an existing name in any case never offers a duplicate person', async t => {
  const button = await mountButton([madior]);
  t.after(button.unmount);
  button.type('scrum master MADIOR');
  assert.equal(button.items().some(item => text(item).includes('as a new person')), false);
});

test('with no remembered voices and nothing typed, the list explains what to do', async t => {
  const button = await mountButton([]);
  t.after(button.unmount);
  assert.equal(button.items().length, 0);
  assert.ok(text(button.root).includes('Type a name to remember this speaker'));
});
