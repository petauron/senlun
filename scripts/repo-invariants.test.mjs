import assert from 'node:assert/strict';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { checkRepoInvariants, stripCfgTest } from './repo-invariants.mjs';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');

function makeFixture(mutate) {
  const dir = mkdtempSync(join(tmpdir(), 'senlun-invariants-'));
  const copyFile = (rel) => {
    const dest = join(dir, rel);
    mkdirSync(dirname(dest), { recursive: true });
    cpSync(join(REPO_ROOT, rel), dest);
  };
  const baseFiles = [
    'Cargo.toml',
    'Cargo.lock',
    'version.txt',
    'release-please-config.json',
    '.release-please-manifest.json',
    'web/package.json',
    'web/package-lock.json',
    'crates/senlun-agent/Cargo.toml',
    'crates/senlun-agent/version.txt',
    'crates/senlun-agent/dependencies.sha256',
    'crates/senlun-agent/package-native.sh',
    'crates/senlun-agent/src/main.rs',
    'crates/senlun-agent/src/region.rs',
    'crates/senlun-service/package-native.sh',
    'crates/senlun-service/src/main.rs',
    'crates/senlun-service/src/lib.rs',
    'crates/senlun-service/src/auth.rs',
    'crates/senlun-service/src/storage/metrics.rs',
    '.github/workflows/ci.yml',
    '.github/workflows/release.yml',
    'scripts/Dockerfile.native-builder',
    'scripts/build-linux-release.sh',
    'scripts/build-linux-service.sh',
    'scripts/verify-linux-service.sh',
    'scripts/generate-rust-licenses.sh',
    'scripts/rust-licenses.mjs',
  ];
  for (const rel of baseFiles) copyFile(rel);
  if (mutate) mutate(dir);
  return dir;
}

function withFixture(mutate, fn) {
  const dir = makeFixture(mutate);
  try {
    return fn(dir);
  }
  finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('real repository passes all invariants', () => {
  const result = checkRepoInvariants(REPO_ROOT);
  assert.deepEqual(result.errors, []);
  assert.equal(result.ok, true);
});

test('clean synthetic fixture passes all invariants', () => {
  withFixture(null, (dir) => {
    const result = checkRepoInvariants(dir);
    assert.deepEqual(result.errors, []);
    assert.equal(result.ok, true);
  });
});

test('rejects tracked web/dist, forbidden deploy/Dockerfile, and committed secrets', () => {
  withFixture((dir) => {
    mkdirSync(join(dir, 'web/dist'), { recursive: true });
    writeFileSync(join(dir, 'web/dist/index.html'), '<title>x</title>');
    mkdirSync(join(dir, 'deploy'), { recursive: true });
    writeFileSync(join(dir, 'deploy/install.sh'), '#!/bin/sh\n');
    writeFileSync(join(dir, 'Dockerfile'), 'FROM scratch\n');
    writeFileSync(join(dir, '.env'), 'SECRET=1\n');
    writeFileSync(join(dir, 'senlun.db'), 'sqlite');
    writeFileSync(join(dir, '.agent-credentials-tmp123'), '{"token":"secret"}\n');
    writeFileSync(join(dir, 'leaked.txt'), '-----BEGIN PRIVATE KEY-----\nabc\n');
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[no-web-dist]')));
    assert.ok(errors.some(e => e.includes('[forbidden-files]') && e.includes('deploy/')));
    assert.ok(errors.some(e => e.includes('[forbidden-files]') && e.includes('Dockerfile')));
    assert.ok(errors.some(e => e.includes('[no-secrets]') && e.includes('.env')));
    assert.ok(errors.some(e => e.includes('[no-secrets]') && e.includes('senlun.db')));
    assert.ok(errors.some(e => e.includes('[no-secrets]') && e.includes('.agent-credentials-tmp123')));
    assert.ok(errors.some(e => e.includes('[no-secrets]') && e.includes('leaked.txt')));
  });
});

test('strips only cfg(test) items without hiding subsequent production violations', () => {
  const sample = [
    '#[cfg(test)]',
    'mod external_tests;',
    '',
    '#[cfg(test)]',
    '#[allow(dead_code)]',
    'fn test_helper(buf: [u8; 4]) {',
    '    let _ = "} not a block close";',
    '    let _ = std::process::Command::new("sh");',
    '}',
    '',
    'pub fn production_fn() {',
    '    let _ = std::process::Command::new("id");',
    '}',
  ].join('\n');
  const stripped = stripCfgTest(sample);
  assert.ok(!stripped.includes('Command::new("sh")'));
  assert.ok(stripped.includes('Command::new("id")'));

  withFixture((dir) => {
    writeFileSync(
      join(dir, 'crates/senlun-service/src/after_cfg_test.rs'),
      sample,
    );
    writeFileSync(
      join(dir, 'crates/senlun-agent/src/after_cfg_test.rs'),
      '#[cfg(test)]\nmod helper;\nfn prod() { let _ = tokio::net::TcpListener::bind("0.0.0.0:1"); }\n',
    );
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[service-no-command-exec]') && e.includes('after_cfg_test.rs')));
    assert.ok(errors.some(e => e.includes('[agent-outbound-only]') && e.includes('after_cfg_test.rs')));
  });

  withFixture((dir) => {
    writeFileSync(
      join(dir, 'crates/senlun-service/src/test_only_cmd.rs'),
      '#[cfg(test)]\nmod tests {\n    fn ok() { let _ = "{"; let _ = std::process::Command::new("sh"); }\n}\npub fn clean() {}\n',
    );
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, true, errors.join('\n'));
  });
});

