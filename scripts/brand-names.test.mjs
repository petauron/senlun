import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';

const root = new URL('../', import.meta.url);
const read = path => readFileSync(new URL(path, root), 'utf8');

function sourceFiles(path) {
  return readdirSync(new URL(path, root), { withFileTypes: true }).flatMap(entry => {
    const child = `${path}/${entry.name}`;
    return entry.isDirectory() ? sourceFiles(child) : /\.(vue|ts|rs)$/.test(entry.name) ? [child] : [];
  });
}

test('Web sources do not reintroduce old product symbols or browser namespaces', () => {
  for (const path of sourceFiles('web/src')) {
    assert.doesNotMatch(read(path), /PulseApi|pulse:|https:\/\/pulse\.example/, path);
  }
});

test('runtime source uses only the Senlun environment namespace', () => {
  for (const path of sourceFiles('crates')) {
    assert.doesNotMatch(read(path), /\bPULSE_[A-Z0-9_]+\b/, path);
  }
});
