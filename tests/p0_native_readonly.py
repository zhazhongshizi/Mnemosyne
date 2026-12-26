"""Opt-in TUF synthetic P0 probe. No Desktop, default data directories, key enumeration or file fallback."""
import argparse
from contextlib import closing
import ctypes as ct
from ctypes import wintypes as wt
import hashlib
import json
import os
from pathlib import Path
import queue
import shutil
import sqlite3
import subprocess as sp
import sys
import tempfile
import threading
import time
import tomllib
import uuid


def need(ok, label):
    if not ok:
        raise RuntimeError(label)


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def native_present(name):
    # CredReadW: exact address only. Never dereference the returned credential/blob.
    api = ct.WinDLL("advapi32", use_last_error=True)
    read = api.CredReadW
    read.argtypes = [wt.LPCWSTR, wt.DWORD, wt.DWORD, ct.POINTER(ct.c_void_p)]
    read.restype = wt.BOOL
    api.CredFree.argtypes = [ct.c_void_p]
    addr = ct.c_void_p()
    if read(name, 1, 0, ct.byref(addr)):
        api.CredFree(addr)
        return True
    code = ct.get_last_error()
    need(code == 1168, f"cannot verify exact slot (Win32 {code})")
    return False


TABLES = ("memories", "memory_revisions", "memory_checkpoints", "memory_checkpoint_refs",
          "memory_write_receipts", "memory_audit_events", "protected_write_outcomes")


