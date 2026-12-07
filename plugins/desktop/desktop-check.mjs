import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { createInterface } from 'node:readline';

const [operatorPath, stage, statePath] = process.argv.slice(2);
const m = JSON.parse(await readFile(operatorPath, 'utf8'));
const project = { project_id: m.project_a };

async function bridge(entry, task) {
  const child = spawn(m.command, [...m.common_args, 'mcp', '--agent-credential', entry.credential_id],
    { cwd: entry.workspace ?? m.codex.workspace, stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
  child.stdin.on('error', () => {});
  const closed = new Promise((resolve, reject) => {
    child.once('error', reject);
    child.once('close', resolve);
  });
  // Register immediately so a startup failure cannot become an unhandled rejection.
  closed.catch(() => {});
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const timeLimit = setTimeout(() => child.kill(), 18000);
  let id = 0;
  function send(frame) { child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...frame }) + '\n'); }
  async function rpc(method, params) {
    const requestId = ++id;
    send({ id: requestId, method, params });
    while (true) {
      const line = await Promise.race([lines.next(), closed.then(() => ({ done: true }))]);
      assert.ok(!line.done, 'Stdio bridge closed before ' + method);
      const reply = JSON.parse(line.value);
      if (reply.id !== requestId) continue;
      if (reply.error) throw new Error(reply.error.message);
      return reply.result;
    }
  }
  try {
    await rpc('initialize', { protocolVersion: '2025-11-25', capabilities: {},
      clientInfo: { name: 'desktop-acceptance-readback', version: '1' } });
    send({ method: 'notifications/initialized' });
    return await task(async (name, args = {}) => {
      const result = await rpc('tools/call', { name, arguments: { ...project, ...args } });
      assert.ok(!result.isError, 'Tool failed: ' + name);
      return JSON.parse(result.content[0].text);
    });
  } finally {
    child.stdin.end();
    try { await closed; } finally { clearTimeout(timeLimit); }
  }
}

if (stage === 'preflight') {
  const checks = await Promise.all(['codex', 'antigravity', 'reader'].map(role =>
    bridge(m[role], async tool => {
      const ctx = await tool('project_context');
      assert.equal(ctx.principal_id, m[role].principal_id);
      assert.equal(ctx.scope, role === 'reader' ? 'read' : 'write');
      assert.equal(ctx.project.project_id, m.project_a);
      await assert.rejects(tool('project_context', { project_id: m.project_b }), /FORBIDDEN/);
      if (role === 'reader') {
        const query = 'desktop-denied-' + randomUUID();
        await assert.rejects(tool('memory_write', { write_generation: ctx.write_generation, idempotency_key: randomUUID(),
          kind: 'working', content: { title: query, body: 'Synthetic denied write' } }), /FORBIDDEN/);
        assert.deepEqual((await tool('memory_search', { query })).items, []);
      }
      return ctx.agent_id;
    })));
  assert.equal(new Set(checks).size, 3);
  console.log('PASS three independent Agents, B denied, A-only observer write rejected with no searchable result.');
} else {
  assert.ok(['seed', 'result', 'final'].includes(stage));
  const s = JSON.parse(await readFile(statePath, 'utf8'));
  assert.equal(s.project, m.project_a, 'Desktop run and manifest do not match');
  assert.equal(s.gitSha, m.git_sha, 'Desktop run and fixture SHA do not match');
  await bridge(m.reader, async tool => {
    const ctx = await tool('project_context');
    assert.ok(ctx.latest_checkpoint, 'The required App checkpoint has not been written yet');
    const expectedCheckpoint = stage === 'seed' ? s.seedCheckpoint : s.resultCheckpoint;
    const latest = ctx.latest_checkpoint;
    assert.equal(latest.title, expectedCheckpoint, 'The latest checkpoint is not from the expected desktop round');
    assert.equal(latest.source.principal_id,
      stage === 'seed' ? m.codex.principal_id : m.antigravity.principal_id);
    assert.equal(latest.source.source_kind, 'agent_report');
    assert.equal(latest.references.length, 1);
    const checkpoint = await tool('memory_get', { memory_id: latest.memory_id, revision: latest.source.revision });
    const checkpointBody = JSON.parse(checkpoint.content.body);
    assert.equal(checkpointBody.git_sha, s.gitSha);
    assert.ok(checkpointBody.completed.length > 0 && checkpointBody.remaining.length > 0,
      'The checkpoint needs completed and remaining items');
    const ref = latest.references[0];
    assert.equal(ref.revision, 1);

    async function getUnique(title, revision) {
      const hits = (await tool('memory_search', { query: title })).items.filter(hit => hit.title === title);
      assert.equal(hits.length, 1, 'Expected one memory titled ' + title);
      return await tool('memory_get', { memory_id: hits[0].memory_id, ...(revision ? { revision } : {}) });
    }
    const seed = await getUnique(s.taskTitle, 1);
    assert.equal(seed.project_id, m.project_a);
    assert.equal(seed.source.revision, 1);
    assert.equal(seed.source.principal_id, m.codex.principal_id);
    assert.equal(seed.source.source_kind, 'agent_report');
    const draft = JSON.parse(seed.content.body);
    assert.ok(typeof draft.marker === 'string' && Number.isInteger(draft.left) && Number.isInteger(draft.right));
    const sum = draft.left + draft.right;
    const digest = createHash('sha256').update([draft.marker, draft.left, draft.right, sum].join('|')).digest('hex');
    assert.ok(digest === s.challengeDigest, 'Seed does not match this run’s original challenge');
    if (stage === 'seed') {
      assert.equal(ref.memory_id, seed.memory_id);
      console.log('PASS first Codex memory and checkpoint. Seed and its provenance verified.');
      return;
    }
    const result = await getUnique(s.resultTitle);
    assert.equal(result.memory_id, ref.memory_id);
    assert.equal(result.project_id, m.project_a);
    const body = JSON.parse(result.content.body);
    assert.ok(body.marker === draft.marker && body.sum === sum, 'Recovered marker or computed sum is incorrect');
    if (stage === 'result') {
      assert.equal(result.current_revision, 1);
      assert.equal(result.source.principal_id, m.antigravity.principal_id);
      assert.equal(result.source.source_kind, 'agent_report');
      console.log('PASS Antigravity result and checkpoint. Marker, sum, and provenance verified.');
      return;
    }
    assert.equal(result.current_revision, 2);
    assert.equal(result.source.principal_id, m.codex.principal_id);
    assert.equal(body.confirmed, true);
    const { items } = await tool('memory_history', { memory_id: result.memory_id });
    assert.deepEqual(items.map(x => [x.revision, x.principal_id, x.source_kind]),
      [[2, m.codex.principal_id, 'agent_report'], [1, m.antigravity.principal_id, 'agent_report']]);
    console.log('PASS desktop database readback: final revision 2 (Codex), previous revision 1 (Antigravity).');
  });
}
