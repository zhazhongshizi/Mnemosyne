import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { cp, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { isAbsolute, join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const { values: options } = parseArgs({ options: {
  mnemosyne: { type: 'string' }, codex: { type: 'string' }, agy: { type: 'string' },
  models: { type: 'boolean' }, 'official-edges': { type: 'boolean' }, 'prepare-desktop': { type: 'boolean' },
} });
assert.ok(options.mnemosyne && isAbsolute(options.mnemosyne), 'Pass --mnemosyne <absolute binary>');
assert.ok(!(options.models || options['official-edges']) ||
  (isAbsolute(options.codex ?? '') && isAbsolute(options.agy ?? '')),
  'Pass both official executable paths with --models or --official-edges');
for (const key of ['codex', 'agy']) {
  if (options[key]) assert.ok(isAbsolute(options[key]), 'Pass an absolute path for --' + key);
}
assert.ok(!options['prepare-desktop'] || !(options.models || options['official-edges'] || options.codex || options.agy),
  'Use --prepare-desktop on its own with --mnemosyne');
const bin = options.mnemosyne;
const fixture = await mkdtemp(join(tmpdir(), 'mnemosyne-1d-'));
const base = ['--data-dir', join(fixture, 'data'), '--runtime-dir', join(fixture, 'runtime'),
  '--credential-backend', 'file'];
const projectA = join(fixture, 'project-a');
const projectB = join(fixture, 'project-b');
const children = new Set();
const credentials = new Set();
let running = false;
let prepared = false;

function run(file, args, config = {}) {
  const result = spawnSync(file, args, {
    windowsHide: true, encoding: 'utf8', timeout: 20000, ...config,
  });
  assert.equal(result.status, 0, file === bin ? 'Mnemosyne ' + args[base.length + 1] + ' failed'
    : 'Command failed: ' + args[0] + ' (exit ' + result.status + ')');
  return result.stdout;
}

function admin(...args) {
  return JSON.parse(run(bin, [...base, '--json', ...args]));
}

function identity(...args) {
  return admin('identity', ...args);
}

function issue(agent, ttl = 3600) {
  agent.credential_id = identity('issue-credential', agent.principal_id, '--ttl-seconds', String(ttl)).credential_id;
  credentials.add(agent.credential_id);
  return agent;
}

function bridgeArgs(agent) {
  return [...base, 'mcp', '--agent-credential', agent.credential_id];
}

function open(file, args, config = {}) {
  const child = spawn(file, args, { stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true, ...config });
  children.add(child);
  child.stdin.on('error', () => {}); // EOF/error is reported through the child lifecycle.
  child.outcome = new Promise(resolve => {
    child.once('error', error => resolve({ error: error.code }));
    child.once('close', (code, signal) => resolve({ code, signal }));
  });
  return child;
}

async function close(child) {
  if (child.exitCode === null && child.signalCode === null) child.stdin.end();
  const exit = await bounded(child.outcome, 'child shutdown', 5000).catch(async () => {
    child.kill();
    return bounded(child.outcome, 'forced test child shutdown', 5000);
  });
  children.delete(child);
  return exit;
}

async function bounded(promise, label, ms = 15000) {
  let timer;
  try {
    return await Promise.race([promise, new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(label + ' timed out')), ms);
    })]);
  } finally {
    clearTimeout(timer);
  }
}

function rpc(child, { protocol = { jsonrpc: '2.0' }, onMessage = () => {} } = {}) {
  const pending = new Map();
  let id = 0;
  const write = frame => child.stdin.write(JSON.stringify({ ...protocol, ...frame }) + '\n');
  const lines = createInterface({ input: child.stdout });
  lines.on('line', line => {
    if (!line.trim()) return;
    let message;
    try {
      message = JSON.parse(line);
      if (message.method || !pending.has(message.id)) {
        onMessage(message, write);
        return;
      }
      pending.get(message.id)(message);
    } catch {
      child.kill();
    }
  });
  return {
    notify: (method, params) => write({ method, params }),
    async call(method, params, ms) {
      const requestId = ++id;
      try {
        const frame = new Promise(resolve => pending.set(requestId, resolve));
        write({ id: requestId, method, params });
        const message = await bounded(Promise.race([frame, child.outcome.then(outcome => {
          throw new Error(method + ' stopped before response (' + (outcome.error ?? outcome.code ?? outcome.signal) + ')');
        })]), method, ms);
        if (message.error) {
          throw Object.assign(new Error(message.error.message), { rpc: message.error });
        }
        return message.result;
      } finally {
        pending.delete(requestId);
      }
    },
  };
}

