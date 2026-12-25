import React from 'react';
import { act, create } from 'react-test-renderer';
import * as jsxRuntime from 'react/jsx-runtime';
import { loadTsModule } from './load-ts-module.mjs';

const modelSettingsPath = new URL('../../src/components/ModelSettingsModal.tsx', import.meta.url);
const ui = new Proxy({}, { get: (_, name) => String(name) });
const downloads = new Set();

export function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

export async function mountModelSettings({
  provider = 'openai',
  config = {},
  providerApiKeys: initialProviderKeys,
  confirm = async () => true,
  remove = async () => {},
  save = async () => {},
  existingKey,
  runEffects = true,
  copies = 1,
  useDomPrimitives = false,
  invokeHandler,
} = {}) {
  const defaultKey = existingKey !== undefined ? existingKey : `${provider}-test-key`;
  const original = {
    provider,
    model: 'saved-model',
    whisperModel: 'large-v3',
    apiKey: defaultKey,
    ...config,
  };
  const initialKeys = initialProviderKeys ?? {
    openai: null,
    claude: null,
    groq: null,
    openrouter: null,
    ...(original.provider in { openai: 1, claude: 1, groq: 1, openrouter: 1 }
      ? { [original.provider]: original.apiKey ?? null }
      : {}),
  };
  const calls = [];
  const notices = [];
  const saves = [];
  const writes = [];
  const changes = [];
  const storage = new Map();
  let context;
  let parentConfig;
  let renderer;
  let setShowPrimary;

  const localStorage = {
    getItem: key => storage.get(key) ?? null,
    setItem: (key, value) => {
      writes.push({ key, value });
      storage.set(key, value);
    },
  };

  const reactModule = runEffects ? React : { ...React, useEffect() {} };
  const passthrough = ({ children }) => children ?? null;
  const uiProxy = useDomPrimitives
    ? new Proxy({}, { get: () => passthrough })
    : ui;

  const { ModelSettingsModal } = loadTsModule(
    modelSettingsPath,
    name => {
      if (name === 'react') return reactModule;
      if (name === 'react/jsx-runtime') return jsxRuntime;
      if (name === '@/contexts/ConfigContext') return { useConfig: () => context };
      if (name === '@/components/Sidebar/SidebarProvider' || name === './Sidebar/SidebarProvider') {
        return { useSidebar: () => ({ serverAddress: null }) };
      }
      if (name === '@/contexts/OllamaDownloadContext') {
        return {
          useOllamaDownload: () => ({
            isDownloading: () => false,
            getProgress: () => 0,
            downloadingModels: downloads,
          }),
        };
      }
      if (name === '@tauri-apps/api/core') {
        return {
          invoke: async (command, args) => {
            calls.push({ command, args });
            if (invokeHandler) {
              const result = await invokeHandler(command, args);
              if (result !== undefined) return result;
            }
            if (command === 'api_delete_api_key') return remove(args.provider);
            if (command === 'api_get_auto_generate_setting') return false;
            return [];
          },
        };
      }
      if (name === '@tauri-apps/plugin-dialog') return { confirm: (...args) => confirm(...args) };
      if (name === 'sonner') {
        return {
          toast: new Proxy({}, { get: (_, kind) => (...args) => notices.push({ kind, args }) }),
        };
      }
      if (name === '@/lib/utils') {
        return {
          cn: (...parts) => parts.filter(Boolean).join(' '),
          isOllamaNotInstalledError: () => false,
        };
      }
      if (name === '@/components/BuiltInModelManager') {
        return { BuiltInModelManager: 'BuiltInModelManager' };
      }
      if (useDomPrimitives && name === '@/components/ui/button') {
        return { Button: props => React.createElement('button', props) };
      }
      if (useDomPrimitives && name === '@/components/ui/input') {
        return { Input: props => React.createElement('input', props) };
      }
      if (name === 'lucide-react') {
        return useDomPrimitives ? new Proxy({}, { get: () => () => null }) : ui;
      }
      if (name.startsWith('@/components/ui/')) return uiProxy;
      throw new Error(`Unexpected import: ${name}`);
    },
    {
      localStorage,
      console: { log() {}, warn() {}, error() {} },
      URL,
      setTimeout,
      clearTimeout,
      Set,
      Map,
    }
  );

  function View() {
    const [modelConfig, setModelConfig] = React.useState(original);
    const [keys, setKeys] = React.useState(initialKeys);
    const [parent, setParent] = React.useState(original);
    const [busy, setBusy] = React.useState(false);
    const busyRef = React.useRef(false);
    const keyChanges = React.useRef({});
    const [showPrimary, updateShowPrimary] = React.useState(true);
    setShowPrimary = updateShowPrimary;
    parentConfig = parent;
    context = {
      modelConfig,
      setModelConfig,
      providerApiKeys: keys,
      updateProviderApiKey: (keyProvider, value) => {
        keyChanges.current[keyProvider] = {
          version: (keyChanges.current[keyProvider]?.version ?? 0) + 1,
          value,
        };
        setKeys(previous => ({ ...previous, [keyProvider]: value }));
      },
      getProviderApiKeyChange: keyProvider =>
        keyChanges.current[keyProvider] || { version: 0, value: null },
      isModelSettingsBusy: busy,
      runModelSettingsOperation: async operation => {
        if (busyRef.current) return false;
        busyRef.current = true;
        setBusy(true);
        try {
          await operation();
          return true;
        } finally {
          busyRef.current = false;
          setBusy(false);
        }
      },
    };
    const updateParent = value => {
      changes.push(value);
      setParent(value);
    };
    const modal = () => React.createElement(ModelSettingsModal, {
      modelConfig: parent,
      setModelConfig: updateParent,
      onSave: value => {
        saves.push(JSON.parse(JSON.stringify(value)));
        return save(value);
      },
    });
    if (copies === 1) return modal();
    return React.createElement(
      React.Fragment,
      null,
      showPrimary && React.createElement('test-primary', null, modal()),
      React.createElement('test-secondary', null, modal())
    );
  }

  await act(async () => { renderer = create(React.createElement(View)); });
  const buttonType = useDomPrimitives ? 'button' : 'Button';
  const inputType = useDomPrimitives ? 'input' : 'Input';
  const button = label => renderer.root.findAll(node => node.type === buttonType && node.props.children === label)[0];
  const keyInput = () => renderer.root.find(node => node.type === inputType && node.props.placeholder === 'Enter your API key');

  return {
    calls,
    notices,
    saves,
    writes,
    changes,
    button,
    save: () => button('Save'),
    keyInput,
    get context() { return context; },
    get parent() { return parentConfig; },
    get root() { return renderer.root; },
    setShowPrimary: value => setShowPrimary(value),
    update: patch => act(async () => {
      context.setModelConfig(previous => ({ ...previous, ...patch }));
      parentConfig = { ...parentConfig, ...patch };
    }),
    unmount: () => act(async () => renderer.unmount()),
  };
}
