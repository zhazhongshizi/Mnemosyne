import {spawnSync,spawn} from 'node:child_process';
import {createInterface} from 'node:readline';
import {copyFileSync,readFileSync,existsSync,readdirSync,statSync} from 'node:fs';
import {join} from 'node:path';
import {randomUUID,createHash} from 'node:crypto';
import {once} from 'node:events';
import {DatabaseSync} from 'node:sqlite';
import {setTimeout as wait} from 'node:timers/promises';
const f=JSON.parse(readFileSync(0,'utf8'));
const {exe,d,r,p,w,client}=f;
const sha=x=>createHash('sha256').update(x).digest('hex');
const check=(v,msg)=>{if(!v)throw Error(msg)};
const read=x=>JSON.parse(readFileSync(x));
const base=['--data-dir',d,'--runtime-dir',r,'--credential-backend','file'];
function run(args,obj){
 const out=spawnSync(exe,['--json',...args],{input:obj?JSON.stringify(obj):'',timeout:22000,windowsHide:true});
 if(out.status!==0)throw Error('CLI '+(args[0]==='daily'?args[1]:args[7])+' rc='+out.status+' '+(JSON.parse(out.stdout).reason??'unknown'));
 return JSON.parse(out.stdout);
}
const id=(...args)=>run([...base,'identity',...args]);
const daily=(...args)=>run(['daily',...args]);
async function wire(command,args,body){
 check(['dev','ino'].every(k=>statSync(command,{bigint:true})[k]===statSync(exe,{bigint:true})[k]),'wrong executable');
 const proc=spawn(command,args,{cwd:w,windowsHide:true,stdio:['pipe','pipe','ignore']});
 const ended=once(proc,'exit');
 const lines=createInterface({input:proc.stdout})[Symbol.asyncIterator]();
 let i=0;
 async function rpc(method,params){
  proc.stdin.write(JSON.stringify({jsonrpc:'2.0',id:++i,method,params})+'\n');
  const line=await Promise.race([lines.next(),wait(7000,null,{ref:false})]);
  check(line?.value,'bridge response '+i);
  const v=JSON.parse(line.value);check(v.id===i,'rpc id');return v;
 }
 try{
  const init=await rpc('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'e3b-synthetic',version:'1'}});
  check(init.result?.protocolVersion==='2025-11-25','initialize');
  return await body(async(name,arguments_,deny=false)=>{
   const res=await rpc('tools/call',{name,arguments:arguments_});
   if(deny==='revoked'){check(res.error?.message?.includes('UNAUTHENTICATED'),name+' expected revoked');return}
   if(deny){check(res.error?.message?.includes('FORBIDDEN'),name+' expected FORBIDDEN');return}
   check(!res.error&&!res.result?.isError,name+' unexpected rejection');
   return JSON.parse(res.result.content[0].text);
  });
 }finally{proc.stdin.end();check((await Promise.race([ended,wait(7000,null,{ref:false})]))?.[0]===0,'bridge exit')}
}
async function seed(){
 const q=id('create-project','isolated-control').project_id;
 const a=id('create-agent').principal_id;
 id('grant',a,p,'write');id('enable-project-write-protection',p,'--confirm');
 const c=id('issue-credential',a,'--ttl-seconds','600').credential_id;
 const s=id('project-write-protection-status',p,'--principal-id',a);
 const permit=run([...base,'identity','issue-project-write-permit'],{project_id:p,principal_id:a,credential_id:c,issue_request_id:randomUUID(),expected_auth_version:s.grant.auth_version,expected_write_generation:s.write_generation,ttl_ms:60000,run_deadline_ms:s.last_accepted_ms+60000,max_writes:2,max_bytes_per_write:8192,max_total_bytes:12288,operations:['memory_write','session_checkpoint'].map(operation=>({operation,max_writes:1}))});
 const content={title:'合成经验',body:'蓝莓星图 '+randomUUID()};
 const fields={completed:['已核对样例 '+randomUUID()],remaining:['检查空输入'],blockers:['未验证空输入'],git_sha:'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'};
 const refs=await wire(exe,[...base,'mcp','--agent-credential',c],async call=>{
  const m=await call('memory_write',{project_id:p,kind:'experience',idempotency_key:'seed-e3b',content});
  const k=await call('session_checkpoint',{project_id:p,idempotency_key:'checkpoint-e3b',title:'合成交接',...fields,evidence_ref:'synthetic:e3b',references:[{memory_id:m.memory_id,revision:1}]});
  check(m.revision===1&&k.revision===1,'seed revisions');return {m:m.memory_id,k:k.memory_id};
 });
 id('revoke-project-write-permit',p,permit.permit_id);id('remove-grant',a,p);id('revoke-credential',c);
 return {q,a,content,fields,...refs};
}
function offline(n,final,readers=1){
 const dbfile=join(d,'mnemosyne.db');
 check(!existsSync(join(f.rt,'endpoint.json'))&&['-wal','-shm','-journal'].every(x=>!existsSync(dbfile+x)),'not offline');
 check(read(join(f.rt,'shutdown.json')).failures.length===0,'shutdown');
 const copy=join(process.env.HOME,'offline-audit-'+n+'.db');
 copyFileSync(dbfile,copy,1);
 check(sha(readFileSync(copy))===sha(readFileSync(dbfile)),'offline audit copy');
 const db=new DatabaseSync(copy,{readOnly:true});
 try{
 const rows=sql=>db.prepare(sql).all();
 const count=sql=>rows('SELECT count(*) AS n FROM '+sql)[0].n;
 const boots=rows('SELECT instance_id,recovered_stale_instance FROM daemon_lifecycle_ledger ORDER BY boot_seq');
 check(boots.length===n&&boots.every((b,i)=>b.instance_id===ids[i]&&b.recovered_stale_instance===null),'boot continuity');
 check(rows('PRAGMA foreign_key_check').length===0,'foreign keys');
 const tables={memories:2,memory_revisions:2,memory_checkpoints:1,memory_checkpoint_refs:1,memory_write_receipts:2,memory_audit_events:2,protected_write_outcomes:2};
 for(const [t,k] of Object.entries(tables))check(count(t)===k,'count '+t);
 check(count('project_write_permits WHERE closed_reason IS NULL')===0,'open permit');
 check(count('identity_agent_credentials WHERE revoked_at_ms IS NULL')===(final?0:readers),'credentials');
 check(count('identity_project_grants')===(final?0:readers),'grants');
 if(readers===2){
  check(count("identity_agent_credentials WHERE revoked_at_ms IS NULL AND credential_kind='scoped_reader'")===(final?0:2),'scoped members');
  check(count("identity_project_grants WHERE scope<>'read'")===0,'unexpected grant');
  check(count("identity_agent_issuances WHERE state<>'cleaned'")===0,'pending issuance');
  check(count('identity_workspaces')===1,'shared workspace');
 }
 if(!final)check(rows('SELECT * FROM identity_project_grants')[0].scope==='read','scope');
 const digest=ts=>sha(JSON.stringify(ts.map(t=>rows('SELECT * FROM '+t).map(x=>JSON.stringify(x)).sort())));
 const business=digest(Object.keys(tables));
 const identity=digest(['identity_agent_credentials','identity_project_grants','identity_workspaces','identity_projects']);
 if(readers===2)return {business,identity};
 if(n===1){prior=business;authz=identity}
 check(prior===business&&(final||authz===identity),'row drift');
 }finally{db.close();check(!existsSync(dbfile+'-wal')&&!existsSync(dbfile+'-shm'),'audit generated sidecars')}
}
const ids=[];let prior,authz,baseline;
async function main(){
 if(f.seed)return seed();
 if(f.mode==='shared'){
  if(f.action==='audit'){
   ids.push(...f.expected.instances);
   return offline(ids.length,false,2);
  }
  const {sharedReaders}=await import('./e3d.mjs');
  return sharedReaders(f,{check,read,sha,id,wire,daily});
 }
 // Reconciliation parks A in Rust. The normal loop starts with A still running.
 const normal=f.mode==='normal';
 if(!normal){
  ids.push(f.instance);
  if(f.mode==='audit'){offline(1,false);return {prior,authz}}
  check(f.mode==='read','driver mode');
  ({prior,authz}=f.audit);
 }
 const {q,a,content,fields,m,k}=f.expected;
 const profile=()=>read(join(f.dir,'target-v1.json'));
 const before=profile();
 const slot=join(d,'agent-credentials',f.credential+'.token');
 const paths=[slot,join(d,'workspace-config-v1.json'),join(w,'.git/info/exclude'),... (client==='codex'?[join(w,'.codex/config.toml')]:['mcp_config.json','plugin.json'].map(x=>join(w,'.agents/plugins/mnem-r',x)))];
 const snap=()=>paths.map(x=>sha(readFileSync(x))).join();
 const original=snap(),key=()=>statSync(join(d,'mnemosyne.db'),{bigint:true}).ino;
 const dbkey=key();let prev;
 for(let n=normal?1:2;n<=3;n++){
  const current=profile(),instance=current.target.expected_instance;
  const ep=read(join(f.rt,'endpoint.json'));
  check(instance===ep.instance_id&&!ids.includes(instance)&&(n>1||instance===f.instance),'instance');
  ids.push(instance);current.target.expected_instance=before.target.expected_instance;
  check(JSON.stringify(current)===JSON.stringify(before)&&dbkey===key()&&snap()===original,'binding/config');
  const token=sha(readFileSync(join(f.rt,'auth.token')));check(token!==prev,'admin rotation');prev=token;
  check(daily('status').result==='observed','status');
  let config;
  if(client==='codex'){
   const lines=readFileSync(paths[3],'utf8').split(/\r?\n/);
   const get=k=>JSON.parse(lines.find(l=>l.startsWith(k+' = ')).slice(k.length+3));
   config={command:get('command'),args:get('args')};
  }else config=read(paths[3]).mcpServers['mem-r'];
  await wire(config.command,config.args,async call=>{
   const page=await call('project_list',{});
   check(page.items.length===1&&page.items[0].project_id===p&&page.next_after_project_id===null,'discovery');
   const project_id=page.items[0].project_id;
   const ctx=await call('project_context',{project_id});
   check(ctx.scope==='read'&&ctx.principal_id===f.reader,'reader identity');
   const ck=ctx.latest_checkpoint,ref=ck.references[0];
   check(ck.memory_id===k&&ck.references.length===1&&ref.memory_id===m&&ref.revision===1,'checkpoint');
   const checkpoint=await call('memory_get',{project_id,memory_id:ck.memory_id});
   const memory=await call('memory_get',{project_id,...ref});
   for(const record of [checkpoint,memory])check(record.project_id===p&&record.source.principal_id===a&&record.source.source_kind==='agent_report'&&record.source.verification_status==='unverified'&&record.current_revision===1,'provenance');
   check(memory.memory_id===m&&memory.kind==='experience'&&memory.content.body===content.body&&memory.content.title===content.title,'memory');
   check(checkpoint.memory_id===k&&checkpoint.content.title==='合成交接'&&checkpoint.content.evidence_ref==='synthetic:e3b','K evidence');
   const body=JSON.parse(checkpoint.content.body);
   for(const field of Object.keys(fields))check(JSON.stringify(body[field])===JSON.stringify(fields[field]),'K '+field);
   const digest=sha(JSON.stringify([ctx.latest_checkpoint,checkpoint,memory]));
   if(!baseline)baseline=digest;
   check(digest===baseline,'record equality');
   const hits=await call('memory_search',{project_id,query:'蓝莓星图'});
   check(hits.items.length===1&&hits.items[0].memory_id===m,'search');
   if(n===2){
    await call('project_context',{project_id:q},true);
    await call('project_check_write',{project_id},true);
    await call('memory_write',{project_id,kind:'working',idempotency_key:'denied-e3b',content:{title:'blocked',body:'blocked'}},true);
   }
   const list=await call('memory_list',{project_id});
   check(list.items.length===2&&list.items.every(i=>[m,k].includes(i.memory_id)&&i.revision===1),'record set');
  });
  console.error(client,'generation',n,'configuration argv, discovery, checkpoint, memory, FTS, scope PASS');
  if(n===3){
   // A sampled read grant does not survive revocation. Health still authenticates.
   id('remove-grant',f.reader,p);
   await wire(config.command,config.args,async call=>{
    check((await call('daemon_health',{})).instance_id===instance,'active after grant removal');
    await call('project_context',{project_id:p},true);
   });
   console.error(client,'health accepted after grant removal, project read denied PASS');
   break;
  }
  const park=daily('park','--confirm');
  check(park.reason==='verified'&&park.shutdown==='clean'&&park.handoff==='matched','park');
  check(daily('parked').reason==='observed'&&snap()===original,'parked');
  offline(n,false);
  const res=daily('resume','--confirm');
  check(res.result==='ready'&&res.reason==='verified'&&res.binding==='switched'&&['parked-v1.json','resume-pending-v1.json'].every(x=>!existsSync(join(f.dir,x))),'resume');
  console.error(client,'cycle',n,'park, parked, ledger, business rows, resume PASS');
 }
 id('revoke-credential',f.credential);
 check(run([...base,'workspace-config','remove','--root',w,'--project-id',p,'--workspace-id',f.ws,'--client',client,'--role','read','--agent-credential',f.credential,'--confirm']).action==='removed','remove');
 run([...base,'stop','--expect-instance',ids[2]]);
 for(let j=0;j<100&&(!existsSync(join(f.rt,'shutdown.json'))||existsSync(join(f.rt,'endpoint.json')));j++)await wait(50);
 offline(3,true);
 check(!existsSync(join(d,'workspace-config-v1.json'))&&paths.slice(3).every(x=>!existsSync(x))&&!readdirSync(join(d,'agent-credentials')).some(x=>x.endsWith('.token')),'residual');
 return {generations:3,cycles:2,negative:4,records:2,cleanup:true};
}
try{console.log(JSON.stringify(await main()))}catch(e){console.error(e.message.slice(0,90),e.stack.split('\n').slice(1,4).map(x=>x.match(/:(\d+):\d+\)?$/)?.[1]));process.exitCode=1}