test('stripCfgTest preserves production code after cfg(test) struct fields and enum variants', () => {
  const structWithTrailing = [
    'struct State {',
    '    #[cfg(test)]',
    '    pub(crate) probe_map: std::collections::HashMap<String, Vec<u8>>,',
    '    active: bool,',
    '}',
    'fn prod_after_trailing() { let _ = std::process::Command::new("id"); }',
  ].join('\n');
  const structWithoutTrailing = [
    'struct StateNoComma {',
    '    active: bool,',
    '    #[cfg(test)]',
    '    debug_label: String',
    '}',
    'fn prod_after_no_comma() { let _ = std::process::Command::new("id"); }',
  ].join('\n');
  const enumVariants = [
    'enum Event {',
    '    Live,',
    '    #[cfg(test)]',
    '    UnitVariant,',
    '    #[cfg(test)]',
    '    TupleVariant(u32, String),',
    '    #[cfg(test)]',
    '    StructVariant { a: i32, b: String },',
    '    #[cfg(test)]',
    '    LastVariant',
    '}',
    'fn prod_after_enum() { let _ = std::process::Command::new("id"); }',
  ].join('\n');
  const unclosedFailOpen = [
    '#[cfg(test)]',
    'struct Unclosed {',
    'fn prod_after_unclosed() { let _ = std::process::Command::new("id"); }',
  ].join('\n');

  for (const snippet of [structWithTrailing, structWithoutTrailing, enumVariants, unclosedFailOpen]) {
    const stripped = stripCfgTest(snippet);
    assert.ok(stripped.includes('Command::new("id")'), snippet);
  }
  assert.ok(!stripCfgTest(structWithTrailing).includes('probe_map'));
  assert.ok(stripCfgTest(structWithTrailing).includes('active: bool'));
  assert.ok(!stripCfgTest(structWithoutTrailing).includes('debug_label'));
  assert.ok(stripCfgTest(structWithoutTrailing).includes('}'));
  const strippedEnum = stripCfgTest(enumVariants);
  assert.ok(!strippedEnum.includes('UnitVariant'));
  assert.ok(!strippedEnum.includes('TupleVariant'));
  assert.ok(!strippedEnum.includes('StructVariant'));
  assert.ok(!strippedEnum.includes('LastVariant'));
  assert.ok(strippedEnum.includes('Live,'));

  withFixture((dir) => {
    writeFileSync(join(dir, 'crates/senlun-service/src/struct_trailing.rs'), structWithTrailing);
    writeFileSync(join(dir, 'crates/senlun-service/src/struct_nocomma.rs'), structWithoutTrailing);
    writeFileSync(join(dir, 'crates/senlun-service/src/enum_variants.rs'), enumVariants);
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[service-no-command-exec]') && e.includes('struct_trailing.rs')));
    assert.ok(errors.some(e => e.includes('[service-no-command-exec]') && e.includes('struct_nocomma.rs')));
    assert.ok(errors.some(e => e.includes('[service-no-command-exec]') && e.includes('enum_variants.rs')));
  });
});

