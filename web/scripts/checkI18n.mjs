import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import viDict from '../src/locales/vi.js';
import enDict from '../src/locales/en.js';
import {
  hasVietnameseDiacritics,
  isPreservedOrTechnicalText,
} from '../src/utils/preservedTerms.js';
import {
  detectInitialLocale,
  interpolateTemplate,
  normalizeLocale,
  registerLocaleDict,
  translate,
} from '../src/utils/i18n.js';
import { codeToLocaleKey, localizeApiError } from '../src/utils/errorLocalizer.js';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const WEB_SRC_DIR = path.resolve(__dirname, '../src');

function extractPlaceholders(str) {
  if (typeof str !== 'string') return [];
  const found = new Set();
  for (const m of str.matchAll(/\{([a-zA-Z0-9_]+)\}/g)) {
    found.add(m[1]);
  }
  return [...found].sort();
}

function listJsFiles(dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      listJsFiles(full, out);
    } else if (entry.isFile() && /\.(js|jsx)$/.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

function stripCommentsPreserveLines(source) {
  let out = '';
  let i = 0;
  let inSingle = false;
  let inDouble = false;
  let inTemplate = false;
  while (i < source.length) {
    const ch = source[i];
    const next = source[i + 1];
    if (!inSingle && !inDouble && !inTemplate) {
      if (ch === '/' && next === '/') {
        while (i < source.length && source[i] !== '\n') {
          out += ' ';
          i += 1;
        }
        continue;
      }
      if (ch === '/' && next === '*') {
        out += '  ';
        i += 2;
        while (i < source.length && !(source[i] === '*' && source[i + 1] === '/')) {
          out += source[i] === '\n' ? '\n' : ' ';
          i += 1;
        }
        if (i < source.length) {
          out += '  ';
          i += 2;
        }
        continue;
      }
    }
    if (ch === '\\' && (inSingle || inDouble || inTemplate)) {
      out += ch + (next || '');
      i += 2;
      continue;
    }
    if (ch === "'" && !inDouble && !inTemplate) inSingle = !inSingle;
    else if (ch === '"' && !inSingle && !inTemplate) inDouble = !inDouble;
    else if (ch === '`' && !inSingle && !inDouble) inTemplate = !inTemplate;
    out += ch;
    i += 1;
  }
  return out;
}

function lineNumberAt(text, index) {
  let line = 1;
  for (let i = 0; i < index && i < text.length; i += 1) {
    if (text[i] === '\n') line += 1;
  }
  return line;
}

export function validateCatalogs(vi, en) {
  const errors = [];
  const viKeys = Object.keys(vi);
  const enKeys = Object.keys(en);
  const viSet = new Set(viKeys);
  const enSet = new Set(enKeys);

  for (const k of viKeys) {
    if (!enSet.has(k)) {
      errors.push(`[catalog] Missing key in en.js: "${k}"`);
    }
    if (typeof vi[k] !== 'string' || vi[k].trim().length === 0) {
      errors.push(`[catalog] Empty or non-string value in vi.js for "${k}"`);
    }
  }
  for (const k of enKeys) {
    if (!viSet.has(k)) {
      errors.push(`[catalog] Missing key in vi.js: "${k}"`);
    }
    if (typeof en[k] !== 'string' || en[k].trim().length === 0) {
      errors.push(`[catalog] Empty or non-string value in en.js for "${k}"`);
    } else if (hasVietnameseDiacritics(en[k])) {
      errors.push(`[catalog] Vietnamese diacritic found in en.js for "${k}": ${JSON.stringify(en[k])}`);
    }
  }
  for (const k of viKeys) {
    if (!enSet.has(k)) continue;
    const viPh = extractPlaceholders(vi[k]);
    const enPh = extractPlaceholders(en[k]);
    if (viPh.join(',') !== enPh.join(',')) {
      errors.push(
        `[catalog] Placeholder mismatch for "${k}": vi={${viPh.join(',')}} vs en={${enPh.join(',')}}`,
      );
    }
  }
  return errors;
}

function cleanTemplateStaticText(raw) {
  return raw.replace(/\$\{[^}]*\}/g, ' ').replace(/\s+/g, ' ').trim();
}