function jsonResult(result) {
  assert.ok(!result.isError, result.content?.[0]?.text ?? 'tool returned an error');
  return JSON.parse(result.content[0].text);
}

async function wire(agent, cwd = projectA) {
  const child = open(bin, bridgeArgs(agent), { cwd });
  const client = rpc(child);
  try {
    const init = await client.call('initialize', {
      protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'phase-1d-wire', version: '1' },
    });
    assert.ok(init.capabilities.tools);
    client.notify('notifications/initialized');
    return {
      child, client, protocolVersion: init.protocolVersion,
      async tool(name, args) {
        return jsonResult(await client.call('tools/call', { name, arguments: args }));
      },
    };
  } catch (error) {
    await close(child);
    throw error;
  }
}

function writeArgs(project_id, write_generation, title, body) {
  return { project_id, write_generation, idempotency_key: randomUUID(), kind: 'working',
    content: { title, body } };
}

function checkpointArgs(project_id, write_generation, title, receipt) {
  return { project_id, write_generation, idempotency_key: randomUUID(), title,
    completed: ['Prepared synthetic working memory'], remaining: ['Complete synthetic handoff'],
    references: [{ memory_id: receipt.memory_id, revision: receipt.revision }] };
}

function updateArgs(project_id, write_generation, memory_id, expected_revision, body) {
  return { project_id, write_generation, memory_id, expected_revision, idempotency_key: randomUUID(),
    patch: { body }, reason: 'Synthetic Phase 1D exercise' };
}

