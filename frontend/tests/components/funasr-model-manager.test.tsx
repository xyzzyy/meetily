import React from 'react';
import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { FunAsrModelInfo } from '../../src/lib/funasr';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const dialogs = { ...await import('@tauri-apps/plugin-dialog') };
const notifications = { ...await import('sonner') };
const buttonModule = { ...await import('../../src/components/ui/button') };
const progressModule = { ...await import('../../src/components/ui/progress') };
let reply: (command: string, args?: any) => unknown | Promise<unknown>;
const invoke = mock((command: string, args?: any) => Promise.resolve().then(() => reply(command, args)));
const errorToast = mock(() => {});
const successToast = mock(() => {});
const infoToast = mock((_message: string, _options?: unknown) => {});
const handlers = new Map<string, (event: any) => void | Promise<void>>();
const confirm = mock(async (_message: string, _options?: unknown) => true);
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke }));
mock.module('@tauri-apps/api/event', () => ({ ...events, listen: async (name: string, handler: any) => {
  handlers.set(name, handler);
  return () => handlers.delete(name);
} }));
mock.module('@tauri-apps/plugin-dialog', () => ({ ...dialogs, confirm }));
mock.module('sonner', () => ({ ...notifications, toast: { error: errorToast, success: successToast, info: infoToast } }));
mock.module('../../src/components/ui/button', () => ({ ...buttonModule,
  Button: ({ children, ...props }: any) => <button {...props}>{children}</button>,
}));
mock.module('../../src/components/ui/progress', () => ({ ...progressModule,
  Progress: ({ value }: any) => <progress value={value} />,
}));
const { FunAsrModelManager } = await import('../../src/components/FunAsrModelManager');
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('@tauri-apps/plugin-dialog', () => dialogs);
  mock.module('sonner', () => notifications);
  mock.module('../../src/components/ui/button', () => buttonModule);
  mock.module('../../src/components/ui/progress', () => progressModule);
});
const model: FunAsrModelInfo = {
  name: 'nano-q4', display_name: 'Nano Q4', path: '/fixture/model',
  encoder_available: true, has_partial_download: false, has_orphaned_encoder: false, size_mb: 950,
  decoder_size_mb: 484, encoder_size_mb: 469, description: 'Test model',
  recommended: false, status: 'Available',
};
let available: FunAsrModelInfo[];
let renderer: ReactTestRenderer | undefined;
const selected = mock((_name: string) => {});
beforeEach(() => {
  available = [{ ...model }];
  invoke.mockClear(); errorToast.mockClear(); successToast.mockClear(); infoToast.mockClear(); selected.mockClear(); handlers.clear(); confirm.mockClear();
  reply = command => command === 'funasr_get_available_models' ? available
    : command === 'funasr_cancel_download' ? true : undefined;
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});
async function show(selectedModel = "previous") {
  await act(async () => { renderer = create(<FunAsrModelManager selectedModel={selectedModel} onModelSelect={selected} autoSave />); });
}
function selectButton() {
  return renderer!.root.findAllByType('button').find(button => button.props.className?.includes('min-w-0'))!;
}
async function click(title: string) {
  const button = renderer!.root.findAllByType('button').find(button => button.props.title === title)!;
  expect(button).toBeDefined();
  await act(async () => { await button.props.onClick(); });
}
test('does not change the selection or close settings when saving fails', async () => {
  reply = command => {
    if (command === 'api_save_transcript_config') throw new Error('database is locked');
    return command === 'funasr_get_available_models' ? available : undefined;
  };
  await show();
  await act(async () => { await selectButton().props.onClick(); });
  expect(selected).not.toHaveBeenCalled();
  expect(errorToast.mock.calls.length).toBe(1);
  expect(selectButton().props.disabled).toBe(false);
});
test('updates the selection only after saving succeeds and blocks competing selections', async () => {
  let finish: () => void = () => {};
  const saved = new Promise<void>(resolve => { finish = resolve; });
  reply = command => command === 'api_save_transcript_config' ? saved
    : command === 'funasr_get_available_models' ? available : undefined;
  await show();
  let saving: Promise<void>;
  await act(async () => { saving = selectButton().props.onClick(); });
  expect(selected).not.toHaveBeenCalled();
  expect(selectButton().props.disabled).toBe(true);
  await act(async () => { finish(); await saving!; });
  expect(selected).toHaveBeenCalledWith('nano-q4');
});
test('shows Cancel and saved progress when reopened during a download', async () => {
  available = [{ ...model, status: { Downloading: { progress: 42 } } }];
  await show();
  expect(renderer!.root.findByType('progress').props.value).toBe(42);
  await click('Cancel download');
  expect(invoke).toHaveBeenCalledWith('funasr_cancel_download', { modelName: 'nano-q4' });
});
test('shows a command error and clears the optimistic download state without an event', async () => {
  available = [{ ...model, status: 'Missing' }];
  reply = command => {
    if (command === 'funasr_download_model') throw new Error('engine unavailable');
    return command === 'funasr_get_available_models' ? available : undefined;
  };
  await show();
  const download = renderer!.root.findAllByType('button').find(button => button.props.children?.[1] === 'Download')!;
  await act(async () => { await download.props.onClick(); });
  expect(errorToast.mock.calls.length).toBe(1);
  expect(renderer!.root.findAllByType('progress')).toHaveLength(0);
  expect(renderer!.root.findAllByType('button').some(button => button.props.title === 'Cancel download')).toBe(false);
});
test('provides partial cleanup for a missing unshared variant with a shared encoder partial', async () => {
  available = [{ ...model, status: 'Missing', decoder_is_shared: false, has_partial_download: true }];
  await show();
  await click('Delete partial download');
  expect(confirm.mock.calls[0]?.[0]).toContain('partial');
  expect(confirm.mock.calls[0]?.[1]).toMatchObject({ title: 'Delete partial downloads?' });
  expect(invoke).toHaveBeenCalledWith('funasr_delete_model', { modelName: 'nano-q4', partialOnly: true });
});
for (const hasPartial of [true, false]) {
  test(`allows full Branch deletion for a missing model with an owned decoder (partial=${hasPartial})`, async () => {
    available = [{
      ...model,
      status: 'Missing',
      encoder_available: false,
      decoder_is_shared: false,
      has_owned_decoder: true,
      has_partial_download: hasPartial,
    }];
    await show();
    expect(renderer!.root.findAllByProps({ title: 'Delete partial download' })).toHaveLength(0);
    await click('Delete model');
    expect(confirm.mock.calls[0]?.[1]).toMatchObject({ title: 'Delete transcription model?' });
    expect(invoke).toHaveBeenCalledWith('funasr_delete_model', { modelName: 'nano-q4' });
  });
}
test('finishing a download does not change the saved model without a selection', async () => {
  await show();
  await act(async () => { await handlers.get('funasr-model-download-complete')!({ payload: { modelName: 'nano-q4' } }); });
  expect(selected).not.toHaveBeenCalled();
  expect(invoke.mock.calls.some(([command]) => command === 'api_save_transcript_config')).toBe(false);
});

