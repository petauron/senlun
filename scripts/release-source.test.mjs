import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import test from 'node:test';
import { provenanceFor, validateDraft } from './release-source.mjs';

// Reuse the YAML parser already installed for Web tooling.
const require = createRequire(new URL('../web/package.json', import.meta.url));
const { parse } = require('yaml');
const sourceSha = 'a'.repeat(40);
const workflowSha = 'b'.repeat(40);
const tag = 'v1.0.0';
const draft = { tagName: tag, isDraft: true, targetCommitish: sourceSha, author: { login: 'github-actions[bot]' } };
const env = {
  GITHUB_SHA: workflowSha, GITHUB_WORKFLOW_SHA: workflowSha,
  GITHUB_REF: 'refs/heads/main', GITHUB_EVENT_NAME: 'workflow_dispatch',
  GITHUB_REPOSITORY: 'example/monitor', GITHUB_SERVER_URL: 'https://github.com',
  GITHUB_WORKFLOW_REF: 'example/monitor/.github/workflows/release.yml@refs/heads/main',
  RUNNER_ENVIRONMENT: 'github-hosted', GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '2',
  GITHUB_REPOSITORY_ID: '456', GITHUB_REPOSITORY_OWNER_ID: '789',
};

test('resume only the original immutable draft source', () => {
  assert.deepEqual(validateDraft(draft, tag), { tag, sha: sourceSha });
  assert.deepEqual(validateDraft(draft, tag, sourceSha), { tag, sha: sourceSha });
  const stableTag = 'v1.0.1';
  assert.deepEqual(validateDraft({ ...draft, tagName: stableTag }, stableTag, sourceSha), { tag: stableTag, sha: sourceSha });
});

test('reject published, mutable, mismatched or non-bot releases', () => {
  for (const change of [
    { isDraft: false }, { targetCommitish: 'main' }, { targetCommitish: 'a'.repeat(39) },
    { tagName: 'v1.0.2' }, { author: { login: 'someone' } },
  ]) assert.throws(() => validateDraft({ ...draft, ...change }, tag));
  assert.throws(() => validateDraft(draft, tag, workflowSha));
  assert.throws(() => validateDraft(draft, '--repo=other/project'));
  assert.throws(() => validateDraft(draft, `${tag}\nrelease_sha=other`));
});

test('provenance distinguishes product source from recovery workflow', () => {
  const proof = provenanceFor({ tag, sha: sourceSha }, env);
  assert.equal(proof.buildDefinition.buildType, 'https://actions.github.io/buildtypes/workflow/v1');
  assert.deepEqual(proof.buildDefinition.externalParameters.inputs, { release_tag: tag });
  assert.deepEqual(Object.keys(proof.buildDefinition.externalParameters).sort(), ['inputs', 'workflow']);
  assert.deepEqual(proof.buildDefinition.resolvedDependencies.map((item) => item.digest.gitCommit), [workflowSha, sourceSha]);
  assert.equal(proof.buildDefinition.resolvedDependencies[0].uri, 'git+https://github.com/example/monitor@refs/heads/main');
  assert.equal(proof.buildDefinition.resolvedDependencies[1].name, 'release-source');
  assert.equal(proof.runDetails.builder.id, 'https://github.com/example/monitor/.github/workflows/release.yml@refs/heads/main');
  assert.match(proof.runDetails.metadata.invocationId, /\/runs\/123\/attempts\/2$/);
  const push = provenanceFor({ tag, sha: workflowSha }, { ...env, GITHUB_EVENT_NAME: 'push' });
  assert.deepEqual(Object.keys(push.buildDefinition.externalParameters), ['workflow']);
  assert.equal(push.buildDefinition.resolvedDependencies[1].digest.gitCommit, workflowSha);
});

test('provenance fails closed outside the checked main workflow', () => {
  for (const change of [
    { GITHUB_REF: 'refs/heads/topic' }, { GITHUB_WORKFLOW_SHA: sourceSha },
    { GITHUB_EVENT_NAME: 'pull_request' }, { GITHUB_SHA: 'main' },
    { GITHUB_WORKFLOW_REF: 'example/monitor/.github/workflows/other.yml@refs/heads/main' },
  ]) assert.throws(() => provenanceFor({ tag, sha: sourceSha }, { ...env, ...change }));
});

