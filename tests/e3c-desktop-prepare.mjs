// Consolidated manual Desktop acceptance helper for Phase 1D/1E E.3c.
//
// Strictly isolated synthetic fixtures ONLY. Never modifies global client configs,
// never accesses OS keychains or real user databases, never runs official clients
// automatically, and requires explicit `--confirm` for fixture creation/cleanup.
//
// Usage:
//   node tests/e3c-desktop-prepare.mjs prepare --bin <path-to-mnemosyne> --root <private-out-of-repo-dir> --confirm
//   node tests/e3c-desktop-prepare.mjs verify  --bin <path-to-mnemosyne> --root <private-out-of-repo-dir>
//   node tests/e3c-desktop-prepare.mjs cleanup --bin <path-to-mnemosyne> --root <private-out-of-repo-dir> --confirm

import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, rmSync, existsSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { parseArgs } from 'node:util';

const CLIENTS = ['codex', 'antigravity'];

function usage() {
  console.error(
    'Usage:\n' +
      '  node tests/e3c-desktop-prepare.mjs prepare --bin <mnemosyne> --root <isolated-dir> --confirm\n' +
      '  node tests/e3c-desktop-prepare.mjs verify  --bin <mnemosyne> --root <isolated-dir>\n' +
      '  node tests/e3c-desktop-prepare.mjs cleanup --bin <mnemosyne> --root <isolated-dir> --confirm\n',
  );
  process.exit(2);
}

const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: {
    bin: { type: 'string' },
    root: { type: 'string' },
    confirm: { type: 'boolean', default: false },
    ttl: { type: 'string', default: '3600' },
  },
});

const action = positionals[0];
if (!['prepare', 'verify', 'cleanup'].includes(action) || !values.bin || !values.root) {
  usage();
}
if ((action === 'prepare' || action === 'cleanup') && !values.confirm) {
  console.error(`Refusing to run '${action}' without explicit --confirm.`);
  process.exit(2);
}

const bin = resolve(values.bin);
const root = resolve(values.root);
const ttlSeconds = Number.parseInt(values.ttl, 10);
assert.ok(Number.isInteger(ttlSeconds) && ttlSeconds >= 60 && ttlSeconds <= 86400, 'invalid --ttl');

function isolatedEnv(homeDir) {
  const appBase = join(homeDir, 'Library', 'Application Support');
  const env = { ...process.env };
  delete env.MNEMOSYNE_AUTH_TOKEN;
  env.HOME = homeDir;
  env.USERPROFILE = homeDir;
  env.LOCALAPPDATA = appBase;
  env.XDG_DATA_HOME = appBase;
  env.APPDATA = homeDir;
  env.CODEX_HOME = join(homeDir, '.codex');
  return env;
}

function runJson(homeDir, args, stdinBytes = undefined) {
  const res = spawnSync(bin, args, {
    env: isolatedEnv(homeDir),
    input: stdinBytes,
    encoding: 'utf8',
    windowsHide: true,
    timeout: 20000,
  });
  return {
    status: res.status,
    stdout: res.stdout?.trim() ?? '',
    stderr: res.stderr?.trim() ?? '',
    json: res.stdout?.trim() ? JSON.parse(res.stdout.trim()) : null,
  };
}

function runGit(homeDir, cwd, args) {
  const res = spawnSync('git', args, {
    cwd,
    env: isolatedEnv(homeDir),
    encoding: 'utf8',
    windowsHide: true,
    timeout: 15000,
  });
  assert.equal(res.status, 0, `git ${args.join(' ')} failed: ${res.stderr}`);
}

function preparePrivateDir(dir) {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (process.platform === 'win32') {
    const user = process.env.USERNAME;
    assert.ok(user, 'USERNAME required on Windows');
    const ic = spawnSync('icacls', [dir, '/inheritance:r', '/grant:r', `${user}:(OI)(CI)F`, '/Q'], {
      encoding: 'utf8',
      windowsHide: true,
    });
    assert.equal(ic.status, 0, `icacls failed for ${dir}: ${ic.stderr}`);
  }
}