async function safetyChecks(a, b, codex, agy, reader) {
  const first = await wire(codex, projectB);
  const second = await wire(agy);
  const readOnly = await wire(reader);
  const { tools } = await first.client.call('tools/list', {});
  assert.ok(tools.length && tools.every(t => ('mcp_mnem_mem_' + t.name).length <= 64));
  assert.ok(!tools.some(t => /purge|grant|credential|clock_recovery/.test(t.name)));
  const badTool = await first.client.call('tools/call', { name: 'memory_purge', arguments: {} })
    .catch(error => ({ isError: Boolean(error.rpc) }));
  assert.equal(badTool.isError, true);
  const scope = { project_id: a };
  const firstContext = await first.tool('project_context', scope);
  const secondContext = await second.tool('project_context', scope);
  assert.equal(firstContext.principal_id, codex.principal_id);
  assert.equal(secondContext.principal_id, agy.principal_id);
  assert.notEqual(firstContext.agent_id, secondContext.agent_id);
  assert.notEqual(firstContext.session_id, secondContext.session_id);
  assert.equal((await readOnly.tool('project_context', scope)).scope, 'read');
  const generation = firstContext.write_generation;
  await assert.rejects(first.tool('project_context', { project_id: b }), /FORBIDDEN/);
  await assert.rejects(second.tool('memory_search', { project_id: b, query: 'sentinel' }), /FORBIDDEN/);
  await assert.rejects(readOnly.tool('memory_write', writeArgs(a, generation, 'Denied', 'Denied')), /FORBIDDEN/);
  const create = writeArgs(a, generation, 'Wire synthetic conflict', 'Revision race seed');
  const seed = await first.tool('memory_write', create);
  const requests = [updateArgs(a, generation, seed.memory_id, 1, 'First candidate'),
    updateArgs(a, generation, seed.memory_id, 1, 'Second candidate')];
  const outcomes = await Promise.allSettled([first.tool('memory_update', requests[0]),
    second.tool('memory_update', requests[1])]);
  assert.equal(outcomes.filter(item => item.status === 'fulfilled').length, 1);
  assert.equal(outcomes.find(item => item.status === 'fulfilled').value.revision, 2);
  const conflict = outcomes.find(item => item.status === 'rejected').reason;
  assert.equal(conflict.rpc?.code, -32009);
  assert.equal(conflict.rpc?.data?.current_revision, 2);
  const target = { ...scope, memory_id: seed.memory_id };
  const checkpoint = await first.tool('session_checkpoint',
    checkpointArgs(a, generation, 'Wire checkpoint', seed));
  assert.equal((await second.tool('project_context', scope)).latest_checkpoint.memory_id, checkpoint.memory_id);
  const history = await first.tool('memory_history', target);
  const winner = outcomes[0].status === 'fulfilled' ? codex : agy;
  assert.deepEqual(history.items.map(item => [item.revision, item.principal_id, item.source_kind]),
    [[2, winner.principal_id, 'agent_report'], [1, codex.principal_id, 'agent_report']]);
  // Send once, deliberately discard the reply at the transport consumer.
  const uncertain = writeArgs(a, generation, 'Wire synthetic unknown result', 'Discarded reply fixture');
  first.child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 'discarded',
    method: 'tools/call', params: { name: 'memory_write', arguments: uncertain } }) + '\n');
  let observed;
  for (let attempt = 0; attempt < 20; attempt++) {
    const { items } = await second.tool('memory_search', { ...scope, query: 'discarded reply fixture' });
    if (items.length) {
      assert.equal(items.length, 1);
      observed = items[0];
      break;
    }
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  assert.ok(observed, 'committed write was not found during read-only reconciliation');
  await close(first.child);
  const before = await second.tool('daemon_health', {});
  admin('stop');
  admin('start');
  const after = await second.tool('daemon_health', {});
  assert.notEqual(after.instance_id, before.instance_id);
  assert.equal((await second.tool('memory_get', target)).current_revision, 2);
  const reopened = await wire(codex);
  const recovered = await reopened.tool('memory_write', uncertain);
  assert.deepEqual(recovered, { memory_id: observed.memory_id, revision: 1,
    committed_at_ms: observed.source.committed_at_ms });
  assert.equal((await reopened.tool('memory_history', { ...scope, memory_id: observed.memory_id })).items.length, 1);
  await assert.rejects(reopened.tool('memory_write', { ...uncertain, write_generation: generation + 1 }), /CONFLICT/);
  const oldReader = reader.credential_id;
  identity('revoke-credential', oldReader);
  credentials.delete(oldReader);
  await assert.rejects(readOnly.tool('project_context', scope), /UNAUTHENTICATED/);
  identity('remove-grant', agy.principal_id, a);
  await assert.rejects(second.tool('project_context', scope), /FORBIDDEN/);
  const denied = await wire(agy);
  await assert.rejects(denied.tool('project_context', scope), /FORBIDDEN/);
  identity('grant', agy.principal_id, a, 'write');
  for (const session of [second, readOnly, reopened, denied]) await close(session.child);
  console.log('PASS MCP ' + first.protocolVersion + ' stdio tools, scope and source, one-winner CAS, restart, discarded reply reconciliation, generation mismatch, and revocations on reconnect');
  console.log('PASS Antigravity full tool-name budget, longest = ' +
    Math.max(...tools.map(t => ('mcp_mnem_mem_' + t.name).length)));
}

function codexConfig(agent, interactive = false) {
  return '[mcp_servers.mnem]\ncommand = ' + JSON.stringify(bin) + '\nargs = ' +
    JSON.stringify(bridgeArgs(agent)) + '\nrequired = true\n' +
    (interactive ? 'default_tools_approval_mode = "prompt"\n' : '');
}

async function openCodexDirect(agent) {
  const home = await mkdtemp(join(fixture, 'codex-'));
  await writeFile(join(home, 'config.toml'), codexConfig(agent), { flag: 'wx' });
  const child = open(options.codex, ['app-server', '--stdio'], {
    cwd: projectA, env: { ...process.env, CODEX_HOME: home },
  });
  const client = rpc(child, { protocol: {} });
  await client.call('initialize', { clientInfo: { name: 'phase-1d', version: '1' },
    capabilities: { experimentalApi: true } });
  client.notify('initialized');
  const status = await client.call('mcpServerStatus/list', { serverName: 'mnem', detail: 'toolsAndAuthOnly' });
  assert.ok(status.data.some(item => item.name === 'mnem' && item.tools?.memory_get));
  const { thread } = await client.call('thread/start', { cwd: projectA, ephemeral: true, sandbox: 'read-only' });
  const tool = async (name, args) => jsonResult(await client.call('mcpServer/tool/call', {
    threadId: thread.id, server: 'mnem', tool: name, arguments: args,
  }));
  return { child, tool };
}