test('offers cleanup for a completed encoder with no decoder or partial file', async () => {
  available = [{ ...model, status: 'Missing', has_orphaned_encoder: true }];
  reply = command => {
    if (command === 'funasr_delete_model') available = [{ ...model, status: 'Missing', encoder_available: false }];
    return command === 'funasr_get_available_models' ? available : undefined;
  };
  await show();
  expect(renderer!.root.findAllByProps({ title: 'Delete partial download' })).toHaveLength(0);
  await click('Delete unused encoder');
  expect(invoke).toHaveBeenCalledWith('funasr_delete_model', { modelName: 'nano-q4', encoderOnly: true });
  expect(confirm.mock.calls[0]?.[0]).toContain('unused shared FUN-ASR encoder');
  expect(renderer!.root.findAllByProps({ title: 'Delete unused encoder' })).toHaveLength(0);
});

test('a cancellation rejection without an event is not shown as a failure', async () => {
  available = [{ ...model, status: 'Missing' }];
  reply = command => {
    if (command === 'funasr_download_model') {
      available = [{ ...model, status: 'Missing', has_partial_download: true }];
      return Promise.reject('FUN-ASR model download cancelled');
    }
    return command === 'funasr_get_available_models' ? available : undefined;
  };
  await show();
  const download = renderer!.root.findAllByType('button').find(button => button.props.children?.[1] === 'Download')!;
  await act(async () => { await download.props.onClick(); });
  expect(errorToast).not.toHaveBeenCalled();
  expect(renderer!.root.findAllByType('progress')).toHaveLength(0);
  expect(renderer!.root.findAllByProps({ title: 'Delete partial download' }).length).toBeGreaterThan(0);
});
for (const eventFirst of [true, false]) {
  test(`a cancelled event and rejection do not show a failure (event first: ${eventFirst})`, async () => {
    available = [{ ...model, status: 'Missing' }];
    let rejectDownload: (error: unknown) => void = () => {};
    const pending = new Promise<void>((_resolve, reject) => { rejectDownload = reject; });
    reply = command => command === 'funasr_download_model' ? pending
      : command === 'funasr_get_available_models' ? available : undefined;
    await show();
    const button = renderer!.root.findAllByType('button').find(button => button.props.children?.[1] === 'Download')!;
    let download: Promise<void>;
    await act(async () => { download = button.props.onClick(); });
    available = [{ ...model, status: 'Missing', has_partial_download: true }];
    const event = () => handlers.get('funasr-model-download-error')!({ payload: {
      modelName: model.name, error: 'FUN-ASR model download cancelled', status: 'cancelled',
    } });
    await act(async () => {
      if (eventFirst) event();
      rejectDownload(new Error('FUN-ASR model download cancelled'));
      await download!;
      if (!eventFirst) event();
    });
    expect(errorToast).not.toHaveBeenCalled();
    expect(renderer!.root.findAllByType('progress')).toHaveLength(0);
  });
}
test('a no-op cancel refreshes the finished transfer instead of claiming cancellation', async () => {
  available = [{ ...model, status: { Downloading: { progress: 99 } } }];
  reply = command => {
    if (command === 'funasr_cancel_download') {
      available = [{ ...model }];
      return false;
    }
    return command === 'funasr_get_available_models' ? available : undefined;
  };
  await show();
  await click('Cancel download');
  expect(errorToast).not.toHaveBeenCalled();
  expect(renderer!.root.findAllByType('progress')).toHaveLength(0);
  expect(renderer!.root.findAllByProps({ title: 'Delete model' }).length).toBeGreaterThan(0);
});
test('an actual failure after requesting Cancel is still reported', async () => {
  available = [{ ...model, status: 'Missing' }];
  let rejectDownload: (error: unknown) => void = () => {};
  const pending = new Promise<void>((_resolve, reject) => { rejectDownload = reject; });
  reply = command => command === 'funasr_download_model' ? pending
    : command === 'funasr_get_available_models' ? available
      : command === 'funasr_cancel_download' ? true : undefined;
  await show();
  const button = renderer!.root.findAllByType('button').find(button => button.props.children?.[1] === 'Download')!;
  let download: Promise<void>;
  await act(async () => { download = button.props.onClick(); });
  await click('Cancel download');
  expect(renderer!.root.findAllByType('progress')).toHaveLength(1);
  await act(async () => { rejectDownload('Checksum mismatch'); await download!; });
  expect(errorToast.mock.calls.length).toBe(1);
});