test('provenance binds repository identity and rejects workflow repository mismatches', () => {
  const repository = 'petauron/senlun';
  const renamed = { ...env, GITHUB_REPOSITORY: repository,
    GITHUB_WORKFLOW_REF: `${repository}/.github/workflows/release.yml@refs/heads/main` };
  const proof = provenanceFor({ tag, sha: sourceSha }, renamed);
  assert.equal(proof.buildDefinition.externalParameters.workflow.repository, `https://github.com/${repository}`);
  assert.ok(proof.buildDefinition.resolvedDependencies.every((item) => item.uri.startsWith(`git+https://github.com/${repository}@`)));
  assert.equal(proof.runDetails.builder.id, `https://github.com/${renamed.GITHUB_WORKFLOW_REF}`);
  assert.throws(() => provenanceFor({ tag, sha: sourceSha }, {
    ...renamed, GITHUB_WORKFLOW_REF: 'petauron/other/.github/workflows/release.yml@refs/heads/main',
  }));
});

test('release workflow retains draft permissions, identity gates and one publication path', () => {
  const text = readFileSync('.github/workflows/release.yml', 'utf8');
  const workflow = parse(text);
  assert.deepEqual(Object.keys(workflow.on).sort(), ['push', 'workflow_dispatch']);
  assert.equal(workflow.on.workflow_dispatch.inputs.release_tag.required, true);
  assert.equal(workflow.permissions.contents, 'read');
  assert.equal(workflow.jobs.prepare.if, "github.ref == 'refs/heads/main' && !(github.event_name == 'workflow_dispatch' && startsWith(inputs.release_tag, 'senlun-agent-v'))");
  for (const name of ['verify-source', 'binaries', 'publish']) {
    assert.equal(workflow.jobs[name].permissions.contents, 'write', `${name} must see draft releases`);
    const checkout = workflow.jobs[name].steps.find((step) => step.uses?.startsWith('actions/checkout@'));
    assert.equal(checkout.with.ref, '${{ needs.prepare.outputs.release_sha }}');
  }
  assert.deepEqual(workflow.jobs.publish.needs, ['prepare', 'binaries']);
  assert.equal(workflow.jobs.publish.permissions.packages, undefined, 'publish must not request container package permissions');
  assert.ok(!/Dockerfile\.release|docker\/build-push-action|ghcr\.io/.test(text), 'release workflow must publish native packages without container images');
  assert.deepEqual(workflow.jobs.binaries.strategy.matrix.include.map((item) => item.arch), ['amd64', 'arm64']);
  const binariesRuns = workflow.jobs.binaries.steps.map((step) => step.run ?? '').join('\n');
  assert.ok(binariesRuns.includes('sh scripts/generate-rust-licenses.sh'));
  assert.ok(binariesRuns.includes('sh crates/senlun-service/package-native.sh release "$ARCH"'));
  assert.ok(binariesRuns.includes('sh crates/senlun-agent/package-native.sh release "$ARCH"'));
  assert.ok(
    binariesRuns.indexOf('sh scripts/generate-rust-licenses.sh')
    < binariesRuns.indexOf('sh crates/senlun-service/package-native.sh release "$ARCH"'),
  );
  const validation = workflow.jobs['verify-source'].steps.map((step) => step.run ?? '').join('\n');
  for (const gate of ['merge-base --is-ancestor', 'targetCommitish', 'refs/tags/$RELEASE_TAG^{commit}', 'source_ci', '.release-please-manifest.json']) {
    assert.ok(validation.includes(gate), `Keep the ${gate} gate`);
  }
  for (const step of workflow.jobs.publish.steps.filter((step) => step.uses?.startsWith('actions/attest@'))) {
    assert.equal(step.with['predicate-type'], 'https://slsa.dev/provenance/v1');
    assert.equal(step.with.predicate, '${{ steps.provenance.outputs.predicate }}');
  }
  const binding = workflow.jobs.publish.steps.find((step) => step.id === 'provenance');
  assert.equal(binding.env.SOURCE_PROVENANCE, '${{ needs.prepare.outputs.provenance }}');
  assert.ok(binding.run.includes('$GITHUB_RUN_ATTEMPT'));
  assert.ok(binding.run.includes('.runDetails.metadata.invocationId = $invocation'));
  assert.ok(workflow.jobs['release-pr'].if.includes("pending_draft != 'true'"));
  const pendingStep = workflow.jobs.prepare.steps.find((step) => step.id === 'pending');
  assert.ok(pendingStep.run.includes('workflow_dispatch'));
  assert.ok(pendingStep.run.includes('release_tag='));
  assert.ok(!/actions\/(?:upload|download)-artifact@/.test(text));
  assert.equal(workflow.env.DOCKER_BUILD_RECORD_UPLOAD, 'false');
  const agentPublish = readFileSync('scripts/publish-agent-draft.sh', 'utf8');
  assert.ok(agentPublish.includes('gh release edit "$AGENT_TAG" --draft=false --latest=false'));
  const notify = workflow.jobs['notify-catalog'];
  assert.ok(notify, 'notify-catalog wakeup job should be defined');
  assert.equal(notify['continue-on-error'], true);
  assert.equal(notify.permissions.contents, 'read');
  assert.ok(notify.if.includes('!cancelled()'), 'notify-catalog must include !cancelled() because mutually exclusive needs jobs are skipped');
  assert.ok(!notify.if.includes("github.event_name == 'push'"), 'notify-catalog must also wake catalog after manual workflow_dispatch Service recovery');
  assert.ok(notify.if.includes("needs.publish.result == 'success'"));
  assert.ok(notify.if.includes("needs.recover-agent.result == 'success'"));
  assert.ok(notify.if.includes("github.repository == 'petauron/senlun'"));
  assert.ok(notify.if.includes("github.ref == 'refs/heads/main'"));
  const tokenStep = notify.steps.find((step) => step.uses?.startsWith('actions/create-github-app-token@'));
  assert.equal(tokenStep.with.owner, 'petauron');
  assert.equal(tokenStep.with.repositories, 'catalog');
  assert.equal(tokenStep.with['permission-contents'], 'write');
  assert.equal(tokenStep.with['permission-pull-requests'], undefined);
  const dispatchStep = notify.steps.find((step) => step.run?.includes('repos/petauron/catalog/dispatches'));
  assert.ok(dispatchStep.run.includes('event_type=catalog-reconcile'));
  assert.ok(!dispatchStep.run.includes('client_payload'));
});

