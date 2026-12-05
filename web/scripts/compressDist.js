import { readdirSync, readFileSync, statSync, unlinkSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { gzipSync } from 'node:zlib';

const distDir = resolve(process.cwd(), 'dist');

function compressDir(dir) {
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    const stat = statSync(full);
    if (stat.isDirectory()) {
      compressDir(full);
      continue;
    }
    if (name.endsWith('.gz') || name === '.keep') {
      continue;
    }
    const raw = readFileSync(full);
    const gz = gzipSync(raw, { level: 9 });
    writeFileSync(`${full}.gz`, gz);
    unlinkSync(full);
  }
}

compressDir(distDir);
writeFileSync(join(distDir, '.keep'), '');