test('a cancelled event that arrives before the cancel response leaves Cancel available on retry', async () => {
  available = [{ ...model, status: { Downloading: { progress: 30 } } }];
  let answer: (requested: boolean) => void = () => {};
  reply = command => command === 'funasr_cancel_download' ? new Promise<boolean>(resolve => { answer = resolve; })
    : command === 'funasr_download_model' ? new Promise<void>(() => {})
      : command === 'funasr_get_available_models' ? available : undefined;
  await show();
  let cancel: Promise<void>;
  await act(async () => { cancel = renderer!.root.findAllByProps({ title: 'Cancel download' })
    .find(node => node.type === 'button')!.props.onClick(); });
  expect(JSON.stringify(renderer!.toJSON())).toContain('Cancellation requested');
  available = [{ ...model, status: 'Missing', has_partial_download: true }];
  await act(async () => {
    await handlers.get('funasr-model-download-error')!({ payload: {
      modelName: model.name, error: 'FUN-ASR model download cancelled', status: 'cancelled',
    } });
  });
  await act(async () => { answer(true); await cancel!; });
  const resume = renderer!.root.findAllByType('button').find(button => button.props.children?.[1] === 'Resume')!;
  await act(async () => { resume.props.onClick(); });
  expect(renderer!.root.findAllByProps({ title: 'Cancel download' }).length).toBeGreaterThan(0);
  expect(JSON.stringify(renderer!.toJSON())).not.toContain('Cancellation requested');
});