function evalActionsExpr(expr, ctx) {
  const tokens = [];
  let i = 0;
  while (i < expr.length) {
    if (/\s/.test(expr[i])) {
      i += 1;
      continue;
    }
    if (expr.startsWith('&&', i) || expr.startsWith('||', i) || expr.startsWith('==', i) || expr.startsWith('!=', i)) {
      tokens.push({ type: expr.slice(i, i + 2) });
      i += 2;
      continue;
    }
    if ('!()'.includes(expr[i])) {
      tokens.push({ type: expr[i] });
      i += 1;
      continue;
    }
    if (expr[i] === '\'') {
      let j = i + 1;
      let val = '';
      while (j < expr.length) {
        if (expr[j] === '\'' && expr[j + 1] === '\'') {
          val += '\'';
          j += 2;
        } else if (expr[j] === '\'') {
          break;
        } else {
          val += expr[j];
          j += 1;
        }
      }
      assert.equal(expr[j], '\'', `Unterminated string in expression: ${expr}`);
      tokens.push({ type: 'str', value: val });
      i = j + 1;
      continue;
    }
    const ident = /^[A-Za-z_][A-Za-z0-9_.-]*/.exec(expr.slice(i));
    assert.ok(ident, `Unexpected token in expression at ${i}: ${expr.slice(i)}`);
    tokens.push({ type: 'ident', value: ident[0] });
    i += ident[0].length;
  }

  let pos = 0;
  const peek = () => tokens[pos];
  const consume = (expected) => {
    const tok = tokens[pos++];
    assert.equal(tok?.type, expected, `Expected ${expected}, got ${tok?.type}`);
    return tok;
  };
  const lookup = (path) => {
    let cur = ctx;
    for (const part of path.split('.')) cur = cur?.[part];
    return cur ?? '';
  };

  function parseOr() {
    let left = parseAnd();
    while (peek()?.type === '||') {
      pos += 1;
      const right = parseAnd();
      left = Boolean(left) || Boolean(right);
    }
    return left;
  }
  function parseAnd() {
    let left = parseEq();
    while (peek()?.type === '&&') {
      pos += 1;
      const right = parseEq();
      left = Boolean(left) && Boolean(right);
    }
    return left;
  }
  function parseEq() {
    let left = parseUnary();
    while (peek()?.type === '==' || peek()?.type === '!=') {
      const op = tokens[pos++].type;
      const right = parseUnary();
      left = op === '==' ? left === right : left !== right;
    }
    return left;
  }
  function parseUnary() {
    if (peek()?.type === '!') {
      pos += 1;
      return !parseUnary();
    }
    return parsePrimary();
  }
  function parsePrimary() {
    const tok = peek();
    if (tok?.type === '(') {
      pos += 1;
      const value = parseOr();
      consume(')');
      return value;
    }
    if (tok?.type === 'str') {
      pos += 1;
      return tok.value;
    }
    if (tok?.type === 'ident') {
      pos += 1;
      if (peek()?.type === '(') {
        consume('(');
        consume(')');
        assert.equal(tok.value, 'cancelled', `Unsupported function call: ${tok.value}`);
        return Boolean(ctx.cancelled);
      }
      return lookup(tok.value);
    }
    throw new Error(`Unexpected token: ${JSON.stringify(tok)}`);
  }

  const result = Boolean(parseOr());
  assert.equal(pos, tokens.length, `Unparsed trailing tokens in expression: ${expr}`);
  return result;
}

