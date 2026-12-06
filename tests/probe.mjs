// Wire-level smoke test, with an optional model-free Codex App Server check.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { request } from 'node:http';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { createInterface } from 'node:readline';
import { parseArgs } from 'node:util';

const token = randomBytes(32).toString('hex');
const children = new Set();
const temporary = [];

function start(file, args, options = {}) {
  const child = spawn(file, args, { stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true, ...options });
  children.add(child);
  child.once('exit', () => children.delete(child));
  return child;
}

function deadline(promise, label, ms = 15000) {
  let timer;
  return Promise.race([promise, new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(label + ' timed out')), ms);
  })]).finally(() => clearTimeout(timer));
}

function build() {
  const result = spawnSync('cargo', ['build', '--locked', '-p', 'mnemosyne-probe', '--message-format=json'],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], timeout: 300000 });
  assert.equal(result.status, 0, 'cargo build failed');
  const messages = result.stdout.trim().split('\n').map(line => JSON.parse(line));
  return messages.find(m => m.target?.name === 'mnemosyne-probe' && m.executable).executable;
}

function sendHttp(url, { method = 'POST', body = undefined, headers = {}, includeAuth = true } = {}) {
  return deadline(new Promise((resolve, reject) => {
    const merged = {
      Accept: 'application/json, text/event-stream',
      ...(includeAuth ? { Authorization: 'Bearer ' + token } : {}),
      ...headers,
    };
    if (body !== undefined && !merged['Content-Type']) {
      merged['Content-Type'] = 'application/json';
    }
    const req = request(url, { method, agent: false, headers: merged }, res => {
      let data = '';
      res.setEncoding('utf8');
      res.on('data', chunk => { data += chunk; });
      res.on('error', reject);
      res.on('end', () => resolve({ status: res.statusCode, body: data }));
    });
    req.on('error', reject);
    req.setTimeout(6000, () => req.destroy(new Error('HTTP timeout')));
    if (body !== undefined) {
      req.end(typeof body === 'string' ? body : JSON.stringify(body));
    } else {
      req.end();
    }
  }), 'HTTP');
}

function post(url, message, headers = {}) {
  return sendHttp(url, { method: 'POST', body: JSON.stringify(message), headers });
}

const rpc = (id, method, params) => ({ jsonrpc: '2.0', id, method, params });

async function wireClient(url, name) {
  const init = await post(url, rpc(1, 'initialize', {
    protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name, version: '1' },
  }));
  assert.equal(init.status, 200);
  const version = JSON.parse(init.body).result.protocolVersion;
  assert.equal(version, '2025-11-25');
  const headers = { 'MCP-Protocol-Version': version };
  assert.equal((await post(url, { jsonrpc: '2.0', method: 'notifications/initialized' }, headers)).status, 202);
  const list = await post(url, rpc(2, 'tools/list', {}), headers);
  assert.deepEqual(JSON.parse(list.body).result.tools.map(t => t.name), ['probe_health']);
  const call = await post(url, rpc(3, 'tools/call', { name: 'probe_health', arguments: {} }), headers);
  const id = JSON.parse(call.body).result.content[0].text;
  assert.match(id, /^[a-f0-9-]{36}$/);
  return id;
}

function clientEnvironment() {
  const env = {};
  for (const key of ['PATH', 'SystemRoot', 'TEMP', 'TMP', 'LANG', 'TMPDIR']) {
    if (process.env[key]) env[key] = process.env[key];
  }
  return env;
}

function rpcClient(child, protocol = {}) {
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let id = 0;
  async function call(method, params) {
    child.stdin.write(JSON.stringify({ ...protocol, id: ++id, method, params }) + '\n');
    return deadline((async () => {
      for (;;) {
        const { done, value } = await lines.next();
        assert.ok(!done, 'Client closed stdio at ' + method);
        const message = JSON.parse(value);
        if (message.id !== id || message.method) continue;
        if (message.error) throw Object.assign(new Error(method + ': ' + message.error.message), { code: message.error.code });
        return message.result;
      }
    })(), method, 30000);
  }
  return call;
}

