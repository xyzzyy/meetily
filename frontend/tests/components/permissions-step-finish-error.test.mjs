import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import ts from 'typescript';
import React from 'react';
import { act, create } from 'react-test-renderer';

const compilerOptions = {
  module: ts.ModuleKind.CommonJS,
  jsx: ts.JsxEmit.React,
  esModuleInterop: true,
};

function compile(relativePath) {
  const source = fs.readFileSync(new URL(relativePath, import.meta.url), 'utf8');
  return ts.transpileModule(source, { compilerOptions }).outputText;
}

const rowCode = compile('../../src/components/onboarding/shared/PermissionRow.tsx');
const stepCode = compile('../../src/components/onboarding/steps/PermissionsStep.tsx');

test('a failed setup completion tells the user instead of doing nothing', async () => {
  const alerts = [];
  let reloaded = false;

  function useOnboarding() {
    const [permissions, setPermissions] = React.useState({
      microphone: 'authorized',
      systemAudio: 'authorized',
    });
    return {
      permissions,
      setPermissionStatus: (key, status) => setPermissions(previous => ({ ...previous, [key]: status })),
      setPermissionsSkipped() {},
      async completeOnboarding() { throw new Error('test failure'); },
    };
  }

  const Button = ({ variant, size, ...props }) => React.createElement('button', props);
  const dependencies = {
    react: React,
    'lucide-react': new Proxy({}, { get: () => () => null }),
    '@tauri-apps/api/core': { invoke: async () => false },
    '@/components/ui/button': { Button },
    '@/contexts/OnboardingContext': { useOnboarding },
    '@/lib/utils': { cn: (...classes) => classes.filter(Boolean).join(' ') },
    '../OnboardingContainer': { OnboardingContainer: ({ children }) => children },
  };

  function load(code) {
    const module = { exports: {} };
    vm.runInNewContext(code, {
      module,
      exports: module.exports,
      require: name => {
        assert.ok(name in dependencies, `Unexpected import: ${name}`);
        return dependencies[name];
      },
      console: { ...console, error() {} },
      window: { location: { reload() { reloaded = true; } } },
      alert: message => alerts.push(message),
    });
    return module.exports;
  }

  const { PermissionRow } = load(rowCode);
  dependencies['../shared'] = { PermissionRow };
  const { PermissionsStep } = load(stepCode);
  let renderer;
  await act(async () => { renderer = create(React.createElement(PermissionsStep)); });
  const finish = renderer.root.findAllByType('button').find(node => node.children.includes('Finish Setup'));
  assert.equal(finish.props.disabled, false);
  await act(async () => { await finish.props.onClick(); });

  assert.equal(reloaded, false);
  assert.ok(alerts.some(message => message.includes('Failed to complete setup')));
  await act(async () => renderer.unmount());
});