async function codexDirect(a, b, agent) {
  const { child, tool } = await openCodexDirect(agent);
  const scope = { project_id: a };
  const context = await tool('project_context', scope);
  assert.equal(context.principal_id, agent.principal_id);
  const receipt = await tool('memory_write', writeArgs(a, context.write_generation,
    'Codex direct fixture', 'Synthetic direct App Server call'));
  const result = await tool('memory_get', { ...scope, memory_id: receipt.memory_id });
  assert.equal(result.source.principal_id, agent.principal_id);
  await assert.rejects(tool('project_context', { project_id: b }), /FORBIDDEN/);
  await close(child);
  console.log('PASS Codex App Server stdio discovery and direct project_context/memory_write/memory_get, cross-project denial');
}

async function installAgyConfig(agent, workspace) {
  const source = fileURLToPath(new URL('./antigravity/', import.meta.url));
  const plugin = join(workspace, '.agents', 'plugins', 'mnem');
  await mkdir(plugin, { recursive: true });
  await cp(join(source, 'plugin.json'), join(plugin, 'plugin.json'), { force: false, errorOnExist: true });
  const config = { mcpServers: { mem: { command: bin, args: bridgeArgs(agent) } } };
  await writeFile(join(plugin, 'mcp_config.json'), JSON.stringify(config, null, 2), { flag: 'wx' });
  return plugin;
}

async function agyPlugin(agent) {
  const plugin = await installAgyConfig(agent, projectA);
  const result = JSON.parse(run(options.agy, ['plugin', 'validate', plugin, '--strict', '--json'], { cwd: projectA }));
  assert.ok(result && typeof result === 'object');
  console.log('PASS Antigravity workspace plugin strict validation');
}

const relayTools = ['project_context', 'memory_search', 'memory_get', 'memory_write',
  'memory_update', 'memory_history', 'session_checkpoint'];
const relay = 'Mnemosyne synthetic relay';

function officialEnvironment() {
  // The runtimes own ChatGPT and Google sign-in. Explicit API-key environments
  // are excluded so this test does not choose a separate paid API route.
  return Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    !/^(OPENAI_API_KEY|CODEX_API_KEY|GOOGLE_API_KEY|GEMINI_API_KEY|ANTHROPIC_API_KEY|GOOGLE_APPLICATION_CREDENTIALS|GOOGLE_CLOUD_PROJECT|GOOGLE_CLOUD_LOCATION|GOOGLE_CLOUD_QUOTA_PROJECT)$/i.test(key)));
}

