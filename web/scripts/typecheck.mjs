import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import esbuild from 'esbuild';
import { parseAst } from 'rollup/parseAst';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const WEB_DIR = path.resolve(__dirname, '..');
const SRC_DIR = path.join(WEB_DIR, 'src');
const SCRIPTS_DIR = __dirname;

const KNOWN_GLOBALS = new Set([
  // ECMAScript built-ins
  'Array', 'Boolean', 'Date', 'Error', 'EvalError', 'RangeError', 'ReferenceError',
  'SyntaxError', 'TypeError', 'URIError', 'Function', 'Infinity', 'JSON', 'Map',
  'Math', 'NaN', 'Number', 'Object', 'Promise', 'Proxy', 'Reflect', 'RegExp',
  'Set', 'String', 'Symbol', 'WeakMap', 'WeakSet', 'BigInt',
  'ArrayBuffer', 'DataView', 'Float32Array', 'Float64Array', 'Int16Array',
  'Int32Array', 'Int8Array', 'Uint16Array', 'Uint32Array', 'Uint8Array',
  'Uint8ClampedArray', 'decodeURI', 'decodeURIComponent', 'encodeURI',
  'encodeURIComponent', 'isFinite', 'isNaN', 'parseFloat', 'parseInt', 'undefined',
  'globalThis', 'Intl',
  // Browser / DOM / Web APIs
  'window', 'self', 'document', 'navigator', 'location', 'history', 'screen',
  'localStorage', 'sessionStorage', 'console', 'fetch', 'Headers', 'Request',
  'Response', 'AbortController', 'AbortSignal', 'URL', 'URLSearchParams',
  'FormData', 'Blob', 'File', 'FileReader', 'WebSocket', 'MediaSource',
  'SourceBuffer', 'MediaStream', 'RTCPeerConnection', 'AudioContext',
  'webkitAudioContext', 'Image', 'Audio', 'HTMLElement', 'Element', 'Node',
  'Event', 'CustomEvent', 'setTimeout', 'clearTimeout', 'setInterval',
  'clearInterval', 'requestAnimationFrame', 'cancelAnimationFrame',
  'queueMicrotask', 'structuredClone', 'atob', 'btoa', 'crypto', 'performance',
  'alert', 'confirm', 'prompt',
]);

function listFiles(dir, exts, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      listFiles(full, exts, out);
    } else if (entry.isFile() && exts.some((ext) => entry.name.endsWith(ext))) {
      out.push(full);
    }
  }
  return out;
}

function collectPatternBindings(pattern, outSet) {
  if (!pattern || typeof pattern !== 'object') return;
  switch (pattern.type) {
    case 'Identifier':
      outSet.add(pattern.name);
      break;
    case 'RestElement':
      collectPatternBindings(pattern.argument, outSet);
      break;
    case 'AssignmentPattern':
      collectPatternBindings(pattern.left, outSet);
      break;
    case 'ArrayPattern':
      for (const el of pattern.elements) {
        if (el) collectPatternBindings(el, outSet);
      }
      break;
    case 'ObjectPattern':
      for (const prop of pattern.properties) {
        if (prop.type === 'RestElement') {
          collectPatternBindings(prop.argument, outSet);
        } else if (prop.type === 'Property') {
          collectPatternBindings(prop.value, outSet);
        }
      }
      break;
    default:
      break;
  }
}

function collectHoistedVarAndFuncDecls(node, fnScope, isRootFunctionBody = false) {
  if (!node || typeof node !== 'object') return;
  if (
    !isRootFunctionBody &&
    (node.type === 'FunctionDeclaration' ||
      node.type === 'FunctionExpression' ||
      node.type === 'ArrowFunctionExpression')
  ) {
    if (node.type === 'FunctionDeclaration' && node.id?.name) {
      fnScope.add(node.id.name);
    }
    return;
  }
  if (node.type === 'VariableDeclaration' && node.kind === 'var') {
    for (const decl of node.declarations) {
      collectPatternBindings(decl.id, fnScope);
    }
    return;
  }
  for (const key of Object.keys(node)) {
    if (key === 'type' || key === 'start' || key === 'end') continue;
    const val = node[key];
    if (Array.isArray(val)) {
      for (const item of val) {
        if (item && typeof item.type === 'string') {
          collectHoistedVarAndFuncDecls(item, fnScope, false);
        }
      }
    } else if (val && typeof val.type === 'string') {
      collectHoistedVarAndFuncDecls(val, fnScope, false);
    }
  }
}