async function codex(file, url, expected) {
  const isolated = await mkdtemp(join(tmpdir(), 'mnemosyne-codex-'));
  temporary.push(isolated);
  const env = { ...clientEnvironment(), CODEX_HOME: isolated, MNEMOSYNE_PROBE_TOKEN: token };
  const child = start(file, ['app-server', '--stdio', '-c', 'mcp_servers.probe.url=' + JSON.stringify(url),
    '-c', 'mcp_servers.probe.bearer_token_env_var="MNEMOSYNE_PROBE_TOKEN"'], {
    env, cwd: isolated, stdio: ['pipe', 'pipe', 'ignore'],
  });
  const call = rpcClient(child);
  await call('initialize', { clientInfo: { name: 'mnemosyne-probe', version: '1' }, capabilities: { experimentalApi: true } });
  child.stdin.write('{"method":"initialized"}\n');
  const status = await call('mcpServerStatus/list', { serverName: 'probe', detail: 'toolsAndAuthOnly' });
  assert.ok(status.data.some(s => s.name === 'probe' && s.tools?.probe_health));
  console.log('PASS Codex App Server discovered probe_health');
  const { thread } = await call('thread/start', { cwd: isolated, ephemeral: true, sandbox: 'read-only' });
  const result = await call('mcpServer/tool/call', { threadId: thread.id, server: 'probe', tool: 'probe_health', arguments: {} });
  assert.equal(result.content[0].text, expected);
  console.log('PASS Codex App Server returned the reference instance UUID');
  const closed = once(child, 'close');
  child.stdin.end();
  await deadline(closed, 'Codex exit');
}

async function antigravity(file, url, serverEvents, { expected, runTurn = false } = {}) {
  const observed = once(serverEvents, 'line');
  const isolated = await mkdtemp(join(tmpdir(), 'mnemosyne-agy-'));
  temporary.push(isolated);
  const gemini = join(isolated, '.gemini');
  const workspace = join(isolated, 'workspace');
  await mkdir(workspace);
  const config = join(gemini, 'config');
  await mkdir(config, { recursive: true });
  const headers = { Authorization: 'Bearer ' + token, 'X-Mnemosyne-Probe-Receipt': '1' };
  await writeFile(join(config, 'mcp_config.json'), JSON.stringify({
    mcpServers: { probe: { serverUrl: url, headers } },
  }), { mode: 0o600 });
  const env = { ...clientEnvironment(), HOME: isolated, USERPROFILE: isolated,
    LOCALAPPDATA: isolated, APPDATA: isolated, XDG_CONFIG_HOME: isolated };
  const list = spawnSync(file, ['mcp', 'list'], {
    cwd: workspace, env, encoding: 'utf8', windowsHide: true, timeout: 15000,
  });
  assert.equal(list.status, 0, 'agy mcp list failed');
  assert.ok(list.stdout.includes(url), 'isolated agy config did not list the test endpoint');
  console.log('PASS agy listed the configured endpoint');
  // agy accepts directory names relative to its profile. Unique names also
  // isolate ACP state on platforms that resolve a profile through the OS.
  const profileName = basename(isolated);
  const acpArgs = ['acp', '--stdio', '--process-per-session', '--disable-telemetry',
    '--include-default-customizations=false'];
  const acpEnv = runTurn ? { ...process.env } : env;
  if (!runTurn) {
    acpArgs.push('--gemini-dir', profileName + '-gemini', '--app-data-dir', profileName + '-data');
  }
  const child = start(file, acpArgs, {
    cwd: workspace, env: acpEnv, stdio: ['pipe', 'pipe', 'ignore'],
  });
  const pending = new Map();
  const agentChunks = [];
  let toolCompleted = false;
  let nextId = 0;
  createInterface({ input: child.stdout }).on('line', line => {
    if (!line.trim()) return;
    const message = JSON.parse(line);
    if (message.id !== undefined && message.method === 'session/request_permission') {
      const options = message.params?.options || [];
      const isProbe = JSON.stringify(message.params).includes('probe_health');
      const allow = options.find(o => o.kind === 'allow_once');
      const deny = options.find(o => o.kind === 'reject_once') || options[options.length - 1];
      const optionId = (runTurn && isProbe && allow) ? allow.optionId : (deny?.optionId || 'deny');
      child.stdin.write(JSON.stringify({
        jsonrpc: '2.0', id: message.id, result: { outcome: { outcome: 'selected', optionId } },
      }) + '\n');
      return;
    }
    if (message.method === 'session/update') {
      const update = message.params?.update;
      if (update?.sessionUpdate === 'agent_message_chunk' && update.content?.text) {
        agentChunks.push(update.content.text);
      } else if (update?.sessionUpdate === 'tool_call_update'
          && update.name?.endsWith('probe_health') && update.status === 'completed') {
        toolCompleted = true;
      }
      return;
    }
    if (message.id !== undefined && pending.has(message.id)) {
      const { resolve, reject } = pending.get(message.id);
      pending.delete(message.id);
      if (message.error) reject(Object.assign(new Error(message.error.message), { code: message.error.code }));
      else resolve(message.result);
    }
  });
  function call(method, params, ms = 30000) {
    const id = ++nextId;
    return deadline(new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    }), method, ms);
  }
  const init = await call('initialize', { protocolVersion: 1, clientCapabilities: {} });
  assert.equal(init.protocolVersion, 1);
  assert.equal(init.agentCapabilities?.mcpCapabilities?.http, true);
  console.log('PASS agy negotiated ACP v1 and advertised HTTP MCP');
  const session = await call('session/new', { cwd: workspace, mcpServers: [{
    type: 'http', name: 'probe', url, headers: Object.entries(headers).map(([name, value]) => ({ name, value })),
  }] });
  console.log('PASS agy accepted the ACP session');
  const [event] = await deadline(observed, 'authenticated MCP request from agy', 15000);
  assert.equal(event, 'probe: authenticated request succeeded');
  if (runTurn) {
    await call('session/prompt', {
      sessionId: session.sessionId,
      prompt: [{
        type: 'text',
        text: 'Call the probe_health MCP tool from server "probe" once and reply with ONLY the exact UUID string it returns.',
      }],
    }, 90000);
    assert.ok(toolCompleted, 'agy ACP model turn did not complete probe_health tool call');
    assert.ok(agentChunks.join('').includes(expected), 'agy ACP reply did not contain the reference instance UUID');
    console.log('PASS agy ACP model turn invoked probe_health and returned the reference instance UUID');
  } else {
    console.log('PASS probe received an authenticated request from agy; tool invocation remains unverified');
  }
  const closed = once(child, 'close');
  child.stdin.end();
  await deadline(closed, 'agy exit').catch(() => {});
}