async function prepareOne(client) {
  const base = join(root, `fixture-${client}`);
  const homeDir = join(base, 'home');
  const appBase = join(homeDir, 'Library', 'Application Support');
  const dataDir = join(base, 'data');
  const runtimeDir = join(base, 'runtime');
  const workspaceDir = join(base, 'workspace');

  preparePrivateDir(base);
  preparePrivateDir(homeDir);
  preparePrivateDir(join(homeDir, 'Library'));
  preparePrivateDir(appBase);
  mkdirSync(workspaceDir, { recursive: true });

  runGit(homeDir, workspaceDir, ['init', '-q']);
  writeFileSync(
    join(workspaceDir, '.git', 'info', 'exclude'),
    '/.codex/config.toml\n/.agents/plugins/mnem-r/\n',
    'utf8',
  );

  // Start isolated file-backed daemon in background.
  const child = spawn(
    bin,
    ['--data-dir', dataDir, '--runtime-dir', runtimeDir, '--credential-backend', 'file', 'daemon'],
    {
      env: isolatedEnv(homeDir),
      stdio: 'ignore',
      detached: true,
      windowsHide: true,
    },
  );
  child.unref();

  // Wait for healthy daemon status.
  let instanceId = null;
  const deadline = Date.now() + 10000;
  while (Date.now() < deadline) {
    const st = runJson(homeDir, [
      '--json',
      '--data-dir',
      dataDir,
      '--runtime-dir',
      runtimeDir,
      '--credential-backend',
      'file',
      'status',
    ]);
    if (st.status === 0 && st.json?.instance_id) {
      instanceId = st.json.instance_id;
      break;
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  assert.ok(instanceId, `daemon did not become ready for ${client}`);

  const admin = (args) => {
    const r = runJson(homeDir, [
      '--data-dir',
      dataDir,
      '--runtime-dir',
      runtimeDir,
      '--credential-backend',
      'file',
      ...args,
    ]);
    assert.equal(r.status, 0, `${client} ${args.join(' ')} failed: ${r.stderr || r.stdout}`);
    return r.json;
  };

  const projectId = admin(['identity', 'create-project', `e3c-desktop-${client}`]).project_id;
  const workspaceId = admin(['identity', 'register-workspace', projectId, workspaceDir]).workspace_id;
  const principalId = admin(['identity', 'create-agent']).principal_id;
  const credId = admin([
    'identity',
    'issue-credential',
    principalId,
    '--ttl-seconds',
    String(ttlSeconds),
  ]).credential_id;
  admin(['identity', 'grant', principalId, projectId, 'read']);
  admin([
    'workspace-config',
    'apply',
    '--root',
    workspaceDir,
    '--project-id',
    projectId,
    '--workspace-id',
    workspaceId,
    '--client',
    client,
    '--role',
    'read',
    '--agent-credential',
    credId,
    '--idle-timeout-secs',
    '45',
    '--max-runtime-secs',
    '90',
    '--exit-on-auth-failure',
    '--confirm',
  ]);

  const query = JSON.stringify({
    version: 1,
    data_dir: dataDir,
    runtime_dir: runtimeDir,
    backend: 'file',
    expected_instance: instanceId,
    project_id: projectId,
    workspace_id: workspaceId,
    workspace_root: workspaceDir,
    principal_id: principalId,
  });
  const rem = runJson(homeDir, ['--json', 'daily', 'remember', '--stdin', '--confirm'], query);
  assert.equal(rem.status, 0, `daily remember failed for ${client}: ${rem.stdout}`);

  return {
    client,
    homeDir,
    dataDir,
    runtimeDir,
    workspaceDir,
    projectId,
    workspaceId,
    principalId,
    instanceId,
  };
}

function verifyOne(client) {
  const base = join(root, `fixture-${client}`);
  const homeDir = join(base, 'home');
  const st = runJson(homeDir, ['--json', 'daily', 'status']);
  return { client, exitCode: st.status, status: st.json };
}

function cleanupOne(client) {
  const base = join(root, `fixture-${client}`);
  const homeDir = join(base, 'home');
  const profilePath = join(
    homeDir,
    'Library',
    'Application Support',
    'mnemosyne-daily',
    'target-v1.json',
  );
  if (existsSync(profilePath)) {
    try {
      const profile = JSON.parse(readFileSync(profilePath, 'utf8'));
      const t = profile.target;
      runJson(homeDir, [
        '--data-dir',
        t.data_dir,
        '--runtime-dir',
        t.runtime_dir,
        '--credential-backend',
        'file',
        'stop',
        '--expect-instance',
        t.expected_instance,
      ]);
    } catch {
      // Best-effort graceful stop before removing synthetic fixture.
    }
  }
  rmSync(base, { recursive: true, force: true });
  return { client, removed: !existsSync(base) };
}

if (action === 'prepare') {
  preparePrivateDir(root);
  const fixtures = [];
  for (const client of CLIENTS) {
    fixtures.push(await prepareOne(client));
  }
  console.log(
    JSON.stringify(
      {
        action: 'prepare',
        fixtures,
        checklist: [
          '1. Open each workspaceDir in the corresponding Desktop client (Codex / Antigravity).',
          '2. Verify tool approval prompt: deny one read call, then approve one allowed read call.',
          '3. Run `mnemosyne --json daily reissue --confirm` with fixture isolated env, reload MCP or start a new session, verify old bridge rejected and new read works.',
          '4. Run `mnemosyne --json daily park --confirm` then `mnemosyne --json daily resume --confirm` (or `--reissue --confirm` after expiry).',
          '5. Run `node tests/e3c-desktop-prepare.mjs cleanup --bin <bin> --root <root> --confirm` when done.',
        ],
      },
      null,
      2,
    ),
  );
} else if (action === 'verify') {
  console.log(JSON.stringify({ action: 'verify', results: CLIENTS.map(verifyOne) }, null, 2));
} else if (action === 'cleanup') {
  console.log(JSON.stringify({ action: 'cleanup', results: CLIENTS.map(cleanupOne) }, null, 2));
}