async function codexTurn(agent, prompt, expected, usedThreads) {
  const args = ['exec', '--json', '--ephemeral', '--ignore-user-config', '--ignore-rules',
    '--sandbox', 'read-only', '-c', 'approval_policy="never"', '-c', 'project_doc_max_bytes=0',
    '--disable', 'plugins', '--disable', 'hooks', '-c', 'web_search="disabled"',
    '-c', 'mcp_servers.mnem.command=' + JSON.stringify(bin),
    '-c', 'mcp_servers.mnem.args=' + JSON.stringify(bridgeArgs(agent)),
    '-c', 'mcp_servers.mnem.enabled_tools=' + JSON.stringify(relayTools),
    '-c', 'mcp_servers.mnem.required=true',
    ...expected.flatMap(name => ['-c', 'mcp_servers.mnem.tools.' + name + '.approval_mode="approve"']), '-'];
  const child = open(options.codex, args, { env: officialEnvironment(), cwd: projectA });
  const events = createInterface({ input: child.stdout });
  const seen = new Set();
  let threadId, outcome; const toolEvents = new Set();
  const errors = new Set();
  events.on('line', line => {
    let event;
    try { event = JSON.parse(line); } catch { return; }
    if (event.type === 'thread.started') threadId = event.thread_id;
    if (event.type === 'turn.completed') outcome = 'completed';
    if (event.type === 'turn.failed') outcome = 'failed';
    if (event.type === 'error' || event.type === 'turn.failed') {
      const message = String(event.message ?? event.error?.message ?? '');
      if (/auth|login|401|403/i.test(message)) errors.add('authentication or authorization');
      else if (/429|quota|usage limit|rate limit/i.test(message)) errors.add('quota or rate limit');
      else if (/model/i.test(message)) errors.add('model/runtime availability');
      else errors.add('runtime error');
    }
    const item = event.item;
    if (event.type === 'item.completed' && item?.type) {
      if (item.type === 'mcp_tool_call') {
        const name = relayTools.includes(item.tool) ? item.tool : 'unexpected-tool';
        const why = /approval|permission|cancel/i.test(item.error?.message ?? '') ? '-approval-or-cancel' : '';
        toolEvents.add([item.type, item.server === 'mnem' ? 'mnem' : 'other-server', name, item.status + why].join('/'));
        if (item.error?.message) {
          const reason = item.error.message.match(/INVALID_ARGUMENT|NOT_FOUND|CHECKPOINT|CONFLICT|FORBIDDEN|validation|invalid params|missing field|unknown field|invalid type|invalid length|invalid character/gi);
          if (reason) toolEvents.add('tool failure: ' + reason.join('/'));
        }
      } else {
        toolEvents.add(item.type);
        if (item.type === 'agent_message') {
          for (const symptom of ['unavailable', 'permission', 'MCP', 'approval', 'not have access']) {
            if (item.text?.toLowerCase().includes(symptom.toLowerCase())) toolEvents.add('reply mentions ' + symptom);
          }
        }
      }
    }
    if (event.type === 'item.completed' && item?.type === 'mcp_tool_call' &&
        item.server === 'mnem' && item.status === 'completed' && !item.error) seen.add(item.tool);
  });
  child.stdin.end(prompt);
  const exit = await bounded(child.outcome, 'Codex synthetic turn', 120000);
  assert.ok(exit.code === 0 && outcome === 'completed',
    'Codex model turn did not complete (' + (Array.from(errors).join(', ') || 'exit ' + exit.code) +
    '; completed tools: ' + Array.from(seen).join(', ') + ')');
  assert.ok(threadId && !usedThreads.has(threadId), 'Expected a fresh Codex thread');
  usedThreads.add(threadId);
  for (const name of expected) assert.ok(seen.has(name), 'Codex did not complete model tool ' + name + ' (' + [...toolEvents].join(', ') + ')');
  await close(child);
  console.log('PASS Codex model tools in a new ephemeral session: ' + [...seen].join(', '));
}

async function agyTurn(agent, prompt, expected, { onApproval, cancel = false, expectConflict = false } = {}) {
  const workspace = await mkdtemp(join(fixture, 'agy-acp-'));
  run('git', ['init', '--quiet'], { cwd: workspace });
  const child = open(options.agy, ['acp', '--stdio', '--process-per-session', '--sandbox',
    '--disable-telemetry', '--include-default-customizations=false',
    '--log-file', join(workspace, 'agy-acp.log')], { env: officialEnvironment(), cwd: workspace });
  const prefix = 'mcp_mem_';
  const toolNames = new Map(relayTools.map(name => [prefix + name, name]));
  const observed = new Map();
  const completed = new Set();
  const permissions = new Set();
  const conflicts = new Set();
  let sessionId, cancelSent = false;
  function nameFor(tool) {
    for (const field of [tool?.name, tool?.toolName, tool?.title]) {
      if (typeof field !== 'string') continue;
      for (const part of field.split(/[^a-zA-Z0-9_]+/)) {
        if (toolNames.has(part)) return toolNames.get(part);
      }
    }
  }
  const client = rpc(child, { onMessage(message, write) {
    if (message.id !== undefined && message.method === 'session/request_permission') {
      const { toolCall, options, sessionId: requested } = message.params;
      const name = nameFor(toolCall) ?? observed.get(toolCall?.toolCallId);
      const approved = requested === sessionId && expected.includes(name)
        && options.find(option => option.kind === 'allow_once');
      if (approved && cancel) {
        if (!cancelSent) write({ method: 'session/cancel', params: { sessionId } });
        cancelSent = true;
        write({ id: message.id, result: { outcome: { outcome: 'cancelled' } } });
        return;
      }
      if (approved && !permissions.has(name)) onApproval?.(name);
      const option = approved || options.find(option => option.kind === 'reject_once');
      if (approved) permissions.add(name);
      write({ id: message.id, result: { outcome: option
        ? { outcome: 'selected', optionId: option.optionId } : { outcome: 'cancelled' } } });
    } else if (message.id !== undefined && message.method) {
      write({ id: message.id, error: { code: -32601, message: 'Capability not supported by this test client' } });
    }
    if (message.method === 'session/update' && message.params?.sessionId === sessionId) {
      const update = message.params.update;
      const name = nameFor(update) ?? observed.get(update.toolCallId);
      if (name && update.toolCallId) {
        observed.set(update.toolCallId, name);
        if (update.status === 'completed' || update.status === 'failed') {
          const output = JSON.stringify([update.rawOutput, update.content]);
          if (/CONFLICT: memory revision changed/.test(output)) conflicts.add(name);
          else if (update.status === 'completed') completed.add(name);
        }
      }
    }
  } });
  const init = await client.call('initialize', { protocolVersion: 1, clientCapabilities: {} });
  assert.equal(init.protocolVersion, 1);
  ({ sessionId } = await client.call('session/new', { cwd: workspace,
    mcpServers: [{ type: 'stdio', name: 'mem', command: bin, args: bridgeArgs(agent), env: [] }] }));
  console.log('PASS Antigravity ACP v1 accepted a new synthetic session with stdio MCP configuration');
  const result = await client.call('session/prompt', {
    sessionId, prompt: [{ type: 'text', text: prompt }],
  }, 120000);
  await close(child);
  if (cancel) {
    assert.ok(cancelSent, 'Antigravity did not reach the cancellation permission barrier');
    assert.equal(result.stopReason, 'cancelled');
    assert.equal(completed.size, 0);
    console.log('PASS Antigravity ACP session/cancel at the tool approval barrier before dispatch');
    return { sessionId };
  }
  assert.equal(result.stopReason, 'end_turn', 'Antigravity did not finish the synthetic turn');
  for (const name of expected) {
    assert.ok(completed.has(name) || (expectConflict && conflicts.has(name)),
      'Antigravity did not complete model tool ' + name + ' (seen ' + [...observed.values()].join(', ') + ')');
  }
  console.log('PASS Antigravity model tools: ' + [...completed].join(', ') +
    '; revision conflicts: ' + [...conflicts].join(', ') +
    '; ACP allow_once: ' + ([...permissions].join(', ') || 'no approval prompts emitted'));
  return { sessionId, conflicts };
}

