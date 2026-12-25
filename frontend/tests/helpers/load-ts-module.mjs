import fs from 'node:fs';
import vm from 'node:vm';
import ts from 'typescript';

const defaultCompilerOptions = {
  module: ts.ModuleKind.CommonJS,
  target: ts.ScriptTarget.ES2020,
  jsx: ts.JsxEmit.ReactJSX,
  esModuleInterop: true,
};

export function extractUseStateNames(sourceOrPath, fileName = 'component.tsx') {
  const source = fs.existsSync(sourceOrPath) ? fs.readFileSync(sourceOrPath, 'utf8') : sourceOrPath;
  const ast = ts.createSourceFile(fileName, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const stateNames = [];
  function visit(node) {
    if (
      ts.isVariableDeclaration(node) &&
      ts.isArrayBindingPattern(node.name) &&
      node.initializer &&
      ts.isCallExpression(node.initializer) &&
      node.initializer.expression.getText(ast) === 'useState'
    ) {
      stateNames.push(node.name.elements[0].name.getText(ast));
    }
    ts.forEachChild(node, visit);
  }
  visit(ast);
  return stateNames;
}

export function loadTsModule(sourcePath, requireFn, globals = {}, compilerOptions = defaultCompilerOptions) {
  const source = fs.readFileSync(sourcePath, 'utf8');
  const compiled = ts.transpileModule(source, { compilerOptions }).outputText;
  const module = { exports: {} };
  vm.runInNewContext(compiled, {
    module,
    exports: module.exports,
    require: requireFn,
    ...globals,
  });
  return module.exports;
}

export function createFakeHooks(stateNames, seeds = {}, { onEffect } = {}) {
  let stateCursor = 0;
  let refCursor = 0;
  const states = new Map(Object.entries(seeds));
  const refs = [];
  const effects = [];
  const hooks = {
    useState(initial) {
      const key = stateNames[stateCursor++];
      if (!states.has(key)) {
        states.set(key, typeof initial === 'function' ? initial() : initial);
      }
      return [
        states.get(key),
        value => states.set(key, typeof value === 'function' ? value(states.get(key)) : value),
      ];
    },
    useRef(initial) {
      const index = refCursor++;
      return (refs[index] ||= { current: initial });
    },
    useEffect(effect) {
      if (onEffect) onEffect(effect);
      else effects.push(effect);
    },
    useCallback: fn => fn,
    useMemo: fn => fn(),
  };
  return {
    hooks,
    states,
    effects,
    reset() {
      stateCursor = 0;
      refCursor = 0;
      effects.length = 0;
    },
  };
}

export function nodes(node) {
  if (!node || typeof node !== 'object') return [];
  if (Array.isArray(node)) return node.flatMap(nodes);
  return [node, ...nodes(node.props?.children)];
}

export function text(node) {
  if (Array.isArray(node)) return node.map(text).join('');
  if (node === null || node === undefined || typeof node === 'boolean') return '';
  if (typeof node !== 'object') return String(node);
  return text(node.props?.children);
}

export async function settle(rounds = 20) {
  for (let i = 0; i < rounds; i++) await Promise.resolve();
}