test('stripCfgTest stops at statement semicolons even after comparison operators', () => {
  const ltStmt = [
    'fn production(n: usize) {',
    '    #[cfg(test)]',
    '    let _small = n < 3;',
    '    let _ = std::process::Command::new("example");',
    '}',
  ].join('\n');
  const leStmt = [
    'fn production_le(a: usize, b: usize) {',
    '    #[cfg(test)]',
    '    let _le = a <= b;',
    '    let _ = std::process::Command::new("example");',
    '}',
  ].join('\n');
  const exprStmt = [
    'fn production_expr(n: usize, mut flag: bool) {',
    '    #[cfg(test)]',
    '    { flag = n < 3; }',
    '    #[cfg(test)]',
    '    flag = n < 3;',
    '    let _ = flag;',
    '    let _ = std::process::Command::new("example");',
    '}',
  ].join('\n');

  for (const snippet of [ltStmt, leStmt, exprStmt]) {
    const stripped = stripCfgTest(snippet);
    assert.ok(stripped.includes('Command::new("example")'), snippet);
  }
  assert.ok(!stripCfgTest(ltStmt).includes('let _small'));
  assert.ok(!stripCfgTest(leStmt).includes('let _le'));

  withFixture((dir) => {
    writeFileSync(join(dir, 'crates/senlun-service/src/let_lt.rs'), ltStmt);
    writeFileSync(join(dir, 'crates/senlun-service/src/let_le.rs'), leStmt);
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[service-no-command-exec]') && e.includes('let_lt.rs')));
    assert.ok(errors.some(e => e.includes('[service-no-command-exec]') && e.includes('let_le.rs')));
  });
});

test('rejects plaintext SENLUN_ENROLLMENT_TOKEN and unsupported migrate-and-serve in crates', () => {
  withFixture((dir) => {
    const p = join(dir, 'crates/senlun-service/src/main.rs');
    writeFileSync(p, `${readFileSync(p, 'utf8')}\n// migrate-and-serve\n`);
    const a = join(dir, 'crates/senlun-agent/src/main.rs');
    writeFileSync(a, `${readFileSync(a, 'utf8')}\n// SENLUN_ENROLLMENT_TOKEN\n`);
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[forbidden-patterns]') && e.includes('migrate-and-serve')));
    assert.ok(errors.some(e => e.includes('[no-plaintext-token-env]')));
  });
});

test('enforces SAFETY comment on unsafe and forbids inbound listeners or arbitrary shell exec', () => {
  withFixture((dir) => {
    writeFileSync(
      join(dir, 'crates/senlun-agent/src/bad.rs'),
      'use tokio::net::TcpListener;\nfn start() { let _ = TcpListener::bind("0.0.0.0:9999"); unsafe { let _ = 1; } }\nfn exec() { let _ = std::process::Command::new("sh").arg("-c").arg("id"); }\n',
    );
    writeFileSync(
      join(dir, 'crates/senlun-service/src/shell.rs'),
      'fn run() { let _ = std::process::Command::new("/bin/sh"); }\n',
    );
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[unsafe-safety-comment]')));
    assert.ok(errors.some(e => e.includes('[agent-outbound-only]')));
    assert.ok(errors.some(e => e.includes('[agent-no-arbitrary-exec]')));
    assert.ok(errors.some(e => e.includes('[service-no-command-exec]')));
  });

  withFixture((dir) => {
    writeFileSync(
      join(dir, 'crates/senlun-agent/src/ok_unsafe.rs'),
      'fn ok() {\n    // SAFETY: invariant documented.\n    unsafe { let _ = 1; }\n}\n',
    );
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, true, errors.join('\n'));
  });
});