test('the note says a selected model that is not installed is not ready', async () => {
  available = [{ ...model, status: 'Missing', has_partial_download: true }];
  await act(async () => { renderer = create(<FunAsrModelManager selectedModel="nano-q4" onModelSelect={selected} autoSave />); });
  const text = JSON.stringify(renderer!.toJSON());
  expect(text).toContain('is selected but not ready');
  expect(text).not.toContain('for transcription');
});

for (const encoderShared of [false, true]) {
  for (const decoderShared of [false, true]) {
    test(`storage notices and deletion match encoder=${encoderShared}, decoder=${decoderShared}`, async () => {
      available = [{ ...model, encoder_is_shared: encoderShared, decoder_is_shared: decoderShared }];
      await show();
      const text = JSON.stringify(renderer!.toJSON());
      const notice = encoderShared && decoderShared ? 'Shared from official Meetily. Read-only in Branch.'
        : encoderShared ? 'Decoder saved in Meetily Branch. Encoder shared from official Meetily.'
        : decoderShared ? 'Encoder saved in Meetily Branch. Decoder shared from official Meetily.'
        : 'Saved in Meetily Branch.';
      expect(text).toContain(notice);
      const remove = renderer!.root.findAllByType('button').find(button => button.props['aria-label'] === 'Delete Nano Q4');
      expect(Boolean(remove)).toBe(!decoderShared);
      await act(async () => { await selectButton().props.onClick(); });
      expect(selected).toHaveBeenCalledWith(model.name);
      if (remove) {
        await act(async () => { await remove.props.onClick(); });
        expect(confirm.mock.calls[0]?.[0]).toContain('Files from official Meetily stay unchanged');
      }
    });
  }
}
for (const selectedModel of ['previous', model.name]) {
  for (const encoderShared of [false, true]) {
    test(`Branch partial cleanup preserves a ready shared model (selected=${selectedModel}, encoderShared=${encoderShared})`, async () => {
      available = [{ ...model, encoder_is_shared: encoderShared, decoder_is_shared: true, has_partial_download: true }];
      await show(selectedModel);
      const remove = renderer!.root.findAllByType('button').find(button => button.props['aria-label'] === 'Delete partial download of Nano Q4');
      expect(remove).toBeDefined();
      expect(remove!.props['aria-disabled']).toBe(false);
      expect(remove!.props.title).toBe('Delete partial download');
      await act(async () => { await remove!.props.onClick(); });
      expect(confirm.mock.calls[0]?.[0]).toContain('partial');
      expect(confirm.mock.calls[0]?.[1]).toMatchObject({ title: 'Delete partial downloads?' });
      expect(invoke).toHaveBeenCalledWith('funasr_delete_model', { modelName: model.name, partialOnly: true });
      expect(errorToast).not.toHaveBeenCalled();
      expect(selectButton().props.disabled).toBe(false);
      expect(selected).not.toHaveBeenCalled();
    });
  }
}