export function scanSourceForViolations(relPath, rawSource, viKeysSet) {
  const errors = [];
  const cleaned = stripCommentsPreserveLines(rawSource);

  // 1) Check literal t('...') / t.value('...') / translate(..., '...') keys exist
  const keyCallRe = /(?:\bt(?:\.value)?\s*\(\s*|\btranslate\s*\(\s*[^,]+,\s*)['"]([a-zA-Z0-9_]+)['"]/g;
  for (const m of cleaned.matchAll(keyCallRe)) {
    const key = m[1];
    if (!viKeysSet.has(key)) {
      const line = lineNumberAt(cleaned, m.index);
      errors.push(`[missing-key] ${relPath}:${line} references unknown locale key "${key}"`);
    }
  }

  // 2) Flag ANY Vietnamese diacritics outside locales/vi.js
  const lines = cleaned.split('\n');
  for (let idx = 0; idx < lines.length; idx += 1) {
    if (hasVietnameseDiacritics(lines[idx])) {
      errors.push(`[hardcoded-vi] ${relPath}:${idx + 1} contains hardcoded Vietnamese text: ${lines[idx].trim().slice(0, 120)}`);
    }
  }

  // 3) Check hardcoded user-facing attributes: placeholder, title, aria-label
  const attrRe = /\b(placeholder|title|aria-label)\s*=\s*(?:"([^"]*)"|\{\s*['"]([^'"]*)['"]\s*\}|\{\s*`([^`]*)`\s*\})/g;
  for (const m of cleaned.matchAll(attrRe)) {
    const attrName = m[1];
    const val = m[2] ?? m[3] ?? cleanTemplateStaticText(m[4] ?? '');
    if (val && !isPreservedOrTechnicalText(val)) {
      const line = lineNumberAt(cleaned, m.index);
      errors.push(`[hardcoded-attr] ${relPath}:${line} ${attrName}=${JSON.stringify(val)} must use t.value(...)`);
    }
  }

  // 4) Check hardcoded pushToast('...') or pushToast(`...`)
  const toastRe = /\bpushToast\s*\(\s*(?:['"]([^'"]+)['"]|`([^`]+)`)/g;
  for (const m of cleaned.matchAll(toastRe)) {
    const raw = m[1] ?? cleanTemplateStaticText(m[2] ?? '');
    if (raw && !isPreservedOrTechnicalText(raw)) {
      const line = lineNumberAt(cleaned, m.index);
      errors.push(`[hardcoded-toast] ${relPath}:${line} pushToast(${JSON.stringify(raw)}) must use t.value(...)`);
    }
  }

  // 5) Check hardcoded new Error('...') / new ApiError('...')
  const errRe = /\bnew\s+(?:ApiError|Error)\s*\(\s*(?:['"]([^'"]+)['"]|`([^`]+)`)/g;
  for (const m of cleaned.matchAll(errRe)) {
    const raw = m[1] ?? cleanTemplateStaticText(m[2] ?? '');
    if (raw && !isPreservedOrTechnicalText(raw)) {
      const line = lineNumberAt(cleaned, m.index);
      errors.push(`[hardcoded-error] ${relPath}:${line} Error(${JSON.stringify(raw)}) must use localized error`);
    }
  }

  // 6) Check direct JSX text nodes (only for .jsx files)
  if (relPath.endsWith('.jsx')) {
    const jsxTextRe = />([^<>{}]+)</g;
    for (const m of cleaned.matchAll(jsxTextRe)) {
      const snippet = m[1].replace(/\s+/g, ' ').trim();
      if (!snippet) continue;
      // Ignore JS comparison artifacts like `a > b && c < d`
      if (/[=&|;()?:]/.test(snippet) || /^\s*(?:return|const|let|if|else)\b/.test(snippet)) {
        continue;
      }
      if (/[a-zA-Z]{2,}/.test(snippet) && !isPreservedOrTechnicalText(snippet)) {
        const line = lineNumberAt(cleaned, m.index);
        errors.push(`[hardcoded-jsx] ${relPath}:${line} untranslated JSX text: ${JSON.stringify(snippet)}`);
      }
    }
  }

  return errors;
}

export function runUnitAssertions() {
  const errors = [];
  const assert = (cond, msg) => {
    if (!cond) errors.push(`[unit] ${msg}`);
  };

  registerLocaleDict('vi', viDict);
  registerLocaleDict('en', enDict);

  assert(normalizeLocale('en-US') === 'en', 'normalizeLocale("en-US") must return "en"');
  assert(normalizeLocale('vi-VN') === 'vi', 'normalizeLocale("vi-VN") must return "vi"');

  const emptyStorage = { getItem: () => null };
  const savedEnStorage = { getItem: (k) => (k === 'swatch_locale' ? 'en' : null) };
  const savedViStorage = { getItem: (k) => (k === 'swatch_locale' ? 'vi' : null) };

  assert(
    detectInitialLocale(emptyStorage, { language: 'en-US', languages: ['en-US'] }) === 'en',
    'detectInitialLocale must choose "en" for en-US browser with empty storage',
  );
  assert(
    detectInitialLocale(emptyStorage, { language: 'fr-FR', languages: ['fr-FR'] }) === 'en',
    'detectInitialLocale must choose "en" for non-vi browser with empty storage',
  );
  assert(
    detectInitialLocale(emptyStorage, { language: 'vi-VN', languages: ['vi-VN'] }) === 'vi',
    'detectInitialLocale must choose "vi" for vi-VN browser with empty storage',
  );
  assert(
    detectInitialLocale(savedEnStorage, { language: 'vi-VN' }) === 'en',
    'detectInitialLocale must prioritize saved "en" over vi-VN browser',
  );
  assert(
    detectInitialLocale(savedViStorage, { language: 'en-US' }) === 'vi',
    'detectInitialLocale must prioritize saved "vi" over en-US browser',
  );

  const missingParamRendered = interpolateTemplate('Hello {name} at {path}', { name: 'Cam1' });
  assert(
    !missingParamRendered.includes('{') && !missingParamRendered.includes('}'),
    `interpolateTemplate must not leak raw placeholders: got "${missingParamRendered}"`,
  );

  assert(
    codeToLocaleKey('ERR_STORAGE_IN_USE') === 'errStorageInUse',
    'codeToLocaleKey("ERR_STORAGE_IN_USE") must be "errStorageInUse"',
  );
  assert(
    codeToLocaleKey('MUST_CHANGE_PASSWORD') === 'errMustChangePassword',
    'codeToLocaleKey("MUST_CHANGE_PASSWORD") must be "errMustChangePassword"',
  );
  assert(
    codeToLocaleKey('STORAGE_PERMISSION_REQUIRED') === 'errStoragePermissionRequired',
    'codeToLocaleKey("STORAGE_PERMISSION_REQUIRED") must be "errStoragePermissionRequired"',
  );

  if (enDict.errUnknown && viDict.errUnknown) {
    const enErr = localizeApiError({ code: 'ERR_UNKNOWN_FUTURE_CODE', status: 500 }, 'en');
    const viErr = localizeApiError({ code: 'ERR_UNKNOWN_FUTURE_CODE', status: 500 }, 'vi');
    assert(!hasVietnameseDiacritics(enErr), `English fallback error must not contain Vietnamese: "${enErr}"`);
    assert(viErr.length > 0 && enErr !== viErr, 'Fallback errors must differ between VI and EN');
  }

  return errors;
}

export function runSelfTest() {
  const failures = [];
  const catErrs = validateCatalogs({ hello: 'Xin chào {name}' }, { hello: 'Hello {wrong}', extra: 'Lỗi tiếng Việt' });
  if (catErrs.length < 3) {
    failures.push(`Expected >= 3 catalog mutation failures, got ${catErrs.length}`);
  }
  const srcErrs = scanSourceForViolations(
    'src/pages/FakePage.jsx',
    `
      export function FakePage() {
        pushToast('Saved successfully', 'info');
        return <input placeholder="Enter name here" aria-label="Close dialog" />;
      }
    `,
    new Set(['ok']),
  );
  if (srcErrs.length < 3) {
    failures.push(`Expected >= 3 source mutation failures, got ${srcErrs.length}`);
  }
  const viErrs = scanSourceForViolations(
    'src/pages/FakeViPage.jsx',
    `export const msg = 'Đã tạo tài khoản';`,
    new Set(['ok']),
  );
  if (viErrs.length < 1) {
    failures.push('Expected hardcoded Vietnamese mutation to fail');
  }
  if (failures.length > 0) {
    console.error('checkI18n self-test FAILED:\n' + failures.join('\n'));
    process.exit(1);
  }
  console.log('checkI18n self-test PASSED (mutations accurately caught).');
}

export function runCheckI18nCli() {
  if (process.argv.includes('--self-test')) {
    runSelfTest();
    return;
  }

  const startedAt = Date.now();
  const errors = [];
  errors.push(...validateCatalogs(viDict, enDict));
  errors.push(...runUnitAssertions());

  const viKeysSet = new Set(Object.keys(viDict));
  const files = listJsFiles(WEB_SRC_DIR).filter((f) => {
    const rel = path.relative(WEB_SRC_DIR, f).replace(/\\/g, '/');
    return !rel.startsWith('locales/') && rel !== 'utils/preservedTerms.js';
  });

  for (const file of files) {
    const rel = 'web/src/' + path.relative(WEB_SRC_DIR, file).replace(/\\/g, '/');
    const content = fs.readFileSync(file, 'utf8');
    errors.push(...scanSourceForViolations(rel, content, viKeysSet));
  }

  const elapsedMs = Date.now() - startedAt;
  if (errors.length > 0) {
    console.error(`i18n check FAILED (${errors.length} issue(s) in ${elapsedMs}ms):`);
    for (const err of errors) {
      console.error('  - ' + err);
    }
    process.exit(1);
  }

  console.log(
    `i18n check PASSED (${Object.keys(viDict).length} VI/EN keys, ${files.length} files scanned in ${elapsedMs}ms).`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  runCheckI18nCli();
}