test('enforces Agent 0440/0600 credential checks and GeoJS opt-out/manual-region invariants', () => {
  withFixture((dir) => {
    const mainPath = join(dir, 'crates/senlun-agent/src/main.rs');
    writeFileSync(mainPath, readFileSync(mainPath, 'utf8').replace('0o037 != 0', '0o000 != 0'));
    const regionPath = join(dir, 'crates/senlun-agent/src/region.rs');
    writeFileSync(regionPath, readFileSync(regionPath, 'utf8').replace('"disabled" => Ok(Self::Disabled)', '"off" => Ok(Self::Disabled)'));
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[agent-credentials]')));
    assert.ok(errors.some(e => e.includes('[agent-geojs-privacy]')));
  });
});

test('enforces workflow supply-chain rules (no artifacts, no PAT, pinned SHA, license generation order)', () => {
  withFixture((dir) => {
    const relPath = join(dir, '.github/workflows/release.yml');
    const rel = readFileSync(relPath, 'utf8')
      .replace('googleapis/release-please-action@45996ed1f6d02564a971a2fa1b5860e934307cf7', 'googleapis/release-please-action@v5')
      + '\n# actions/upload-artifact@v4\n# GITHUB_PAT\n  tags:\n    - v*\n';
    writeFileSync(relPath, rel);
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[workflow-no-artifacts]')));
    assert.ok(errors.some(e => e.includes('[workflow-no-pat]')));
    assert.ok(errors.some(e => e.includes('[workflow-release-please-pin]')));
    assert.ok(errors.some(e => e.includes('[workflow-release]') && e.includes('tag-triggered')));
  });
});

test('rejects version mismatches and dead Markdown links', () => {
  withFixture((dir) => {
    writeFileSync(join(dir, 'version.txt'), '2.0.0\n');
    writeFileSync(join(dir, 'README.md'), 'See [missing](docs/DOES_NOT_EXIST.md).\n');
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[version-consistency]')));
    assert.ok(errors.some(e => e.includes('[markdown-links]') && e.includes('DOES_NOT_EXIST.md')));
  });
});

test('rejects broken package-native.sh syntax or missing license members', () => {
  withFixture((dir) => {
    writeFileSync(join(dir, 'crates/senlun-service/package-native.sh'), '#!/bin/sh\nif [ "unclosed"\n');
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[native-packaging]') && e.includes('sh -n failed')));
  });
});

test('enforces executable bit on shebang scripts, forbids C0 control regexes, and requires non-test clippy', () => {
  withFixture((dir) => {
    writeFileSync(join(dir, 'scripts/tool.mjs'), '#!/usr/bin/env node\nexport const re = /[\\x00-\\x1f]/;\n', { mode: 0o644 });
    const ciPath = join(dir, '.github/workflows/ci.yml');
    writeFileSync(
      ciPath,
      readFileSync(ciPath, 'utf8').replace('cargo clippy --locked $RUST_PACKAGES -- -D warnings\n', ''),
    );
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, false);
    assert.ok(errors.some(e => e.includes('[shebang-exec-mode]') && e.includes('scripts/tool.mjs')));
    assert.ok(errors.some(e => e.includes('[no-control-regex-in-scripts]') && e.includes('scripts/tool.mjs')));
    assert.ok(errors.some(e => e.includes('[workflow-ci]') && e.includes('non-test and --all-targets cargo clippy')));
  });

  withFixture((dir) => {
    writeFileSync(join(dir, 'scripts/tool.mjs'), '#!/usr/bin/env node\nexport const re = /\\p{Cc}/u;\n', { mode: 0o755 });
  }, (dir) => {
    const { ok, errors } = checkRepoInvariants(dir);
    assert.equal(ok, true, errors.join('\n'));
  });
});