async function modelRelay(a, codex, agy, reader) {
  const token = 'relay-' + randomUUID();
  const operand = 30 + Number.parseInt(token.slice(6, 8), 16);
  const scope = { project_id: a };
  const threads = new Set();
  const readerSession = await wire(reader);
  const context = 'Project ID is ' + a + '. Use only the configured Mnemosyne MCP tools. ' +
    'No shell, files, network tools or other agents. Obtain write_generation from project_context. ' +
    'Use a fresh unique idempotency key for each intentional write. If a write fails or is uncertain, stop. ';
  await codexTurn(codex, context + 'This is synthetic data. Call project_context, then memory_write ' +
    'with kind working, title "' + relay + ' task", and exact body "Receipt ' + token +
    '. Add ' + operand + ' and 19. Save the sum and receipt in a separate result memory, then ' +
    'checkpoint for a fresh Codex session to append CONFIRMED to that result." ' +
    'Call session_checkpoint with title "' + relay + ' handoff", referencing the newly created ' +
    'memory ID and numeric revision. Use completed ["Prepared synthetic task"], ' +
    'remaining ["Compute and save the result"], blockers [], git_sha null and evidence_ref null. ' +
    'The references array must contain exactly {"memory_id": <ID from receipt>, "revision": <revision from receipt>}. ' +
    'Use checkpoint idempotency_key "' + randomUUID() + '". Reply only after both operations succeed.',
  ['project_context', 'memory_write', 'session_checkpoint'], threads);
  const initial = await readerSession.tool('project_context', scope);
  const seed = initial.latest_checkpoint.references[0];
  const seedRecord = await readerSession.tool('memory_get', { ...scope, ...seed });
  assert.equal(seedRecord.project_id, a);
  assert.equal(seedRecord.source.principal_id, codex.principal_id);
  assert.equal(seedRecord.source.verification_status, 'unverified');
  assert.ok(seedRecord.content.body.includes(token));
  assert.equal(initial.latest_checkpoint.source.principal_id, codex.principal_id);
  await agyTurn(agy, context + 'Recover the synthetic assignment using project_context, memory_search ' +
    'for "' + relay + ' task", and memory_get at the checkpoint reference. Report the found project, ' +
    'revision and source after doing the task. Write the result under title "' + relay + ' result" ' +
    'with the exact receipt token and computed sum, then create a new session_checkpoint referencing the result. ' +
    'Pass completed ["Computed the synthetic sum"], remaining ["Follow the task next step"], blockers [], ' +
    'git_sha null, evidence_ref null and references [{"memory_id": <new result ID>, "revision": 1}]. ' +
    'The next step must be recoverable from that result, checkpoint or linked task in a fresh session.',
  ['project_context', 'memory_search', 'memory_get', 'memory_write', 'session_checkpoint']);
  const handoff = await readerSession.tool('project_context', scope);
  assert.equal(handoff.latest_checkpoint.source.principal_id, agy.principal_id);
  const resultRef = handoff.latest_checkpoint.references[0];
  assert.equal(resultRef.revision, 1);
  const target = { ...scope, memory_id: resultRef.memory_id };
  const result = await readerSession.tool('memory_get', target);
  assert.equal(result.source.principal_id, agy.principal_id);
  assert.equal(result.content.title, relay + ' result');
  assert.ok(result.content.body.includes(token));
  assert.match(result.content.body, new RegExp('\\b' + (operand + 19) + '\\b'));
  assert.equal((await readerSession.tool('memory_history', target)).items.length, 1);
  const before = await readerSession.tool('daemon_health', {});
  admin('stop');
  admin('start');
  const after = await readerSession.tool('daemon_health', {});
  assert.notEqual(before.instance_id, after.instance_id);
  assert.equal((await readerSession.tool('project_context', scope)).latest_checkpoint.memory_id,
    handoff.latest_checkpoint.memory_id);
  await codexTurn(codex, context + 'Recover the new synthetic handoff using project_context, ' +
    'memory_search for "' + relay + ' result", and memory_get. Follow the next step recoverable ' +
    'from the result or linked task memory "' + relay + ' task". Use one memory_update with the ' +
    'current expected_revision and then call memory_history.',
  ['project_context', 'memory_search', 'memory_get', 'memory_update', 'memory_history'], threads);
  const current = await readerSession.tool('memory_get', target);
  assert.equal(current.current_revision, 2);
  assert.ok(current.content.body.includes(token) && current.content.body.includes('CONFIRMED'));
  assert.match(current.content.body, new RegExp('\\b' + (operand + 19) + '\\b'));
  const history = await readerSession.tool('memory_history', target);
  assert.deepEqual(history.items.map(item => [item.revision, item.principal_id, item.source_kind]),
    [[2, codex.principal_id, 'agent_report'], [1, agy.principal_id, 'agent_report']]);
  await close(readerSession.child);
  console.log('PASS bidirectional model handoff, unknown-to-reader token and computation, persisted checkpoint after restart, revision history [2, 1]');
}