try {
  const server = start(build(), [], { env: { ...process.env, MNEMOSYNE_PROBE_TOKEN: token }, stdio: ['ignore', 'pipe', 'pipe'] });
  const serverEvents = createInterface({ input: server.stderr });
  const lines = createInterface({ input: server.stdout });
  const [url] = await deadline(once(lines, 'line'), 'probe startup');
  assert.match(url, /^http:\/\/127\.0\.0\.1:\d+\/mcp$/);
  const port = new URL(url).port;
  assert.equal((await sendHttp(url, { body: rpc(1, 'tools/list', {}), includeAuth: false })).status, 401);
  assert.equal((await sendHttp(url, {
    body: rpc(1, 'tools/list', {}),
    headers: { Authorization: ['Bearer ' + token, 'Bearer ' + token] },
  })).status, 401);
  for (const [headers, code] of [
    [{ Authorization: '' }, 401], [{ Authorization: 'Bearer wrong' }, 401],
    [{ Origin: 'https://example.invalid' }, 403], [{ Origin: 'null' }, 403],
    [{ Host: 'example.invalid' }, 403], [{ Host: 'localhost:' + port }, 403],
  ]) {
    assert.equal((await post(url, rpc(1, 'tools/list', {}), headers)).status, code);
  }
  assert.equal((await sendHttp(url, { method: 'GET' })).status, 405);
  assert.equal((await sendHttp(url, { method: 'DELETE' })).status, 405);
  assert.equal((await sendHttp(url.replace('/mcp', '/other'), { body: rpc(1, 'tools/list', {}) })).status, 404);
  assert.equal((await post(url, 'x'.repeat(16384))).status, 413);
  const [first, second] = await Promise.all(['wire-a', 'wire-b'].map(name => wireClient(url, name)));
  assert.equal(first, second);
  console.log('PASS two wire clients returned the same instance UUID; auth, Host, Origin, method and size checks passed');
  const { values } = parseArgs({ options: {
    codex: { type: 'string' },
    agy: { type: 'string' },
    'agy-turn': { type: 'boolean', default: false },
  } });
  if (values.codex) await codex(values.codex, url, first);
  if (values.agy) await antigravity(values.agy, url, serverEvents, { expected: first, runTurn: values['agy-turn'] });
} finally {
  await Promise.all([...children].map(child => {
    if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();
    const exited = once(child, 'close');
    child.kill();
    return deadline(exited, 'child shutdown');
  }));
  for (const dir of temporary) await rm(dir, { recursive: true, force: true, maxRetries: 3 });
}
