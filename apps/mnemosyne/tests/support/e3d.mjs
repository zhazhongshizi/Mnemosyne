// Called only by the isolated CLI fixture in e3b.mjs. No vendor process or account.
import {readFileSync, statSync, existsSync} from 'node:fs';
import {join} from 'node:path';
import {spawnSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {setTimeout as wait} from 'node:timers/promises';

export async function sharedReaders(f, {check, read, sha, id, wire, daily}) {
  const {d, w, client, expected, action, exe} = f;
  const other = client === 'codex' ? 'antigravity' : 'codex';
  const instance = read(join(f.rt, 'endpoint.json')).instance_id;
  const paths = {
    codex: join(w, '.codex/config.toml'),
    antigravity: join(w, '.agents/plugins/mnem-r/mcp_config.json'),
  };
  function config(kind) {
    const file = paths[kind];
    let packet;
    if (kind === 'codex') {
      const lines = readFileSync(file, 'utf8').split(/\r?\n/);
      const get = key => JSON.parse(lines.find(l => l.startsWith(key + ' = ')).slice(key.length + 3));
      packet = {command: get('command'), args: get('args')};
    } else {
      packet = read(file).mcpServers['mem-r'];
    }
    const {command, args} = packet;
    const sel = args.indexOf('--agent-credential');
    const mark = args.indexOf('--managed-client');
    check(sel > 0 && mark > 0 && args[mark + 1] === kind, 'missing managed argv');
    const credential = args[sel + 1];
    const principal = id('agent-issuance-status', credential).principal_id;
    check(principal && (kind === client ? principal === f.reader : principal !== f.reader), 'slot owner');
    const slot = join(d, 'agent-credentials', credential + '.token');
    const snapshot = [file, slot].map(p => [String(statSync(p, {bigint:true}).ino),sha(readFileSync(p))]);
    return {kind, command, args, sel, mark, principal, credential, slot, snapshot};
  }
  function rejects(config, args) {
    const out = spawnSync(config.command, args, {input:'', cwd:w, timeout:8000, windowsHide:true});
    check(!out.error && out.status > 0 && out.stdout.length === 0, 'unsafe bridge invocation accepted');
  }
  const a = config(client);
  const bridge = (c, body) => wire(c.command, c.args, body);
  const health = async call => check((await call('daemon_health',{})).instance_id === instance, 'instance changed');
  async function context(c, call) {
    const page = await call('project_list', {});
    check(page.items.length === 1 && page.next_after_project_id === null, 'unique discovery');
    const {project_id} = page.items[0];
    check(project_id === f.p, 'unexpected project');
    const ctx = await call('project_context', {project_id});
    check(ctx.principal_id === c.principal && ctx.agent_id && ctx.session_id && ctx.scope === 'read', 'wrong caller');
    return {ctx, project_id};
  }
  async function readSix(c, call) {
    await health(call);
    const {ctx, project_id} = await context(c, call);
    const ck = ctx.latest_checkpoint;
    const [ref] = ck.references;
    check(ck.memory_id === expected.k && ck.references.length === 1 &&
      ref.memory_id === expected.m && ref.revision === 1, 'checkpoint reference');
    const k = await call('memory_get', {project_id, memory_id:ck.memory_id});
    const m = await call('memory_get', {project_id, ...ref});
    for (const item of [k,m]) {
      check(item.source.principal_id === expected.a && item.source.source_kind === 'agent_report' &&
        item.source.verification_status === 'unverified' && item.current_revision === 1, 'attribution');
    }
    check(m.content.body === expected.content.body && m.content.title === expected.content.title, 'memory');
    const fields = JSON.parse(k.content.body);
    for (const [key,value] of Object.entries(expected.fields)) {
      check(JSON.stringify(fields[key]) === JSON.stringify(value), 'checkpoint body');
    }
    const hits = await call('memory_search', {project_id, query:'蓝莓星图'});
    check(hits.items.length === 1 && hits.items[0].memory_id === ref.memory_id, 'FTS');
    const list = await call('memory_list', {project_id});
    check(list.items.length === 2 && list.items.every(i => [m.memory_id,k.memory_id].includes(i.memory_id)), 'list');
    const history = await call('memory_history', {project_id, memory_id:ref.memory_id});
    check(history.items.length === 1 && history.items[0].principal_id === expected.a &&
      history.items[0].revision === 1, 'history');
    await call('project_context', {project_id:expected.q}, true);
    await call('memory_get', {project_id:expected.q, memory_id:ref.memory_id}, true);
    await call('project_check_write', {project_id}, true);
    await call('memory_write', {project_id,kind:'working',idempotency_key:'e3d-denied',
      content:{title:'denied',body:'denied'}}, true);
    await call('session_checkpoint', {project_id,idempotency_key:'e3d-ck-denied',
      title:'denied', ...expected.fields, references:[ref]}, true);
    return {digest:sha(JSON.stringify([ck,k,m,history])), who:[ctx.principal_id, ctx.agent_id, ctx.session_id]};
  }
  if (action === 'single') {
    check(!existsSync(paths[other]), 'removed configuration still installed');
    return bridge(a, call => readSix(a, call));
  }
  const b = config(other);
  check(a.credential !== b.credential && a.principal !== b.principal, 'shared identity');
  if (action === 'cleanup') {
    for (const c of [a,b]) {
      id('remove-grant',c.principal,f.p);
      id('revoke-credential',c.credential);
    }
    return {cleanup:true};
  }
  if (action === 'rotate') {
    rejects(a, a.args.with(a.sel + 1, b.credential));
    rejects(b, b.args.with(b.sel + 1, a.credential));
    rejects(a, a.args.toSpliced(a.mark, 2));
  }
  return bridge(a, async left => {
    const report = await bridge(b, async right => {
      // Both processes have initialized. Their first tool requests share the same
      // JSON-RPC ID and are both written before either reply is consumed.
      const [x,y] = await Promise.all([readSix(a,left),readSix(b,right)]);
      check(x.digest === y.digest && x.who.every((v,i) => v !== y.who[i]), 'crossed responses');
      if (action === 'revoke') {
        id('remove-grant',b.principal,f.p);
        await right('project_context',{project_id:f.p},'revoked');
        await context(a,left);
      }
      return {readers:2,tools:6,content:x.digest,identities:[x.who,y.who].map(v => sha(JSON.stringify(v)))};
    });
    await context(a,left); // other process has exited
    if (action === 'rotate') {
      const child = spawn(exe,['--json','daily','reissue','--client',other,'--confirm'],
        {windowsHide:true,stdio:['ignore','pipe','ignore']});
      const done = once(child,'exit');
      child.stdout.resume();
      try {
        for (let i=0;i<10 && child.exitCode===null;i++) {
          await context(a,left);
          await wait(20);
        }
        check((await Promise.race([done,wait(20000,null,{ref:false})]))?.[0]===0,'reissue failed');
      } finally {
        if (child.exitCode===null) { child.kill(); await done; }
      }
      const next = config(other);
      check(next.principal===b.principal && next.credential!==b.credential && !existsSync(b.slot),'wrong rotation');
      check(id('agent-issuance-status',b.credential).revoked_at_ms!=null,'old credential still live');
      rejects(b,b.args);
      const latest = await bridge(next, call => readSix(next, call));
      check(latest.digest===report.content && sha(JSON.stringify(latest.who))===report.identities[1], 'identity changed');
      daily('status');
    }
    check(JSON.stringify(a.snapshot)===JSON.stringify(config(client).snapshot),'peer slot or config changed');
    await context(a,left);
    return report;
  });
}