function collectBlockLexicalDecls(statements, blockScope) {
  for (const stmt of statements) {
    if (!stmt) continue;
    if (stmt.type === 'VariableDeclaration' && stmt.kind !== 'var') {
      for (const decl of stmt.declarations) {
        collectPatternBindings(decl.id, blockScope);
      }
    } else if (stmt.type === 'ClassDeclaration' && stmt.id?.name) {
      blockScope.add(stmt.id.name);
    } else if (stmt.type === 'FunctionDeclaration' && stmt.id?.name) {
      blockScope.add(stmt.id.name);
    } else if (stmt.type === 'ImportDeclaration') {
      for (const spec of stmt.specifiers || []) {
        if (spec.local?.name) blockScope.add(spec.local.name);
      }
    } else if (stmt.type === 'ExportNamedDeclaration' && stmt.declaration) {
      collectBlockLexicalDecls([stmt.declaration], blockScope);
    } else if (stmt.type === 'ExportDefaultDeclaration' && stmt.declaration) {
      const d = stmt.declaration;
      if ((d.type === 'FunctionDeclaration' || d.type === 'ClassDeclaration') && d.id?.name) {
        blockScope.add(d.id.name);
      }
    }
  }
}

export function findUndeclaredIdentifiers(jsCode) {
  const ast = parseAst(jsCode);
  const undeclared = [];

  const isDeclared = (name, scopes) => {
    if (KNOWN_GLOBALS.has(name)) return true;
    for (let i = scopes.length - 1; i >= 0; i -= 1) {
      if (scopes[i].has(name)) return true;
    }
    return false;
  };

  const walkPatternDefaultsAndComputed = (pattern, scopes) => {
    if (!pattern || typeof pattern !== 'object') return;
    switch (pattern.type) {
      case 'AssignmentPattern':
        walkPatternDefaultsAndComputed(pattern.left, scopes);
        walk(pattern.right, scopes);
        break;
      case 'RestElement':
        walkPatternDefaultsAndComputed(pattern.argument, scopes);
        break;
      case 'ArrayPattern':
        for (const el of pattern.elements) {
          if (el) walkPatternDefaultsAndComputed(el, scopes);
        }
        break;
      case 'ObjectPattern':
        for (const prop of pattern.properties) {
          if (prop.type === 'RestElement') {
            walkPatternDefaultsAndComputed(prop.argument, scopes);
          } else if (prop.type === 'Property') {
            if (prop.computed) walk(prop.key, scopes);
            walkPatternDefaultsAndComputed(prop.value, scopes);
          }
        }
        break;
      default:
        break;
    }
  };

  const walkFunction = (node, parentScopes) => {
    const fnScope = new Set();
    if (node.id?.name && node.type === 'FunctionExpression') {
      fnScope.add(node.id.name);
    }
    if (node.type !== 'ArrowFunctionExpression') {
      fnScope.add('arguments');
    }
    for (const p of node.params || []) {
      collectPatternBindings(p, fnScope);
    }
    if (node.body?.type === 'BlockStatement') {
      collectHoistedVarAndFuncDecls(node.body, fnScope, true);
      collectBlockLexicalDecls(node.body.body || [], fnScope);
    }
    const nextScopes = [...parentScopes, fnScope];
    for (const p of node.params || []) {
      walkPatternDefaultsAndComputed(p, nextScopes);
    }
    if (node.body?.type === 'BlockStatement') {
      for (const stmt of node.body.body || []) {
        walk(stmt, nextScopes);
      }
    } else if (node.body) {
      walk(node.body, nextScopes);
    }
  };

  const walk = (node, scopes) => {
    if (!node || typeof node !== 'object') return;
    switch (node.type) {
      case 'Program': {
        const modScope = new Set();
        collectHoistedVarAndFuncDecls(node, modScope, true);
        collectBlockLexicalDecls(node.body || [], modScope);
        const nextScopes = [...scopes, modScope];
        for (const stmt of node.body || []) {
          walk(stmt, nextScopes);
        }
        return;
      }
      case 'BlockStatement': {
        const blockScope = new Set();
        collectBlockLexicalDecls(node.body || [], blockScope);
        const nextScopes = [...scopes, blockScope];
        for (const stmt of node.body || []) {
          walk(stmt, nextScopes);
        }
        return;
      }
      case 'ForStatement': {
        const forScope = new Set();
        if (node.init?.type === 'VariableDeclaration' && node.init.kind !== 'var') {
          for (const decl of node.init.declarations) {
            collectPatternBindings(decl.id, forScope);
          }
        }
        const nextScopes = [...scopes, forScope];
        if (node.init) walk(node.init, nextScopes);
        if (node.test) walk(node.test, nextScopes);
        if (node.update) walk(node.update, nextScopes);
        if (node.body) walk(node.body, nextScopes);
        return;
      }
      case 'ForInStatement':
      case 'ForOfStatement': {
        const forScope = new Set();
        if (node.left?.type === 'VariableDeclaration' && node.left.kind !== 'var') {
          for (const decl of node.left.declarations) {
            collectPatternBindings(decl.id, forScope);
          }
        }
        const nextScopes = [...scopes, forScope];
        walk(node.right, scopes);
        if (node.left?.type === 'VariableDeclaration') {
          for (const decl of node.left.declarations) {
            walkPatternDefaultsAndComputed(decl.id, nextScopes);
          }
        } else {
          walk(node.left, nextScopes);
        }
        walk(node.body, nextScopes);
        return;
      }
      case 'SwitchStatement': {
        walk(node.discriminant, scopes);
        const swScope = new Set();
        for (const c of node.cases || []) {
          collectBlockLexicalDecls(c.consequent || [], swScope);
        }
        const nextScopes = [...scopes, swScope];
        for (const c of node.cases || []) {
          if (c.test) walk(c.test, nextScopes);
          for (const s of c.consequent || []) walk(s, nextScopes);
        }
        return;
      }
      case 'CatchClause': {
        const catchScope = new Set();
        if (node.param) collectPatternBindings(node.param, catchScope);
        const nextScopes = [...scopes, catchScope];
        if (node.param) walkPatternDefaultsAndComputed(node.param, nextScopes);
        if (node.body) {
          collectBlockLexicalDecls(node.body.body || [], catchScope);
          for (const s of node.body.body || []) walk(s, nextScopes);
        }
        return;
      }
      case 'FunctionDeclaration':
      case 'FunctionExpression':
      case 'ArrowFunctionExpression':
        walkFunction(node, scopes);
        return;
      case 'ClassDeclaration':
      case 'ClassExpression': {
        const clsScope = new Set();
        if (node.id?.name) clsScope.add(node.id.name);
        const nextScopes = [...scopes, clsScope];
        if (node.superClass) walk(node.superClass, scopes);
        if (node.body) walk(node.body, nextScopes);
        return;
      }
      case 'MethodDefinition':
      case 'PropertyDefinition':
        if (node.computed) walk(node.key, scopes);
        if (node.value) walk(node.value, scopes);
        return;
      case 'VariableDeclarator':
        walkPatternDefaultsAndComputed(node.id, scopes);
        if (node.init) walk(node.init, scopes);
        return;
      case 'AssignmentExpression':
        if (node.left?.type === 'Identifier') {
          walk(node.left, scopes);
        } else if (
          node.left?.type === 'ObjectPattern' ||
          node.left?.type === 'ArrayPattern'
        ) {
          walkPatternDefaultsAndComputed(node.left, scopes);
        } else {
          walk(node.left, scopes);
        }
        walk(node.right, scopes);
        return;
      case 'MemberExpression':
        walk(node.object, scopes);
        if (node.computed) walk(node.property, scopes);
        return;
      case 'Property':
        if (node.computed) walk(node.key, scopes);
        walk(node.value, scopes);
        return;
      case 'ImportDeclaration':
        return;
      case 'ExportNamedDeclaration':
        if (node.declaration) {
          walk(node.declaration, scopes);
        } else if (!node.source) {
          for (const spec of node.specifiers || []) {
            if (spec.local) walk(spec.local, scopes);
          }
        }
        return;
      case 'ExportAllDeclaration':
        return;
      case 'LabeledStatement':
        walk(node.body, scopes);
        return;
      case 'BreakStatement':
      case 'ContinueStatement':
        return;
      case 'UnaryExpression':
        if (node.operator === 'typeof' && node.argument?.type === 'Identifier') {
          return;
        }
        walk(node.argument, scopes);
        return;
      case 'Identifier':
        if (!isDeclared(node.name, scopes)) {
          undeclared.push({ name: node.name, start: node.start });
        }
        return;
      default:
        break;
    }

    for (const key of Object.keys(node)) {
      if (key === 'type' || key === 'start' || key === 'end') continue;
      const val = node[key];
      if (Array.isArray(val)) {
        for (const item of val) {
          if (item && typeof item.type === 'string') {
            walk(item, scopes);
          }
        }
      } else if (val && typeof val.type === 'string') {
        walk(val, scopes);
      }
    }
  };

  walk(ast, []);
  return undeclared;
}

