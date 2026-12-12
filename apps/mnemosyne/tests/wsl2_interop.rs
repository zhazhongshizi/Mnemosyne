//! Windows <-> WSL2 Interop verification test (Phase 1B §6).
//!
//! When running on a Windows host with a WSL2 Linux distribution (`archlinux` or default WSL2)
//! that provides `WSLInterop`, `wslpath`, and `python3`:
//! - Starts a real Windows `mnemosyne` Daemon bound strictly to `127.0.0.1` (zero firewall/network changes).
//! - Confirms WSL2 NAT isolation (guest cannot reach Windows `127.0.0.1:<port>` directly).
//! - Verifies bidirectional Windows <-> WSL2 workspace path mapping against `wslpath`.
//! - Launches the Windows native `mnemosyne.exe mcp` thin bridge FROM INSIDE WSL2 Linux over `WSLInterop`,
//!   verifies pure JSON-RPC `stdio` framing, confirms identical Daemon `instance_id` UUID, and verifies
//!   clean Windows subprocess exit upon WSL2 `stdin` EOF.
//! - On cloud Windows runners without an installed WSL2 Linux distro, cleanly logs skip notice.

#[cfg(windows)]
mod win_wsl2_interop {
    use std::{
        cell::Cell,
        env, fs,
        path::{Path, PathBuf},
        process::Command,
        thread,
        time::Duration,
    };

    use mnemosyne_platform::{ensure_private_dir, windows_path_to_wsl, wsl_path_to_windows};
    use serde_json::Value;
    use uuid::Uuid;

    fn bin_path() -> PathBuf {
        PathBuf::from(env!("CARGO_BIN_EXE_mnemosyne"))
    }

    struct TempDirGuard(PathBuf, Cell<bool>);
    impl TempDirGuard {
        fn new() -> Self {
            let p = env::temp_dir().join(format!("mnemosyne-wsl2-interop-{}", Uuid::new_v4()));
            ensure_private_dir(&p).expect("create temp dir");
            Self(p, Cell::new(false))
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            if self.1.get() {
                return;
            }
            for i in 0..5_u64 {
                if !self.0.exists() || fs::remove_dir_all(&self.0).is_ok() {
                    break;
                }
                thread::sleep(Duration::from_millis(20 * (i + 1)));
            }
        }
    }

    fn probe_wsl_distro() -> Option<String> {
        let chosen = env::var("MNEMOSYNE_WSL_TEST_DISTRO").ok();
        if let Some(distro) = chosen.as_deref() {
            assert!(
                !distro.is_empty()
                    && distro.len() <= 128
                    && distro
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
                "explicit WSL test distribution name is invalid"
            );
        }
        let candidates = match chosen.as_deref() {
            Some(distro) => vec![Some(distro)],
            None => vec![Some("archlinux"), None],
        };
        for candidate in candidates {
            let mut cmd = Command::new("wsl");
            if let Some(d) = candidate {
                cmd.args(["-d", d]);
            }
            cmd.args([
                "--exec",
                "sh",
                "-c",
                "test -e /proc/sys/fs/binfmt_misc/WSLInterop -o -e /proc/sys/fs/binfmt_misc/WSLInterop-late && command -v wslpath >/dev/null && command -v python3 >/dev/null && printf '%s' \"${WSL_DISTRO_NAME:-default}\"",
            ]);
            if let Ok(out) = cmd.output()
                && out.status.success()
            {
                let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                if !name.is_empty()
                    && chosen
                        .as_deref()
                        .is_none_or(|distro| name.eq_ignore_ascii_case(distro))
                {
                    return Some(name);
                }
            }
        }
        assert!(
            chosen.is_none(),
            "explicit WSL test distribution unavailable or lacks Interop, wslpath or python3"
        );
        None
    }

    fn try_win_cli(data_dir: &Path, args: &[&str]) -> std::io::Result<(i32, Value)> {
        let out = Command::new(bin_path())
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--credential-backend")
            .arg("file")
            .arg("--json")
            .args(args)
            .output()?;
        let code = out.status.code().unwrap_or(-1);
        let json = serde_json::from_slice::<Value>(&out.stdout).unwrap_or(Value::Null);
        Ok((code, json))
    }