class Fixture:
    def __init__(self, binary):
        self.exe = str(binary.resolve(strict=True))
        self.root = Path(tempfile.mkdtemp(prefix="mnem-p0-native-")).resolve()
        self.root_id = self.root.stat().st_ino
        self.env = dict(os.environ)
        for key in list(self.env):
            if key.upper().startswith(("MNEMOSYNE_", "GIT_")):
                del self.env[key]
        self.w = self.root / "workspace"
        self.d = self.root / "data"
        self.r = self.root / "runtime"
        home = self.root / "home"
        for p in (self.root, home, self.d, self.r, self.w):
            p.mkdir(exist_ok=True)
            rc = sp.run(["icacls", str(p), "/inheritance:r", "/grant:r",
                         f"{os.environ['USERDOMAIN']}\\{os.environ['USERNAME']}:(OI)(CI)F", "/Q"],
                        capture_output=True)
            need(rc.returncode == 0, "private synthetic ACL")
        self.env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home),
                        LOCALAPPDATA=str(home), XDG_DATA_HOME=str(home),
                        CODEX_HOME=str(home / ".codex"), GIT_CONFIG_NOSYSTEM="1",
                        GIT_CONFIG_GLOBAL=os.devnull)
        canonical = "\\\\?\\" + str(self.d)
        self.key = digest(canonical.encode("utf-16-le"))
        self.admin_slot = "instance-" + self.key + ".mnemosyne-local-daemon"
        self.rt = self.r / self.key
        self.base = ["--data-dir", str(self.d), "--runtime-dir", str(self.r),
                     "--credential-backend", "os-keyring"]
        self.ids = []
        self.issued = {}
        self.daemon = None
        self.stop_attempted = False
        self.steps = []
        need(not native_present(self.admin_slot), "fresh native administrator namespace")
        need(sp.run(["git", "init", "-q", str(self.w)], env=self.env).returncode == 0, "git")
        self.exclude = self.w / ".git/info/exclude"
        with self.exclude.open("ab") as out:
            out.write(b"\n/.codex/config.toml\n/.agents/plugins/mnem-r/\n")
        self.userfile = self.w / "untouched.txt"
        self.userfile.write_bytes(b"keep this ordinary file")

    def cli(self, args, body=None, expect=True):
        result = sp.run([self.exe, "--json", *self.base, *args], cwd=self.w, env=self.env,
                        input=json.dumps(body).encode() if body is not None else b"",
                        capture_output=True, timeout=18)
        if not expect:
            return result
        need(result.returncode == 0, f"CLI {args[:2]} rc={result.returncode}")
        return json.loads(result.stdout)

    def identity(self, *args, body=None):
        return self.cli(["identity", *args], body)

    def boot(self):
        need(self.daemon is None or self.daemon.poll() is not None, "previous boot still active")
        self.stop_attempted = False
        need(not native_present(self.admin_slot), "admin slot already present before boot")
        self.daemon = sp.Popen([self.exe, *self.base, "daemon"], cwd=self.w, env=self.env,
                               stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        end = time.monotonic() + 16
        while time.monotonic() < end and self.daemon.poll() is None:
            if (self.rt / "endpoint.json").exists():
                ep = json.loads((self.rt / "endpoint.json").read_bytes())
                need(ep["pid"] == self.daemon.pid and ep["data_dir_id"] == self.key
                     and ep["credential_backend"] == "os_keyring", "isolated native endpoint")
                st = self.cli(["status"])
                need(st.get("status",{}).get("instance_id") == ep["instance_id"] and ep["instance_id"] not in self.ids,
                     "fresh authenticated instance")
                need(native_present(self.admin_slot), "native admin not found")
                self.ids.append(ep["instance_id"])
                return
            time.sleep(.1)
        raise RuntimeError("synthetic native daemon unavailable")

    def stop(self):
        need(not self.stop_attempted, "stop result unknown; do not replay")
        ep = json.loads((self.rt / "endpoint.json").read_bytes())
        need(ep["instance_id"] == self.ids[-1] and ep["pid"] == self.daemon.pid and
             self.cli(["status"])["status"]["instance_id"] == self.ids[-1], "wrong instance at stop")
        # From this point the control request may commit even if our acknowledgment is lost.
        self.stop_attempted = True
        result = self.cli(["token", "revoke"])
        need(result["instance_id"] == self.ids[-1] and self.daemon.wait(8) == 0, "graceful revoke-stop")
        receipt = json.loads((self.rt / "shutdown.json").read_bytes())
        need(not receipt["failures"] and receipt["instance_id"] == self.ids[-1] and
             not native_present(self.admin_slot) and not (self.rt / "endpoint.json").exists(), "clean stop")

    def stop_on_failure(self):
        if not self.daemon or self.daemon.poll() is not None or not self.ids:
            return
        if self.stop_attempted:
            print("Stop already dispatched; preserve evidence. No retry.", file=sys.stderr)
            return
        try:
            self.stop()
        except Exception:
            print("Exact child stop unverified; no fallback.", file=sys.stderr)

    def issue(self, principal):
        c = self.identity("issue-credential", principal, "--ttl-seconds", "900")["credential_id"]
        need(str(uuid.UUID(c)) == c and c not in self.issued, "selector not fresh")
        self.issued[c] = principal
        need(native_present(self.slot(c)), "native issued slot missing")
        return c

    def slot(self, c):
        need(c in self.issued and str(uuid.UUID(c)) == c, "unowned selector")
        return self.key + "-" + c + ".mnemosyne-local-agent"

    def revoke(self, c):
        info = self.identity("agent-issuance-status", c)
        need(info["credential_id"] == c and info["principal_id"] == self.issued[c] and
             info["credential_backend"] == "os_keyring" and info["revoked_at_ms"] is None and
             native_present(self.slot(c)), "issuer ownership")
        # PAL load_agent binds the actual secret to its selector. Refuse cleanup if the
        # exact slot was replaced, inaccessible or missing; not a compare-and-delete primitive.
        self.direct(c,[("project_list",{},None)])
        r = self.identity("revoke-credential", c)
        need(r["status"] == "revoked" and not native_present(self.slot(c)) and
             self.identity("agent-issuance-status", c)["revoked_at_ms"] is not None, "revoked and slot absent")

    def cfg(self, client, action, selector=None, ok=True):
        args = ["workspace-config", action, "--root", str(self.w), "--project-id", self.project,
                "--workspace-id", self.workspace, "--client", client, "--role", "read"]
        if selector: args += ["--agent-credential", selector]
        if action != "preview": args += ["--confirm"]
        return self.cli(args, expect=ok)

    def wire(self, command, args, calls):
        need(Path(command).samefile(self.exe), "wrong generated executable")
        credential = args[args.index("--agent-credential")+1]
        need(credential in self.issued, "unknown bridge credential")
        # Restrict subprocess even if generated config is corrupt.
        need(args == [*self.base, "mcp", "--agent-credential", credential] or
             len(args) == 9 and args[0] == "--data-dir" and Path(args[1]).samefile(self.d) and
             args[2] == "--runtime-dir" and Path(args[3]).samefile(self.r) and
             args[4:] == ["--credential-backend","os-keyring","mcp","--agent-credential",credential],
             "unexpected bridge arguments")
        proc = sp.Popen([command, *args], stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL,
                        cwd=self.w, env=self.env)
        lines = queue.Queue()
        def reader():
            for line in proc.stdout:
                lines.put(line)
            lines.put(None)
        thread = threading.Thread(target=reader, daemon=True)
        thread.start()
        def rpc(i, method, params):
            proc.stdin.write((json.dumps(dict(jsonrpc="2.0", id=i, method=method, params=params))+"\n").encode())
            proc.stdin.flush()
            line = lines.get(timeout=10)
            need(line, "bridge closed before reply")
            reply = json.loads(line)
            need(reply.get("id") == i, "wrong RPC id")
            return reply
        try:
            init = rpc(1, "initialize", dict(protocolVersion="2025-11-25", capabilities={},
                                             clientInfo=dict(name="p0-synthetic",version="1")))
            need(init.get("result",{}).get("protocolVersion") == "2025-11-25","initialize")
            results = []
            for i,(tool, arguments, error) in enumerate(calls, 2):
                v=rpc(i,"tools/call",dict(name=tool, arguments=arguments))
                if error:
                    need(error in v.get("error",{}).get("message",""), tool+" expected "+error)
                else:
                    need("result" in v and not v["result"].get("isError"),tool+" failed")
                    results.append(json.loads(v["result"]["content"][0]["text"]))
            return results
        finally:
            proc.stdin.close()
            try: need(proc.wait(6) == 0, "bridge did not exit cleanly")
            except sp.TimeoutExpired:
                proc.kill(); proc.wait(); raise
            proc.stdout.close(); thread.join(2)

    def direct(self,c,calls):
        return self.wire(self.exe,[*self.base,"mcp","--agent-credential",c],calls)

    def seed(self):
        self.project = self.identity("create-project","synthetic-P0")["project_id"]
        self.other = self.identity("create-project","negative-control")["project_id"]
        self.workspace = self.identity("register-workspace",self.project,str(self.w))["workspace_id"]
        writer = self.identity("create-agent")["principal_id"]
        self.identity("grant",writer,self.project,"write")
        self.identity("enable-project-write-protection",self.project,"--confirm")
        c = self.issue(writer)
        s=self.identity("project-write-protection-status",self.project,"--principal-id",writer)
        lease=self.identity("issue-project-write-permit",body=dict(
            project_id=self.project,principal_id=writer,credential_id=c,issue_request_id=str(uuid.uuid4()),
            expected_auth_version=s["grant"]["auth_version"], expected_write_generation=s["write_generation"],
            ttl_ms=60000,run_deadline_ms=s["last_accepted_ms"]+60000,max_writes=2,max_bytes_per_write=8192,
            max_total_bytes=12288,operations=[dict(operation=o,max_writes=1) for o in ("memory_write","session_checkpoint")]))
        self.sentinel = "synthetic-"+str(uuid.uuid4())
        self.mem=self.direct(c,[("memory_write",dict(project_id=self.project,kind="experience",idempotency_key="p0-m",
                                  content=dict(title="synthetic",body=self.sentinel)),None)])[0]["memory_id"]
        self.ck=self.direct(c,[("session_checkpoint",dict(project_id=self.project,idempotency_key="p0-k",title="seed",
                 completed=["seeded"],remaining=["read"],blockers=[],git_sha="a"*40,evidence_ref="synthetic:p0",
                 references=[dict(memory_id=self.mem,revision=1)]),None)])[0]["memory_id"]
        self.identity("revoke-project-write-permit",self.project,lease["permit_id"])
        self.identity("remove-grant",writer,self.project)
        self.revoke(c)

    def read(self, config, owner):
        cmd,args=config
        r=self.wire(cmd,args,[("project_list",{},None),("project_context",dict(project_id=self.project),None),
              ("project_context",dict(project_id=self.other),"FORBIDDEN"),
              ("memory_write",dict(project_id=self.project,kind="working",idempotency_key="p0-denied",
                                   content=dict(title="denied",body="denied")),"FORBIDDEN")])
        need([v["project_id"] for v in r[0]["items"]]==[self.project] and
             r[1]["principal_id"]==owner and r[1]["scope"]=="read","authorization")
        ck=r[1]["latest_checkpoint"]
        need(ck["memory_id"]==self.ck and len(ck["references"])==1 and ck["references"][0]["memory_id"]==self.mem,"blind checkpoint")
        mem=self.wire(cmd,args,[("memory_get",dict(project_id=self.project,**ck["references"][0]),None)])[0]
        need(mem["content"]["body"]==self.sentinel,"blind memory")

    def offline(self, expected):
        db=self.d/"mnemosyne.db"
        need(all(not Path(str(db)+s).exists() for s in ("-wal","-shm","-journal")), "active db")
        with closing(sqlite3.connect(db.as_uri()+"?mode=ro&immutable=1",uri=True)) as conn:
            rows=lambda t: sorted(repr(r) for r in conn.execute("SELECT * FROM "+t))
            hashes=[digest("\n".join(rows(t)).encode()) for t in TABLES]
            need([len(rows(t)) for t in TABLES]==[2,2,1,1,2,2,2],"seven table counts")
            val=lambda q:conn.execute(q).fetchone()[0]
            need(val("SELECT COUNT(*) FROM identity_agent_credentials WHERE revoked_at_ms IS NULL")==expected
                 and val("SELECT COUNT(*) FROM identity_project_grants WHERE scope = 'read'")==expected and
                 val("SELECT COUNT(*) FROM identity_project_grants")==expected and
                 val("SELECT COUNT(*) FROM identity_agent_credentials WHERE credential_kind != 'legacy'")==0 and
                 val("SELECT COUNT(*) FROM project_write_permits WHERE closed_reason IS NULL")==0 and
                 val("SELECT COUNT(*) FROM identity_agent_issuances WHERE state!='cleaned'")==0,"offline auth reconciliation")
            need(not list(conn.execute("PRAGMA foreign_key_check")) and val("PRAGMA quick_check")=="ok","integrity")
        return hashes

    def checks(self):
        self.boot(); self.seed()
        a,b=[self.identity("create-agent")["principal_id"] for _ in range(2)]
        need(a!=b,"different principals")
        for owner in (a,b): self.identity("grant",owner,self.project,"read")
        ca,cb=self.issue(a),self.issue(b)
        # Capture one authentic Antigravity packet, then intentionally uninstall it. v1 has ONE receipt.
        self.cfg("antigravity","apply",cb)
        plug=self.w/".agents/plugins/mnem-r/mcp_config.json"
        anti=json.loads(plug.read_bytes())["mcpServers"]["mem-r"]
        pair_b=(anti["command"],anti["args"])
        self.read(pair_b,b)
        self.cfg("antigravity","remove")
        self.cfg("codex","apply",ca)
        cfg=self.w/".codex/config.toml"
        stanza=next(iter(tomllib.loads(cfg.read_text(encoding="utf-8"))["mcp_servers"].values()))
        pair_a=(stanza["command"],stanza["args"])
        snap=(cfg.read_bytes(),self.exclude.read_bytes())
        need(self.cfg("codex","apply",ca)["action"]=="unchanged","idempotent install")
        other=self.cfg("antigravity","apply",cb,ok=False)
        need(other.returncode!=0 and not plug.exists() and (cfg.read_bytes(),self.exclude.read_bytes())==snap,
             "second v1 install must not replace first")
        self.read(pair_a,a); self.read(pair_b,b)
        self.stop()
        dbid=(self.d/"mnemosyne.db").stat().st_ino
        first=self.offline(2)
        self.steps.append("two distinct native ordinary readers, selected project only, first boot, v1 coexistence refused")
        self.boot()
        need((self.d/"mnemosyne.db").stat().st_ino==dbid and (cfg.read_bytes(),self.exclude.read_bytes())==snap,"reuse")
        self.read(pair_a,a); self.read(pair_b,b)
        self.revoke(cb)
        self.read(pair_a,a)
        next_c=self.issue(b)
        fresh=(self.exe,[*self.base,"mcp","--agent-credential",next_c])
        self.read(fresh,b); self.read(pair_a,a)
        self.identity("remove-grant",b,self.project)
        self.direct(next_c,[("project_context",dict(project_id=self.project),"FORBIDDEN")])
        self.read(pair_a,a)
        self.revoke(next_c)
        self.identity("remove-grant",a,self.project)
        self.revoke(ca)
        self.cfg("codex","remove")
        self.stop()
        need(first==self.offline(0) and not cfg.exists() and not plug.exists() and
             not (self.d/"workspace-config-v1.json").exists() and
             self.userfile.read_bytes()==b"keep this ordinary file" and self.exclude.read_bytes()==snap[1] and
             all(not native_present(self.slot(c)) for c in self.issued),"final accounting")
        self.steps.append("second boot same DB/config, B-only ordinary reissue/revocation, 7 stable business tables, all exact slots absent")

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin",required=True,type=Path)
    p.add_argument("--confirm-native-synthetic",action="store_true")
    a=p.parse_args()
    need(os.name=="nt" and a.confirm_native_synthetic,"explicit Windows synthetic keychain opt-in required")
    f=Fixture(a.bin)
    try:
        f.checks()
    except Exception:
        # Stop only the authenticated child we created. Never retry a write/revocation,
        # sweep native slots or remove evidence after a failure.
        f.stop_on_failure()
        print("FAIL: retained this private synthetic fixture for reconciliation:", f.root, file=sys.stderr)
        raise
    need(f.root.parent == Path(tempfile.gettempdir()).resolve() and
         f.root.name.startswith("mnem-p0-native-") and f.root.resolve() == f.root and
         f.root.stat().st_ino == f.root_id and not f.root.is_junction(), "cleanup root changed")
    shutil.rmtree(f.root)
    print(json.dumps(dict(result="PASS",backend="Windows Credential Manager",scope="ordinary read / stdio",
                          boots=len(f.ids),issued_synthetic_agent_slots=len(f.issued),notes=f.steps)))

if __name__=="__main__":
    main()
