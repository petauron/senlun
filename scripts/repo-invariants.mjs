#!/usr/bin/env node
// Deterministic, dependency-free repository invariants checker.
// Mechanically enforces security, low-memory, privacy, supply-chain, packaging,
// version consistency, and documentation integrity rules across Senlun.
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const DEFAULT_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const SHA40_RE = /^[a-f0-9]{40}$/;

function listFiles(root) {
  if (existsSync(join(root, '.git'))) {
    try {
      const out = execFileSync('git', ['-C', root, 'ls-files', '-z'], {
        encoding: 'utf8',
        maxBuffer: 32 * 1024 * 1024,
      });
      return out.split('\0').filter(Boolean).sort();
    }
    catch {
      // Fall back to filesystem walk when git metadata is incomplete.
    }
  }
  const files = [];
  const skip = new Set(['.git', 'node_modules', 'target']);
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (skip.has(entry.name)) continue;
      const full = join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.isFile()) files.push(relative(root, full).replaceAll('\\', '/'));
    }
  };
  walk(root);
  return files.sort();
}

function listFileModes(root) {
  const modes = new Map();
  if (!existsSync(join(root, '.git'))) return modes;
  try {
    const out = execFileSync('git', ['-C', root, 'ls-files', '-s', '-z'], {
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
    });
    for (const entry of out.split('\0').filter(Boolean)) {
      const tab = entry.indexOf('\t');
      if (tab === -1) continue;
      const mode = entry.slice(0, entry.indexOf(' '));
      const rel = entry.slice(tab + 1);
      modes.set(rel, mode);
    }
  }
  catch {
    // Fall back to filesystem stat when git index is unavailable.
  }
  return modes;
}

function readText(root, rel) {
  const full = join(root, rel);
  return existsSync(full) ? readFileSync(full, 'utf8') : null;
}

function skipRustTriviaOrLiteral(source, i) {
  const len = source.length;
  const ch = source[i];
  const prevIsIdent = i > 0 && /[A-Za-z0-9_]/.test(source[i - 1]);
  // Line comment
  if (ch === '/' && source[i + 1] === '/') {
    let j = i + 2;
    while (j < len && source[j] !== '\n') j += 1;
    return j;
  }
  // Nested block comment
  if (ch === '/' && source[i + 1] === '*') {
    let j = i + 2;
    let depth = 1;
    while (j < len && depth > 0) {
      if (source[j] === '/' && source[j + 1] === '*') {
        depth += 1;
        j += 2;
      }
      else if (source[j] === '*' && source[j + 1] === '/') {
        depth -= 1;
        j += 2;
      }
      else {
        j += 1;
      }
    }
    return j;
  }
  // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
  if (!prevIsIdent && (ch === 'r' || ((ch === 'b' || ch === 'c') && source[i + 1] === 'r'))) {
    let j = ch === 'r' ? i + 1 : i + 2;
    let hashes = 0;
    while (j < len && source[j] === '#') {
      hashes += 1;
      j += 1;
    }
    if (source[j] === '"') {
      j += 1;
      const close = `"${'#'.repeat(hashes)}`;
      const end = source.indexOf(close, j);
      return end === -1 ? len : end + close.length;
    }
  }
  // Normal, byte, or C string literal
  if (ch === '"' || (!prevIsIdent && (ch === 'b' || ch === 'c') && source[i + 1] === '"')) {
    let j = ch === '"' ? i + 1 : i + 2;
    while (j < len) {
      if (source[j] === '\\') {
        j += 2;
      }
      else if (source[j] === '"') {
        return j + 1;
      }
      else {
        j += 1;
      }
    }
    return len;
  }
  // Char or byte char literal (without consuming lifetimes like 'a or 'static)
  if (ch === '\'' || (!prevIsIdent && ch === 'b' && source[i + 1] === '\'')) {
    const start = ch === '\'' ? i : i + 1;
    if (source[start + 1] === '\\') {
      let j = start + 2;
      while (j < len && source[j] !== '\'' && source[j] !== '\n') j += 1;
      if (source[j] === '\'') return j + 1;
    }
    else if (start + 2 < len && source[start + 1] !== '\'' && source[start + 1] !== '\n' && source[start + 2] === '\'') {
      return start + 3;
    }
  }
  return i;
}