export function checkSourceIdentifiers(code, filename = 'input.jsx') {
  const transformed = esbuild.transformSync(code, {
    loader: filename.endsWith('.jsx') ? 'jsx' : 'js',
    jsx: 'automatic',
    jsxImportSource: 'preact',
    sourcefile: filename,
  });
  return findUndeclaredIdentifiers(transformed.code);
}

async function main() {
  const startedAt = Date.now();

  // 1) Node syntax check on all plain .js and .mjs files
  const plainJsFiles = [
    ...listFiles(SRC_DIR, ['.js']),
    ...listFiles(SCRIPTS_DIR, ['.js', '.mjs']),
  ];
  for (const file of plainJsFiles) {
    execFileSync(process.execPath, ['--check', file], {
      cwd: WEB_DIR,
      stdio: 'pipe',
    });
  }

  // 2) esbuild JSX/ESM parse + AST lexical scope check on every file in web/src/
  const allSrcFiles = listFiles(SRC_DIR, ['.js', '.jsx']);
  const scopeErrors = [];
  for (const file of allSrcFiles) {
    const code = fs.readFileSync(file, 'utf8');
    const rel = path.relative(WEB_DIR, file).replace(/\\/g, '/');
    const undeclared = checkSourceIdentifiers(code, file);
    for (const hit of undeclared) {
      scopeErrors.push(`[undeclared-ident] ${rel} references undeclared identifier "${hit.name}"`);
    }
  }
  if (scopeErrors.length > 0) {
    console.error(`Typecheck FAILED (${scopeErrors.length} undeclared identifier(s)):`);
    for (const err of scopeErrors) {
      console.error('  - ' + err);
    }
    process.exit(1);
  }

  // 3) Full import-graph & named-export resolution check from src/main.jsx
  await esbuild.build({
    entryPoints: [path.join(SRC_DIR, 'main.jsx')],
    bundle: true,
    splitting: true,
    format: 'esm',
    jsx: 'automatic',
    jsxImportSource: 'preact',
    outdir: path.join(WEB_DIR, 'node_modules/.cache/typecheck-out'),
    write: false,
    logLevel: 'silent',
    external: ['*.css'],
  });

  const elapsedMs = Date.now() - startedAt;
  console.log(
    `Typecheck PASSED (${plainJsFiles.length} node --check, ${allSrcFiles.length} JSX/ESM parsed, scope-checked & graph-verified in ${elapsedMs}ms).`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  main().catch((err) => {
    console.error('Typecheck FAILED:', err?.message || err);
    process.exit(1);
  });
}
