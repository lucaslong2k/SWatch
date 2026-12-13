import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const WEB_DIR = path.resolve(__dirname, '..');
const SRC_DIR = path.join(WEB_DIR, 'src');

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

function stripCommentsPreserveLines(source) {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
    .replace(/(^|[^:\\])\/\/.*$/gm, (m, prefix) => `${prefix}`);
}

function findDuplicateLocaleKeys(filePath) {
  const errors = [];
  const raw = fs.readFileSync(filePath, 'utf8');
  const seen = new Map();
  const lines = raw.split('\n');
  for (let i = 0; i < lines.length; i += 1) {
    const m = lines[i].match(/^\s{2}([a-zA-Z0-9_]+)\s*:/);
    if (!m) continue;
    const key = m[1];
    if (seen.has(key)) {
      errors.push(
        `[duplicate-key] ${path.relative(WEB_DIR, filePath)}:${i + 1} duplicates "${key}" (first at line ${seen.get(key)})`,
      );
    } else {
      seen.set(key, i + 1);
    }
  }
  return errors;
}

function checkButtonTypes(relPath, cleaned) {
  const errors = [];
  const openTagRe = /<button\b([^>]*)>/gs;
  for (const m of cleaned.matchAll(openTagRe)) {
    const attrs = m[1] || '';
    if (!/\btype\s*=/.test(attrs)) {
      const line = cleaned.slice(0, m.index).split('\n').length;
      errors.push(`[button-type] ${relPath}:${line} <button> must declare explicit type="button"|"submit"|"reset"`);
    }
  }
  return errors;
}

function checkHygiene(relPath, rawSource) {
  const errors = [];
  const cleaned = stripCommentsPreserveLines(rawSource);
  const rules = [
    { name: 'no-eval', re: /\beval\s*\(/g, msg: 'eval() is forbidden' },
    { name: 'no-new-function', re: /\bnew\s+Function\s*\(/g, msg: 'new Function() is forbidden' },
    { name: 'no-dangerous-html', re: /\bdangerouslySetInnerHTML\b/g, msg: 'dangerouslySetInnerHTML is forbidden' },
    { name: 'no-inner-html', re: /\.innerHTML\s*=/g, msg: 'innerHTML assignment is forbidden' },
    { name: 'no-debugger', re: /(^|\n)\s*debugger\s*;?/g, msg: 'stray debugger statement' },
    { name: 'no-console-log', re: /\bconsole\.log\s*\(/g, msg: 'stray console.log() in src' },
  ];

  for (const rule of rules) {
    for (const m of cleaned.matchAll(rule.re)) {
      const line = cleaned.slice(0, m.index).split('\n').length;
      errors.push(`[${rule.name}] ${relPath}:${line} ${rule.msg}`);
    }
  }

  if (relPath.endsWith('.jsx')) {
    errors.push(...checkButtonTypes(relPath, cleaned));
  }

  // Verify relative imports resolve to real files
  const importRe = /(?:import|export)\s+(?:[^'"]*?\s+from\s+)?['"](\.[^'"]+)['"]|\bimport\s*\(\s*['"](\.[^'"]+)['"]\s*\)/g;
  const baseDir = path.dirname(path.join(WEB_DIR, relPath));
  for (const m of cleaned.matchAll(importRe)) {
    const spec = m[1] || m[2];
    const resolved = path.resolve(baseDir, spec);
    if (!fs.existsSync(resolved) || !fs.statSync(resolved).isFile()) {
      const line = cleaned.slice(0, m.index).split('\n').length;
      errors.push(`[broken-import] ${relPath}:${line} cannot resolve "${spec}"`);
    }
  }

  return errors;
}

function main() {
  const startedAt = Date.now();

  execFileSync(process.execPath, [path.join(__dirname, 'checkI18n.mjs')], {
    cwd: WEB_DIR,
    stdio: 'inherit',
  });
  execFileSync(process.execPath, [path.join(__dirname, 'checkI18n.mjs'), '--self-test'], {
    cwd: WEB_DIR,
    stdio: 'inherit',
  });

  const errors = [];
  errors.push(...findDuplicateLocaleKeys(path.join(SRC_DIR, 'locales/vi.js')));
  errors.push(...findDuplicateLocaleKeys(path.join(SRC_DIR, 'locales/en.js')));

  const srcFiles = listFiles(SRC_DIR, ['.js', '.jsx']);
  for (const file of srcFiles) {
    const rel = path.relative(WEB_DIR, file).replace(/\\/g, '/');
    const content = fs.readFileSync(file, 'utf8');
    errors.push(...checkHygiene(rel, content));
  }

  const elapsedMs = Date.now() - startedAt;
  if (errors.length > 0) {
    console.error(`Lint FAILED (${errors.length} issue(s) in ${elapsedMs}ms):`);
    for (const err of errors) {
      console.error('  - ' + err);
    }
    process.exit(1);
  }

  console.log(`Lint PASSED (${srcFiles.length} source files checked in ${elapsedMs}ms).`);
}

main();