test('notify-catalog condition matrix evaluates actual release.yml expression across all paths', () => {
  const workflow = parse(readFileSync('.github/workflows/release.yml', 'utf8'));
  const condition = workflow.jobs['notify-catalog'].if;
  const base = {
    cancelled: false,
    github: {
      event_name: 'push',
      repository: 'petauron/senlun',
      ref: 'refs/heads/main',
    },
    needs: {
      prepare: { outputs: { agent_created: '' } },
      publish: { result: 'skipped' },
      'publish-agent': { result: 'skipped' },
      'recover-agent': { result: 'skipped' },
    },
  };
  const runCase = (overrides) => evalActionsExpr(condition, {
    ...base,
    ...overrides,
    github: { ...base.github, ...overrides.github },
    needs: {
      ...base.needs,
      ...overrides.needs,
      prepare: { outputs: { ...base.needs.prepare.outputs, ...overrides.needs?.prepare?.outputs } },
    },
  });

  // 1. Normal push Service-only release.
  assert.equal(runCase({
    needs: { publish: { result: 'success' }, 'publish-agent': { result: 'skipped' } },
  }), true);

  // 2. Normal push joint Service + Agent release.
  assert.equal(runCase({
    needs: {
      prepare: { outputs: { agent_created: 'true' } },
      publish: { result: 'success' },
      'publish-agent': { result: 'success' },
    },
  }), true);

  // 3. Manual workflow_dispatch Service-only recovery.
  assert.equal(runCase({
    github: { event_name: 'workflow_dispatch' },
    needs: { publish: { result: 'success' }, 'publish-agent': { result: 'skipped' } },
  }), true);

  // 4. Manual workflow_dispatch joint Service + Agent recovery.
  assert.equal(runCase({
    github: { event_name: 'workflow_dispatch' },
    needs: {
      prepare: { outputs: { agent_created: 'true' } },
      publish: { result: 'success' },
      'publish-agent': { result: 'success' },
    },
  }), true);

  // 5. Manual workflow_dispatch standalone Agent recovery.
  assert.equal(runCase({
    github: { event_name: 'workflow_dispatch' },
    needs: { 'recover-agent': { result: 'success' } },
  }), true);

  // 6. Upstream failure: Service publish failed.
  assert.equal(runCase({
    needs: { publish: { result: 'failure' } },
  }), false);

  // 7. Upstream failure: Agent created & publish-agent failed.
  assert.equal(runCase({
    needs: {
      prepare: { outputs: { agent_created: 'true' } },
      publish: { result: 'success' },
      'publish-agent': { result: 'failure' },
    },
  }), false);

  // 8. Upstream skip mismatch: Agent created but publish-agent skipped.
  assert.equal(runCase({
    needs: {
      prepare: { outputs: { agent_created: 'true' } },
      publish: { result: 'success' },
      'publish-agent': { result: 'skipped' },
    },
  }), false);

  // 9. All release jobs skipped (non-release push).
  assert.equal(runCase({}), false);

  // 10. Cancelled run must never wake catalog even if publish succeeded.
  assert.equal(runCase({
    cancelled: true,
    needs: { publish: { result: 'success' } },
  }), false);

  // 11. Wrong repository or non-main ref must never wake catalog.
  assert.equal(runCase({
    github: { repository: 'fork/senlun' },
    needs: { publish: { result: 'success' } },
  }), false);
  assert.equal(runCase({
    github: { ref: 'refs/heads/feature' },
    needs: { publish: { result: 'success' } },
  }), false);
});