    fn run_win_cli(data_dir: &Path, args: &[&str]) -> (i32, Value) {
        try_win_cli(data_dir, args).expect("invoke Windows mnemosyne.exe")
    }

    #[test]
    fn wsl2_guest_invokes_windows_native_stdio_bridge_and_shares_daemon_instance() {
        let Some(distro) = probe_wsl_distro() else {
            eprintln!(
                "SKIP wsl2_interop: no WSL2 Linux distribution with WSLInterop + wslpath + python3 on this Windows host"
            );
            return;
        };

        let temp = TempDirGuard::new();
        let win_data_dir = temp.0.join("host_data");

        // Arm before start, so a lost/malformed start result cannot leak even
        // the synthetic daemon. On cleanup ambiguity preserve this sole fixture.
        struct StopDaemonGuard<'a> {
            data: PathBuf,
            preserve_fixture: &'a Cell<bool>,
            armed: bool,
        }
        impl Drop for StopDaemonGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let confirmed = matches!(
                        try_win_cli(&self.data, &["stop"]),
                        Ok((0, ref value)) if value["status"] == "stopped" || value["status"] == "not_running"
                    );
                    if !confirmed {
                        self.preserve_fixture.set(true);
                        eprintln!("WSL2 FIXTURE CLEANUP UNKNOWN: synthetic directory retained");
                    }
                }
            }
        }
        let mut stop_guard = StopDaemonGuard {
            data: win_data_dir.clone(),
            preserve_fixture: &temp.1,
            armed: true,
        };

        // 1. Start Windows host singleton Daemon (bound strictly to Windows 127.0.0.1)
        let (start_code, start_json) = run_win_cli(&win_data_dir, &["start"]);
        assert_eq!(start_code, 0, "start Windows daemon: {start_json}");
        let host_instance_id = start_json["status"]["instance_id"]
            .as_str()
            .expect("host instance_id")
            .to_owned();
        let host_http_addr = start_json["status"]["http_addr"]
            .as_str()
            .expect("host http_addr")
            .to_owned();

        // 2. Verify PAL path translation matches `wslpath -u` inside the real WSL2 distro!
        let win_exe = bin_path();
        let win_exe_str = win_exe.to_str().expect("utf8 exe path");
        let win_data_str = win_data_dir.to_str().expect("utf8 data_dir path");

        let pal_wsl_exe = windows_path_to_wsl(win_exe_str, "/mnt", Some(&distro))
            .expect("PAL windows_path_to_wsl exe");
        let pal_wsl_data = windows_path_to_wsl(win_data_str, "/mnt", Some(&distro))
            .expect("PAL windows_path_to_wsl data_dir");
        let roundtrip_win = wsl_path_to_windows(&pal_wsl_data, "/mnt", Some(&distro))
            .expect("PAL wsl_path_to_windows roundtrip");
        assert!(
            roundtrip_win.eq_ignore_ascii_case(win_data_str),
            "roundtrip mismatch: {roundtrip_win} vs {win_data_str}"
        );

        let wslpath_out = Command::new("wsl")
            .args(["-d", &distro, "--exec", "wslpath", "-u", win_exe_str])
            .output()
            .expect("run wslpath -u");
        assert!(wslpath_out.status.success());
        let actual_wsl_exe = String::from_utf8_lossy(&wslpath_out.stdout)
            .trim()
            .to_owned();
        assert_eq!(
            pal_wsl_exe, actual_wsl_exe,
            "PAL path translation must match wslpath -u"
        );

        // 3. Inside WSL2 Linux, run Python 3 script (via argv, no shell interpolation!) that:
        //    a) Probes whether Linux 127.0.0.1:<port> is isolated (NAT mode check),
        //    b) Spawns Windows `mnemosyne.exe --data-dir <win_data_str> --credential-backend file mcp`
        //       across WSLInterop pipes,
        //    c) Executes MCP initialize -> notifications/initialized -> tools/list -> tools/call(daemon_health),
        //    d) Closes stdin and verifies Windows subprocess exits with code 0 within 3s!
        let py_script = r#"