export function stripCfgTest(source) {
  const len = source.length;
  let out = '';
  let i = 0;

  const skipWsAndComments = (pos) => {
    let p = pos;
    while (p < len) {
      if (/\s/.test(source[p])) {
        p += 1;
        continue;
      }
      if (source[p] === '/' && (source[p + 1] === '/' || source[p + 1] === '*')) {
        p = skipRustTriviaOrLiteral(source, p);
        continue;
      }
      break;
    }
    return p;
  };

  const skipBracketGroup = (pos) => {
    let p = pos + 1;
    let depth = 1;
    while (p < len && depth > 0) {
      const next = skipRustTriviaOrLiteral(source, p);
      if (next !== p) {
        p = next;
        continue;
      }
      if (source[p] === '[') depth += 1;
      else if (source[p] === ']') depth -= 1;
      p += 1;
    }
    return p;
  };

  const skipParenGroup = (pos) => {
    let p = pos + 1;
    let depth = 1;
    while (p < len && depth > 0) {
      const next = skipRustTriviaOrLiteral(source, p);
      if (next !== p) {
        p = next;
        continue;
      }
      if (source[p] === '(') depth += 1;
      else if (source[p] === ')') depth -= 1;
      p += 1;
    }
    return depth === 0 ? p : -1;
  };

  const readIdent = (pos) => {
    if (pos >= len || !/[A-Za-z_]/.test(source[pos])) return null;
    let end = pos + 1;
    while (end < len && /[A-Za-z0-9_]/.test(source[end])) end += 1;
    return { word: source.slice(pos, end), end };
  };

  const peekItemKind = (start) => {
    let p = start;
    const first = readIdent(p);
    if (first?.word === 'pub') {
      p = skipWsAndComments(first.end);
      if (source[p] === '(') {
        p = skipParenGroup(p);
        if (p === -1) return 'unknown';
        p = skipWsAndComments(p);
      }
    }
    for (let step = 0; step < 5; step += 1) {
      const tok = readIdent(p);
      if (!tok) return 'member';
      if (tok.word === 'default' || tok.word === 'async' || tok.word === 'unsafe') {
        p = skipWsAndComments(tok.end);
        continue;
      }
      if (tok.word === 'const') {
        const afterConst = skipWsAndComments(tok.end);
        const nextTok = readIdent(afterConst);
        if (nextTok && (nextTok.word === 'fn' || nextTok.word === 'unsafe')) {
          p = afterConst;
          continue;
        }
        return 'semicolon';
      }
      if (tok.word === 'extern') {
        p = skipWsAndComments(tok.end);
        if (source[p] === '"') {
          p = skipWsAndComments(skipRustTriviaOrLiteral(source, p));
        }
        if (source[p] === '{') return 'item';
        continue;
      }
      if (tok.word === 'use' || tok.word === 'type' || tok.word === 'static') {
        return 'semicolon';
      }
      if (
        tok.word === 'fn'
        || tok.word === 'mod'
        || tok.word === 'impl'
        || tok.word === 'trait'
        || tok.word === 'struct'
        || tok.word === 'enum'
        || tok.word === 'union'
        || tok.word === 'macro_rules'
      ) {
        return 'item';
      }
      return 'member';
    }
    return 'member';
  };

  const findCfgItemEnd = (start) => {
    const kind = peekItemKind(start);
    if (kind === 'unknown') return -1;
    let p = start;
    let braceDepth = 0;
    let parenDepth = 0;
    let bracketDepth = 0;
    let angleDepth = 0;
    let enteredBlock = false;
    while (p < len) {
      const litNext = skipRustTriviaOrLiteral(source, p);
      if (litNext !== p) {
        p = litNext;
        continue;
      }
      const c = source[p];
      if (c === '(') {
        parenDepth += 1;
      }
      else if (c === ')') {
        if (parenDepth === 0) return kind === 'member' && braceDepth === 0 && bracketDepth === 0 ? p : -1;
        parenDepth -= 1;
      }
      else if (c === '[') {
        bracketDepth += 1;
      }
      else if (c === ']') {
        if (bracketDepth === 0) return kind === 'member' && braceDepth === 0 && parenDepth === 0 ? p : -1;
        bracketDepth -= 1;
      }
      else if (c === '{') {
        braceDepth += 1;
        enteredBlock = true;
      }
      else if (c === '}') {
        if (braceDepth === 0) {
          return kind === 'member' && parenDepth === 0 && bracketDepth === 0 ? p : -1;
        }
        braceDepth -= 1;
        p += 1;
        if (enteredBlock && braceDepth === 0 && parenDepth === 0 && bracketDepth === 0) {
          if (kind === 'item') return p;
          if (kind === 'member') {
            const after = skipWsAndComments(p);
            return source[after] === ',' ? after + 1 : p;
          }
        }
        continue;
      }
      else if (kind === 'member' && braceDepth === 0 && parenDepth === 0 && bracketDepth === 0) {
        if (c === '<') {
          angleDepth += 1;
        }
        else if (c === '>' && angleDepth > 0 && source[p - 1] !== '-' && source[p - 1] !== '=') {
          angleDepth -= 1;
        }
        else if (c === ',' && angleDepth === 0) {
          return p + 1;
        }
        else if (c === ';' && angleDepth === 0) {
          return p + 1;
        }
      }
      else if (c === ';' && braceDepth === 0 && parenDepth === 0 && bracketDepth === 0) {
        return p + 1;
      }
      p += 1;
    }
    return -1;
  };

  while (i < len) {
    const next = skipRustTriviaOrLiteral(source, i);
    if (next !== i) {
      out += source.slice(i, next);
      i = next;
      continue;
    }
    if (source[i] === '#' && source[i + 1] === '[') {
      const attrEnd = skipBracketGroup(i + 1);
      const attrBody = source.slice(i + 2, attrEnd - 1).replace(/\s+/g, '');
      if (attrBody === 'cfg(test)') {
        let p = skipWsAndComments(attrEnd);
        while (p < len && source[p] === '#' && source[p + 1] === '[') {
          p = skipBracketGroup(p + 1);
          p = skipWsAndComments(p);
        }
        const itemEnd = findCfgItemEnd(p);
        if (itemEnd === -1) {
          // Fail open when an attribute boundary cannot be determined reliably.
          out += source.slice(i, attrEnd);
          i = attrEnd;
          continue;
        }
        out += source.slice(i, itemEnd).replace(/[^\n]/g, ' ');
        i = itemEnd;
        continue;
      }
    }
    out += source[i];
    i += 1;
  }
  return out;
}