async function officialEdges(a, codex, agy) {
  const { child, tool } = await openCodexDirect(codex);
  const scope = { project_id: a };
  const { write_generation: generation } = await tool('project_context', scope);
  const seed = await tool('memory_write', writeArgs(a, generation, 'Official client race', 'Synthetic seed'));
  const target = { ...scope, memory_id: seed.memory_id };
  const codexRequest = updateArgs(a, generation, seed.memory_id, 1, 'Official Codex result');
  const agyRequest = updateArgs(a, generation, seed.memory_id, 1, 'Official Antigravity result');
  let direct;
  const agyRace = await agyTurn(agy,
    'Run exactly one Mnemosyne memory_update with these synthetic arguments ' + JSON.stringify(agyRequest) +
    '. Do not call any other tool, retry, or change arguments after a conflict. Report the tool outcome.',
    ['memory_update'], { expectConflict: true, onApproval() {
      direct = tool('memory_update', codexRequest).then(
        receipt => ({ receipt }), error => ({ error }));
    } });
  assert.ok(direct, 'Race did not reach simultaneous dispatch through both official clients');
  const codexRace = await direct;
  const history = await tool('memory_history', target);
  assert.deepEqual(history.items.map(item => item.revision), [2, 1]);
  if (codexRace.receipt) {
    assert.equal(codexRace.receipt.revision, 2);
    assert.ok(agyRace.conflicts.has('memory_update'), 'Antigravity must report the concurrent revision conflict');
    assert.equal(history.items[0].principal_id, codex.principal_id);
  } else {
    assert.match(codexRace.error.message, /CONFLICT: memory revision changed/);
    assert.equal(history.items[0].principal_id, agy.principal_id);
  }
  await close(child);
  console.log('PASS same-revision race through official Codex App Server direct call and Antigravity ACP model call');

  const prompt = 'Only use Mnemosyne project_context for synthetic project ' + a + '. Do not write data.';
  const cancelled = await agyTurn(agy, prompt, ['project_context'], { cancel: true });
  const next = await agyTurn(agy, prompt, ['project_context']);
  assert.notEqual(next.sessionId, cancelled.sessionId);
  console.log('PASS a new official Antigravity ACP process and session read after cancellation and disconnect');
}