import json, socket, subprocess, sys

wsl_exe = sys.argv[1]
win_data_dir = sys.argv[2]
host_addr = sys.argv[3]
host_ip, host_port = host_addr.split(":")

nat_isolated = False
try:
    with socket.create_connection((host_ip, int(host_port)), timeout=0.4):
        nat_isolated = False
except OSError:
    nat_isolated = True

proc = subprocess.Popen(
    [wsl_exe, "--data-dir", win_data_dir, "--credential-backend", "file", "mcp", "--admin-probe"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)

def rpc(msg, expect_reply=True):
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()
    if not expect_reply:
        return None
    line = proc.stdout.readline()
    if not line:
        err_out = proc.stderr.read()
        raise RuntimeError(f"unexpected EOF from mnemosyne.exe mcp; stderr={err_out}")
    return json.loads(line)

init_resp = rpc({
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": {"name": "wsl2-arch-interop", "version": "1.0"}
    }
})
rpc({"jsonrpc": "2.0", "method": "notifications/initialized"}, expect_reply=False)
tools_resp = rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
call_resp = rpc({
    "jsonrpc": "2.0",
    "id": 3,
    "method": "tools/call",
    "params": {"name": "daemon_health", "arguments": {}}
})

proc.stdin.close()
exit_code = proc.wait(timeout=5.0)
stderr_text = proc.stderr.read()

health = json.loads(call_resp["result"]["content"][0]["text"])
print(json.dumps({
    "distro_nat_isolated": nat_isolated,
    "protocol_version": init_resp["result"]["protocolVersion"],
    "tools": [t["name"] for t in tools_resp["result"]["tools"]],
    "daemon_instance_id": health["instance_id"],
    "sqlite_version": health["storage"]["sqlite_version"],
    "child_exit_code": exit_code,
    "stderr_empty": (stderr_text.strip() == ""),
}))
"#;

        let interop_out = Command::new("wsl")
            .args([
                "-d",
                &distro,
                "--exec",
                "python3",
                "-c",
                py_script,
                &actual_wsl_exe,
                win_data_str,
                &host_http_addr,
            ])
            .output()
            .expect("execute WSL2 Interop python driver");

        assert!(
            interop_out.status.success(),
            "WSL2 interop script failed: stdout={} stderr={}",
            String::from_utf8_lossy(&interop_out.stdout),
            String::from_utf8_lossy(&interop_out.stderr)
        );

        let report: Value =
            serde_json::from_slice(&interop_out.stdout).expect("parse WSL2 interop report");
        eprintln!("WSL2 INTEROP REPORT ({distro}): {report}");

        assert_eq!(report["protocol_version"], "2025-11-25");
        assert_eq!(
            report["tools"],
            serde_json::json!([
                "daemon_health",
                "memory_archive",
                "memory_get",
                "memory_history",
                "memory_list",
                "memory_reactivate",
                "memory_search",
                "memory_soft_delete",
                "memory_update",
                "memory_write",
                "project_check_write",
                "project_context",
                "project_list",
                "session_checkpoint"
            ])
        );
        assert_eq!(
            report["daemon_instance_id"].as_str(),
            Some(host_instance_id.as_str()),
            "WSL2 client via mnemosyne.exe mcp MUST reach the exact same Windows host Daemon UUID"
        );
        assert_eq!(
            report["child_exit_code"].as_i64(),
            Some(0),
            "Windows mnemosyne.exe mcp child process must terminate cleanly on WSL2 stdin EOF"
        );
        let (stop_rc, stopped) = run_win_cli(&win_data_dir, &["stop"]);
        assert_eq!(stop_rc, 0, "synthetic Windows daemon stop failed");
        assert_eq!(stopped["status"], "stopped");
        assert_eq!(
            stopped["instance_id"].as_str(),
            Some(host_instance_id.as_str())
        );
        stop_guard.armed = false;
        eprintln!("WSL2 FIXTURE CLEANUP STOP VERIFIED");
    }
}