function stripRustLineComment(line) {
  const idx = line.indexOf('//');
  return idx === -1 ? line : line.slice(0, idx);
}

function parseRootArg(argv) {
  let root = DEFAULT_ROOT;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--root') {
      if (!argv[i + 1]) throw new Error('Missing value for --root');
      root = resolve(argv[++i]);
    }
    else {
      throw new Error(`Unknown argument: ${argv[i]}`);
    }
  }
  return root;
}

export function checkRepoInvariants(root = DEFAULT_ROOT) {
  const errors = [];
  const fail = (rule, detail) => errors.push(`[${rule}] ${detail}`);
  const files = listFiles(root);
  const fileModes = listFileModes(root);
  const fileSet = new Set(files);

  // 1. Forbidden tracked files, secrets, and generated state.
  const forbiddenExact = new Set([
    'Dockerfile',
    'Dockerfile.release',
    '.dockerignore',
    'docs/STANDALONE.md',
    'RUST_THIRD_PARTY_LICENSES.html',
    'RUST_STDLIB_LICENSES.html',
  ]);
  const secretPathPatterns = [
    /^(?:.*\/)?\.env(?:\..+)?$/,
    /\.db(?:-(?:wal|shm))?$/,
    /(?:^|\/)agent-credentials(?:\.[^/]+)?\.json$/,
    /(?:^|\/)\.agent-credentials-[^/]+$/,
    /(?:^|\/)(?:agent-)?enrollment-token(?:\.[^/]+)?$/,
    /\.(?:pem|key|p12|pfx)$/,
    /(?:^|\/)id_(?:rsa|ed25519|ecdsa)$/,
  ];
  for (const rel of files) {
    if (rel.startsWith('web/dist/')) fail('no-web-dist', `Generated web/dist file must not be tracked: ${rel}`);
    if (rel.startsWith('deploy/')) fail('forbidden-files', `Forbidden deploy/ path tracked: ${rel}`);
    if (forbiddenExact.has(rel)) fail('forbidden-files', `Forbidden generated or packaging file tracked: ${rel}`);
    if (secretPathPatterns.some(re => re.test(rel))) {
      fail('no-secrets', `Runtime state or secret file must not be tracked: ${rel}`);
    }
  }

  // Scan text files for embedded private keys and forbidden patterns.
  const privateKeyRe = /-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----/;
  for (const rel of files) {
    if (!/\.(?:rs|mjs|js|ts|vue|sh|yml|yaml|toml|json|md|txt)$/.test(rel)) continue;
    const text = readText(root, rel);
    if (text === null) continue;
    if (rel !== 'scripts/repo-invariants.mjs' && rel !== 'scripts/repo-invariants.test.mjs' && privateKeyRe.test(text)) {
      fail('no-secrets', `Private key material detected in ${rel}`);
    }
    if (rel.startsWith('crates/')) {
      if (/\bmigrate-and-serve\b/.test(text)) {
        fail('forbidden-patterns', `Unsupported migrate-and-serve alias found in ${rel}`);
      }
      if (/\bSENLUN_ENROLLMENT_TOKEN\b(?!_FILE)/.test(text)) {
        fail('no-plaintext-token-env', `Plaintext SENLUN_ENROLLMENT_TOKEN env var is forbidden (${rel}); use SENLUN_ENROLLMENT_TOKEN_FILE`);
      }
    }
    if ((rel.startsWith('.github/') || rel.startsWith('scripts/'))
      && rel !== 'scripts/release-source.test.mjs'
      && rel !== 'scripts/repo-invariants.mjs'
      && rel !== 'scripts/repo-invariants.test.mjs'
      && text.includes('ghcr.io/petauron/senlun')) {
      fail('forbidden-patterns', `Forbidden container registry reference found in ${rel}`);
    }
  }

  // 2. Rust memory safety, outbound-only Agent, and no remote shell/command execution.
  const cargoToml = readText(root, 'Cargo.toml');
  if (!cargoToml) {
    fail('rust-safety', 'Missing root Cargo.toml');
  }
  else {
    if (!/unsafe_code\s*=\s*"forbid"/.test(cargoToml)) {
      fail('rust-safety', 'Cargo.toml must enforce [workspace.lints.rust] unsafe_code = "forbid"');
    }
    if (!/^rust-version\s*=\s*"\d+\.\d+/m.test(cargoToml)) {
      fail('rust-safety', 'Cargo.toml must pin workspace rust-version (MSRV)');
    }
  }

  for (const rel of files.filter(f => f.startsWith('crates/') && f.endsWith('.rs'))) {
    const text = readText(root, rel);
    if (text === null) continue;
    const lines = text.split('\n');
    for (let i = 0; i < lines.length; i += 1) {
      const code = stripRustLineComment(lines[i]);
      if (/\bunsafe\s*(?:\{|fn\b|impl\b|trait\b)/.test(code)) {
        const windowText = lines.slice(Math.max(0, i - 3), i + 1).join('\n');
        if (!windowText.includes('// SAFETY:')) {
          fail('unsafe-safety-comment', `${rel}:${i + 1} uses unsafe without an adjacent // SAFETY: invariant comment`);
        }
      }
    }

    const prod = stripCfgTest(text);
    if (rel.startsWith('crates/senlun-agent/src/')) {
      if (/\b(?:TcpListener::bind|axum::serve|hyper::server)\b/.test(prod)) {
        fail('agent-outbound-only', `${rel} contains forbidden inbound network listener in non-test code`);
      }
      const allowedCommandFiles = new Set([
        'crates/senlun-agent/src/system_command.rs',
        'crates/senlun-agent/src/return_routes.rs',
      ]);
      if (/\bCommand::new\s*\(/.test(prod) && !allowedCommandFiles.has(rel)) {
        fail('agent-no-arbitrary-exec', `${rel} invokes Command::new outside reviewed fixed-command modules`);
      }
      if (/\bCommand::new\s*\(\s*"(?:\/(?:usr\/)?bin\/)?(?:sh|bash|zsh|dash|ash)"\s*\)/.test(prod)
        || (rel !== 'crates/senlun-agent/src/system_command.rs' && /\.args?\s*\([^)]*"-c"/.test(prod))) {
        fail('agent-no-arbitrary-exec', `${rel} invokes an arbitrary shell (-c) in non-test code`);
      }
    }
    if (rel.startsWith('crates/senlun-service/src/')) {
      if (/\b(?:std::process::Command|tokio::process::Command|Command::new\s*\()/.test(prod)) {
        fail('service-no-command-exec', `${rel} invokes process::Command in Service non-test code`);
      }
    }
  }

  // 3. Agent credential permission & GeoJS privacy invariants.
  const agentMain = readText(root, 'crates/senlun-agent/src/main.rs');
  if (!agentMain) {
    fail('agent-credentials', 'Missing crates/senlun-agent/src/main.rs');
  }
  else {
    const prodAgentMain = stripCfgTest(agentMain);
    if (!/fn ensure_secret_file_is_private[\s\S]{0,400}0o037\s*!=\s*0/.test(prodAgentMain)) {
      fail('agent-credentials', 'crates/senlun-agent/src/main.rs must enforce 0o037 mask in ensure_secret_file_is_private (allowing 0440 LoadCredential while rejecting group-write/others)');
    }
    if (!/fn ensure_credentials_are_private[\s\S]{0,400}0o077\s*!=\s*0/.test(prodAgentMain)) {
      fail('agent-credentials', 'crates/senlun-agent/src/main.rs must enforce 0o077 mask (0600) in ensure_credentials_are_private');
    }
    if (!/fn ensure_private_directory[\s\S]{0,400}0o077\s*!=\s*0/.test(prodAgentMain)) {
      fail('agent-credentials', 'crates/senlun-agent/src/main.rs must enforce 0o077 mask (0700) in ensure_private_directory');
    }
  }

  const agentRegion = readText(root, 'crates/senlun-agent/src/region.rs');
  if (!agentRegion) {
    fail('agent-geojs-privacy', 'Missing crates/senlun-agent/src/region.rs');
  }
  else {
    const prodRegion = stripCfgTest(agentRegion);
    if (!/""\s*\|\s*"geojs"\s*=>\s*Ok\(Self::Geojs\)/.test(prodRegion)
      || !/"disabled"\s*=>\s*Ok\(Self::Disabled\)/.test(prodRegion)
      || !/\.filter\(\|_\| manual_region\.is_empty\(\)\)/.test(prodRegion)
      || !/\.no_proxy\(\)/.test(prodRegion)) {
      fail('agent-geojs-privacy', 'crates/senlun-agent/src/region.rs must preserve GeoJS default, explicit disabled opt-out, manual-region priority, and .no_proxy()');
    }
  }

  // 4. Service bounded memory & auth CSRF/Origin invariants.
  const serviceMain = readText(root, 'crates/senlun-service/src/main.rs');
  if (!serviceMain || !/worker_threads\s*=\s*\d+/.test(serviceMain)) {
    fail('service-bounds', 'crates/senlun-service/src/main.rs must specify an explicit bounded tokio worker_threads count');
  }
  const metricsRs = readText(root, 'crates/senlun-service/src/storage/metrics.rs');
  if (!metricsRs
    || !metricsRs.includes('cache_size=')
    || !metricsRs.includes('journal_size_limit=')
    || !metricsRs.includes('max_page_count')) {
    fail('service-bounds', 'crates/senlun-service/src/storage/metrics.rs must enforce SQLite cache_size, journal_size_limit, and max_page_count');
  }
  const serviceLib = readText(root, 'crates/senlun-service/src/lib.rs');
  if (!serviceLib
    || !serviceLib.includes('DefaultBodyLimit::max')
    || !serviceLib.includes('MAX_CONCURRENT_REQUESTS')) {
    fail('service-bounds', 'crates/senlun-service/src/lib.rs must enforce DefaultBodyLimit::max and MAX_CONCURRENT_REQUESTS');
  }
  const serviceAuth = readText(root, 'crates/senlun-service/src/auth.rs');
  if (!serviceAuth
    || !serviceAuth.includes('fn verify_origin')
    || !/x-csrf-token/i.test(serviceAuth)
    || !serviceAuth.includes('DefaultBodyLimit::max')) {
    fail('service-auth', 'crates/senlun-service/src/auth.rs must enforce Origin validation, CSRF token verification, and DefaultBodyLimit::max');
  }

  // 5. GitHub workflows & supply-chain invariants.
  const workflowFiles = files.filter(f => f.startsWith('.github/workflows/') && /\.ya?ml$/.test(f));
  for (const wf of workflowFiles) {
    const text = readText(root, wf);
    if (text === null) continue;
    if (/actions\/(?:upload|download)-artifact@/.test(text)) {
      fail('workflow-no-artifacts', `${wf} must not use actions/upload-artifact or actions/download-artifact`);
    }
    if (/\b(?:GITHUB_PAT|GH_PAT|PERSONAL_ACCESS_TOKEN)\b/.test(text)) {
      fail('workflow-no-pat', `${wf} must not reference personal access tokens`);
    }
    for (const match of text.matchAll(/googleapis\/release-please-action@([^\s#]+)/g)) {
      if (!SHA40_RE.test(match[1])) {
        fail('workflow-release-please-pin', `${wf} must pin release-please-action to a 40-char commit SHA (got ${match[1]})`);
      }
    }
  }

  const ciYml = readText(root, '.github/workflows/ci.yml');
  if (!ciYml) {
    fail('workflow-ci', 'Missing .github/workflows/ci.yml');
  }
  else {
    if (!/^\s{2}rust:\s*$/m.test(ciYml)) fail('workflow-ci', 'ci.yml must retain the required `rust` aggregate gate job');
    if (!ciYml.includes('DOCKER_BUILD_RECORD_UPLOAD: "false"')) fail('workflow-ci', 'ci.yml must set DOCKER_BUILD_RECORD_UPLOAD: "false"');
    if (!ciYml.includes('node scripts/repo-invariants.mjs')) fail('workflow-ci', 'ci.yml must execute `node scripts/repo-invariants.mjs`');
    if (!ciYml.includes('scripts/repo-invariants.test.mjs')) fail('workflow-ci', 'ci.yml must execute `scripts/repo-invariants.test.mjs`');
    if (!ciYml.includes('cargo clippy --locked $RUST_PACKAGES -- -D warnings')
      || !ciYml.includes('cargo clippy --locked $RUST_PACKAGES --all-targets -- -D warnings')) {
      fail('workflow-ci', 'ci.yml must run both non-test and --all-targets cargo clippy with -D warnings');
    }
    const genIdx = ciYml.indexOf('sh scripts/generate-rust-licenses.sh');
    const pkgIdx = ciYml.indexOf('sh crates/senlun-service/package-native.sh');
    if (genIdx === -1 || pkgIdx === -1 || genIdx > pkgIdx) {
      fail('workflow-ci', 'ci.yml native-release must run scripts/generate-rust-licenses.sh before package-native.sh');
    }
  }

  const releaseYml = readText(root, '.github/workflows/release.yml');
  if (!releaseYml) {
    fail('workflow-release', 'Missing .github/workflows/release.yml');
  }
  else {
    if (/^\s+tags:/m.test(releaseYml)) fail('workflow-release', 'release.yml must not add a tag-triggered release path');
    if (!releaseYml.includes('DOCKER_BUILD_RECORD_UPLOAD: "false"')) fail('workflow-release', 'release.yml must set DOCKER_BUILD_RECORD_UPLOAD: "false"');
    if (!releaseYml.includes('actions/attest@')) fail('workflow-release', 'release.yml must retain SLSA actions/attest provenance');
    if (/Dockerfile\.release|docker\/build-push-action/.test(releaseYml)) fail('workflow-release', 'release.yml must not build or push Docker images');
    const genIdx = releaseYml.indexOf('sh scripts/generate-rust-licenses.sh');
    const pkgIdx = releaseYml.indexOf('sh crates/senlun-service/package-native.sh');
    if (genIdx === -1 || pkgIdx === -1 || genIdx > pkgIdx) {
      fail('workflow-release', 'release.yml binaries must run scripts/generate-rust-licenses.sh before package-native.sh');
    }
  }

  const rpConfigRaw = readText(root, 'release-please-config.json');
  if (rpConfigRaw) {
    try {
      const rpConfig = JSON.parse(rpConfigRaw);
      if ('bootstrap-sha' in rpConfig) {
        fail('forbidden-patterns', 'release-please-config.json must not include bootstrap-sha');
      }
    }
    catch (err) {
      fail('version-consistency', `Invalid release-please-config.json: ${err.message}`);
    }
  }

  // 6. Cross-file version consistency (Service aligned across 6 coords; Agent independent across 4 coords).
  try {
    const serviceVersion = readText(root, 'version.txt')?.trim();
    const agentVersion = readText(root, 'crates/senlun-agent/version.txt')?.trim();
    const manifest = JSON.parse(readText(root, '.release-please-manifest.json') ?? '{}');
    const webPkg = JSON.parse(readText(root, 'web/package.json') ?? '{}');
    const webLock = JSON.parse(readText(root, 'web/package-lock.json') ?? '{}');
    const agentCargo = readText(root, 'crates/senlun-agent/Cargo.toml') ?? '';
    const cargoLock = readText(root, 'Cargo.lock') ?? '';

    if (!serviceVersion || !SEMVER_RE.test(serviceVersion)) fail('version-consistency', `Invalid version.txt: ${serviceVersion}`);
    if (!agentVersion || !SEMVER_RE.test(agentVersion)) fail('version-consistency', `Invalid crates/senlun-agent/version.txt: ${agentVersion}`);
    if (manifest['.'] !== serviceVersion) fail('version-consistency', `.release-please-manifest.json["."] (${manifest['.']}) != version.txt (${serviceVersion})`);
    if (manifest.crates !== agentVersion) fail('version-consistency', `.release-please-manifest.json.crates (${manifest.crates}) != crates/senlun-agent/version.txt (${agentVersion})`);

    const wsVersion = cargoToml?.match(/\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m)?.[1];
    if (wsVersion !== serviceVersion) fail('version-consistency', `Cargo.toml workspace.package.version (${wsVersion}) != ${serviceVersion}`);

    const agentCargoVersion = agentCargo.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
    if (agentCargoVersion !== agentVersion) fail('version-consistency', `crates/senlun-agent/Cargo.toml version (${agentCargoVersion}) != ${agentVersion}`);
    if (/^version\.workspace\s*=\s*true/m.test(agentCargo)) {
      fail('version-consistency', 'crates/senlun-agent/Cargo.toml must keep an independent literal version');
    }

    if (webPkg.version !== serviceVersion) fail('version-consistency', `web/package.json version (${webPkg.version}) != ${serviceVersion}`);
    if (webLock.version !== serviceVersion) fail('version-consistency', `web/package-lock.json version (${webLock.version}) != ${serviceVersion}`);
    if (webLock.packages?.['']?.version !== serviceVersion) {
      fail('version-consistency', `web/package-lock.json packages[""].version (${webLock.packages?.['']?.version}) != ${serviceVersion}`);
    }

    const lockVersion = (pkgName) => cargoLock.match(new RegExp(`name = "${pkgName}"\\r?\\nversion = "([^"]+)"`))?.[1];
    for (const pkg of ['senlun-service', 'senlun-protocol']) {
      if (lockVersion(pkg) !== serviceVersion) fail('version-consistency', `Cargo.lock ${pkg} (${lockVersion(pkg)}) != ${serviceVersion}`);
    }
    if (lockVersion('senlun-agent') !== agentVersion) {
      fail('version-consistency', `Cargo.lock senlun-agent (${lockVersion('senlun-agent')}) != ${agentVersion}`);
    }
  }
  catch (err) {
    fail('version-consistency', `Failed to verify version coordinates: ${err.message}`);
  }

  // 7. Native packaging scripts POSIX syntax & required license/manifest assertions.
  const requiredScripts = [
    {
      path: 'crates/senlun-service/package-native.sh',
      tokens: ['manifest.json', 'senlun-service', 'LICENSE', 'NOTICE', 'RUST_THIRD_PARTY_LICENSES.html', 'RUST_STDLIB_LICENSES.html', 'web/dist/THIRD_PARTY_LICENSES.md'],
    },
    {
      path: 'crates/senlun-agent/package-native.sh',
      tokens: ['manifest.json', 'senlun-agent', 'LICENSE', 'NOTICE', 'RUST_THIRD_PARTY_LICENSES.html', 'RUST_STDLIB_LICENSES.html', 'MUSL_COPYRIGHT.txt'],
    },
  ];
  for (const spec of requiredScripts) {
    const content = readText(root, spec.path);
    if (!content) {
      fail('native-packaging', `Missing ${spec.path}`);
      continue;
    }
    try {
      execFileSync('sh', ['-n', join(root, spec.path)], { stdio: 'pipe' });
    }
    catch (err) {
      fail('native-packaging', `sh -n failed for ${spec.path}: ${err.stderr?.toString().trim() || err.message}`);
    }
    for (const token of spec.tokens) {
      if (!content.includes(token)) {
        fail('native-packaging', `${spec.path} is missing required package member/token: ${token}`);
      }
    }
  }

  // 8. Markdown relative link integrity (0 dead links across all tracked .md files).
  for (const rel of files.filter(f => f.endsWith('.md'))) {
    const text = readText(root, rel);
    if (text === null) continue;
    for (const match of text.matchAll(/\[[^\]]*\]\(([^)]+)\)/g)) {
      const target = match[1].trim();
      if (/^(?:https?:|mailto:|#)/.test(target)) continue;
      const [relPath] = target.split('#');
      if (!relPath) continue;
      const resolved = resolve(dirname(join(root, rel)), relPath);
      if (!existsSync(resolved)) {
        fail('markdown-links', `Dead relative link in ${rel}: ${target}`);
      }
    }
  }

  // 9. Shebang executable bit & no literal C0 control escapes in scripts/.
  const shebangScopeRe = /^(?:scripts\/[^/]+\.(?:mjs|sh)|crates\/[^/]+\/package-native\.sh)$/;
  const controlEscapeRe = /\\(?:x[01][0-9a-fA-F]|u00[01][0-9a-fA-F])/;
  for (const rel of files) {
    if (shebangScopeRe.test(rel)) {
      const text = readText(root, rel);
      if (text?.startsWith('#!')) {
        const indexMode = fileModes.get(rel);
        const diskExec = (statSync(join(root, rel)).mode & 0o111) !== 0;
        if ((indexMode !== undefined && indexMode !== '100755') || !diskExec) {
          fail('shebang-exec-mode', `${rel} starts with #! but is not executable (mode 100755 required)`);
        }
      }
    }
    if (rel.startsWith('scripts/') && rel.endsWith('.mjs')
      && rel !== 'scripts/repo-invariants.mjs'
      && rel !== 'scripts/repo-invariants.test.mjs') {
      const text = readText(root, rel);
      if (text !== null && controlEscapeRe.test(text)) {
        fail('no-control-regex-in-scripts', `${rel} contains literal C0 control escape (\\x00-\\x1f / \\u0000-\\u001f); use \\p{Cc} or code-point checks`);
      }
    }
  }

  // 10. Required build/release scaffolding must remain present.
  for (const mustExist of [
    'scripts/Dockerfile.native-builder',
    'scripts/build-linux-release.sh',
    'scripts/build-linux-service.sh',
    'scripts/verify-linux-service.sh',
    'scripts/generate-rust-licenses.sh',
    'scripts/rust-licenses.mjs',
    'crates/senlun-agent/dependencies.sha256',
  ]) {
    if (!fileSet.has(mustExist) && !existsSync(join(root, mustExist))) {
      fail('required-tooling', `Required build/release file is missing: ${mustExist}`);
    }
  }

  return { ok: errors.length === 0, errors };
}

function main(argv) {
  const root = parseRootArg(argv);
  if (!existsSync(root) || !statSync(root).isDirectory()) {
    throw new Error(`Repository root is not a directory: ${root}`);
  }
  const result = checkRepoInvariants(root);
  if (!result.ok) {
    console.error(`Repository invariant check failed (${result.errors.length} issue(s)):`);
    for (const error of result.errors) console.error(`  - ${error}`);
    process.exit(1);
  }
  console.log('Repository invariants passed.');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2));
}