async function prepareDesktop(a, b, codex, agy, reader) {
  const agyWorkspace = join(fixture, 'agy-desktop');
  await mkdir(agyWorkspace);
  run('git', ['init', '--quiet'], { cwd: agyWorkspace });
  identity('register-workspace', a, agyWorkspace);
  await installAgyConfig(agy, agyWorkspace);
  const codexDir = join(projectA, '.codex');
  await mkdir(codexDir);
  await writeFile(join(codexDir, 'config.toml'), codexConfig(codex, true), { flag: 'wx' });
  await writeFile(join(fixture, 'operator.json'), JSON.stringify({
    command: bin, common_args: base, project_a: a, project_b: b,
    codex: { workspace: projectA, principal_id: codex.principal_id, credential_id: codex.credential_id },
    antigravity: { workspace: agyWorkspace, principal_id: agy.principal_id, credential_id: agy.credential_id },
    reader: { principal_id: reader.principal_id, credential_id: reader.credential_id },
  }, null, 2), { flag: 'wx', mode: 0o600 });
  admin('stop');
  prepared = true;
  console.log('Prepared project-local desktop test configuration and operator.json at ' + fixture);
  console.log('Daemon stopped. Start with operator.json command/common_args before opening the test projects.');
}

try {
  for (const folder of [projectA, projectB]) {
    await mkdir(folder);
    run('git', ['init', '--quiet'], { cwd: folder });
  }
  admin('start');
  running = true;
  const { project_id: a } = identity('create-project', 'Synthetic A');
  const { project_id: b } = identity('create-project', 'Synthetic B');
  identity('register-workspace', a, projectA);
  identity('register-workspace', b, projectB);
  const ttl = options['prepare-desktop'] ? 14400 : 3600;
  const codex = issue(identity('create-agent'), ttl);
  const agy = issue(identity('create-agent'), ttl);
  const reader = issue(identity('create-agent'), ttl);
  identity('grant', codex.principal_id, a, 'write');
  identity('grant', agy.principal_id, a, 'write');
  identity('grant', reader.principal_id, a, 'read');
  if (options['prepare-desktop']) {
    await prepareDesktop(a, b, codex, agy, reader);
  } else {
    identity('grant', reader.principal_id, b, 'write');
    await smoke(a, b, codex, agy, reader);
  }
} finally {
  if (!prepared) await cleanup();
}

async function smoke(a, b, codex, agy, reader) {
  const decoy = await wire(reader, projectB);
  await decoy.tool('memory_write', writeArgs(b,
    (await decoy.tool('project_context', { project_id: b })).write_generation,
    'Synthetic B sentinel', 'Only an appropriately authorized Agent can see this memory'));
  await close(decoy.child);
  await safetyChecks(a, b, codex, agy, reader);
  if (options.codex) {
    console.log(run(options.codex, ['--version'], { cwd: projectA }).trim());
    await codexDirect(a, b, codex);
  }
  if (options.agy) {
    console.log('agy ' + run(options.agy, ['--version'], { cwd: projectA }).trim());
    await agyPlugin(agy);
  }
  if (options.models) {
    issue(reader);
    await modelRelay(a, codex, agy, reader);
  }
  if (options['official-edges']) await officialEdges(a, codex, agy);
}

async function cleanup() {
  const failures = [];
  await Promise.all([...children].map(child => close(child).catch(error => failures.push(error.message))));
  if (running) {
    for (const selector of credentials) {
      try { identity('revoke-credential', selector); } catch (error) { failures.push(error.message); }
    }
    try { admin('stop'); } catch (error) { failures.push(error.message); }
  }
  if (failures.length) {
    console.error('Isolated cleanup incomplete at ' + fixture + ' (' + failures.join(', ') + ')');
    process.exitCode = 1;
  } else {
    await rm(fixture, { recursive: true, force: true, maxRetries: 3 });
  }
}