test('partial cleanup does not allow deletion of a selected Branch model', async () => {
  available = [{ ...model, encoder_is_shared: false, decoder_is_shared: false, has_partial_download: true }];
  await show(model.name);
  const remove = renderer!.root.findAllByType('button').find(button => button.props['aria-label'] === 'Delete Nano Q4');
  await act(async () => { await remove!.props.onClick(); });
  expect(errorToast).toHaveBeenCalledWith('Select another model before deleting this one');
  expect(confirm).not.toHaveBeenCalled();
  expect(invoke.mock.calls.some(([command]) => command === 'funasr_delete_model')).toBe(false);
});

for (const encoderShared of [false, true]) {
  for (const decoderShared of [false, true]) {
    test(`incomplete model source notice is accurate for encoder=${encoderShared}, decoder=${decoderShared}`, async () => {
      available = [{ ...model, status: 'Missing', encoder_available: false,
        encoder_is_shared: encoderShared, decoder_is_shared: decoderShared }];
      await show();
      const text = JSON.stringify(renderer!.toJSON());
      expect(text).toContain('Downloads are saved in Meetily Branch.');
      expect(text).not.toContain('Encoder saved in Meetily Branch.');
      expect(text).not.toContain('Decoder saved in Meetily Branch.');
      if (encoderShared && decoderShared) expect(text).toContain('Encoder and decoder are shared from official Meetily.');
      else if (encoderShared) expect(text).toContain('Encoder is shared from official Meetily.');
      else if (decoderShared) expect(text).toContain('Decoder is shared from official Meetily.');
      if (encoderShared || decoderShared) expect(text).toContain('Shared files are read-only in Branch.');
      expect(selectButton().props.disabled).toBe(true);
      expect(renderer!.root.findAllByType('button').some(button => button.props.children?.includes?.('Download'))).toBe(true);
    });
  }
}

test('an unused encoder with a partial download keeps the two delete actions separate', async () => {
  available = [{ ...model, status: 'Missing', has_partial_download: true, has_orphaned_encoder: true }];
  await show();

  await click('Delete partial download');
  expect(confirm.mock.calls[0]?.[1]).toMatchObject({ title: 'Delete partial downloads?' });
  expect(invoke).toHaveBeenCalledWith('funasr_delete_model', { modelName: model.name, partialOnly: true });

  confirm.mockClear(); invoke.mockClear();
  await click('Delete unused encoder');
  expect(confirm.mock.calls[0]?.[1]).toMatchObject({ title: 'Delete unused encoder?' });
  expect(invoke).toHaveBeenCalledWith('funasr_delete_model', { modelName: model.name, encoderOnly: true });
});

for (const path of [
  { name: 'partial cleanup', title: 'Delete partial download', extra: { status: 'Missing' as const, has_partial_download: true } },
  { name: 'full Branch delete', title: 'Delete model', extra: { decoder_is_shared: false } },
  { name: 'unused encoder', title: 'Delete unused encoder', extra: { status: 'Missing' as const, has_orphaned_encoder: true } },
]) {
  test(`does not claim deletion when backend reports nothing to delete (${path.name})`, async () => {
    available = [{ ...model, ...path.extra }];
    reply = command => {
      if (command === 'funasr_delete_model') return 'Nothing to delete for nano-q4';
      return command === 'funasr_get_available_models' ? available : undefined;
    };
    await show();
    await click(path.title);
    expect(successToast).not.toHaveBeenCalled();
    expect(infoToast).toHaveBeenCalledTimes(1);
    expect(String(infoToast.mock.calls[0]?.[0])).not.toMatch(/\bdeleted$/i);
  });
}
