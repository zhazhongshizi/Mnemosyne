//! Workspace configuration is delivery, never an authorization source.
#[path = "../../../../plugins/workspace_config.rs"]
mod adapters;
pub(crate) mod install;
pub(crate) mod observe;
pub(crate) mod shared;

use clap::{Args, ValueEnum};
use mnemosyne_bridge::ControlClient;
use mnemosyne_platform::{
    CredentialPolicy, ResolvedPaths,
    paths::existing_explicit_paths,
    verify_private_dir,
    workspace::{CanonicalWorkspace, canonical_workspace, managed_key},
};
use mnemosyne_protocol::{
    CredentialBackendKind,
    identity::{
        AdminIdentityRequest as Admin, AgentIssuanceInfo, AgentIssuanceState, CredentialId,
        PrincipalId, ProjectId, WorkspaceInfo, WorkspaceLocation,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, &'static str>;
const PATH: &str = "expected trusted absolute native paths, data and runtime outside Git";
const ACCESS: &str = "workspace, credential, single-project grant or permit check failed";
const CONFLICT: &str = "configuration conflict; preserve local state and inspect manually";

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
enum Action {
    Preview,
    Apply,
    Export,
    Remove,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Client {
    Codex,
    Antigravity,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    Read,
    Write,
}

#[derive(Debug, Args)]
pub struct Options {
    #[command(flatten)]
    limits: super::BridgeLimits,
    #[arg(value_enum)]
    action: Action,
    /// Trusted native Git root (not a linked worktree).
    #[arg(long)]
    root: PathBuf,
    #[arg(long)]
    workspace_id: Uuid,
    #[arg(long)]
    project_id: Uuid,
    #[arg(long, value_enum)]
    client: Client,
    #[arg(long, value_enum, default_value_t = Role::Read)]
    role: Role,
    /// Existing empty private <data>/workspace-config-exports/mnem-r or mnem-w. Antigravity export only.
    #[arg(long)]
    export_dir: Option<PathBuf>,
    /// Public selector only; never supply a token. Not needed for removal.
    #[arg(long)]
    agent_credential: Option<String>,
    /// Confirm exclusive local maintenance with clients closed.
    #[arg(long)]
    confirm: bool,
}

fn local_dir(path: &Path) -> Result<CanonicalWorkspace> {
    let location = WorkspaceLocation {
        path: adapters::literal(path)?.into(),
        wsl: None,
    };
    let info = canonical_workspace(&location).map_err(|_| PATH)?;
    if managed_key(path, true).map_err(|_| PATH)? != info.object_key {
        return Err(PATH);
    }
    Ok(info)
}

fn private_root(path: &Path) -> Result<PathBuf> {
    let canonical = PathBuf::from(local_dir(path)?.path);
    verify_private_dir(&canonical).map_err(|_| PATH)?;
    for ancestor in canonical.ancestors() {
        if !matches!(fs::symlink_metadata(ancestor.join(".git")), Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            return Err(PATH);
        }
    }
    Ok(canonical)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Codex,
    Plugin,
    Export,
}

struct Target {
    source: PathBuf,
    source_key: String,
    delivery: Delivery,
    root: PathBuf,
    key: String,
    paths: ResolvedPaths,
    runtime: PathBuf,
}

impl Target {
    fn open(root: &Path, data: Option<&Path>, runtime: Option<&Path>) -> Result<Self> {
        let workspace = local_dir(root)?;
        let root = PathBuf::from(workspace.path);
        let data = private_root(data.ok_or(PATH)?)?;
        let runtime = private_root(
            &runtime
                .map(Path::to_owned)
                .unwrap_or_else(|| data.join("runtime")),
        )?;
        if root.starts_with(&data)
            || root.starts_with(&runtime)
            || data.starts_with(&root)
            || runtime.starts_with(&root)
        {
            return Err(PATH);
        }
        let paths = existing_explicit_paths(&data, &runtime).map_err(|_| PATH)?;
        Ok(Self {
            source: root.clone(),
            source_key: workspace.object_key.clone(),
            delivery: Delivery::Codex,
            root,
            key: workspace.object_key,
            paths,
            runtime,
        })
    }
}

impl Options {
    pub async fn run(
        self,
        data: Option<&Path>,
        runtime: Option<&Path>,
        policy: CredentialPolicy,
    ) -> Result<Value> {
        if self.action != Action::Preview && !self.confirm {
            return Err("preview first; close clients and use --confirm");
        }
        let mut t = Target::open(&self.root, data, runtime)?;
        match (self.client, self.action, &self.export_dir) {
            (Client::Codex, Action::Preview | Action::Apply | Action::Remove, None) => {}
            (Client::Antigravity, Action::Preview | Action::Apply | Action::Remove, None) => {
                t.delivery = Delivery::Plugin;
            }
            (Client::Antigravity, Action::Export | Action::Remove | Action::Preview, Some(dir)) => {
                let dir = private_root(dir)?;
                let base = private_root(&t.paths.data_dir.join("workspace-config-exports"))?;
                let name = if self.role == Role::Read {
                    "mnem-r"
                } else {
                    "mnem-w"
                };
                if dir != base.join(name)
                    || dir.starts_with(&t.runtime)
                    || t.runtime.starts_with(&dir)
                {
                    return Err(PATH);
                }
                t.key = managed_key(&dir, true).map_err(|_| PATH)?;
                t.root = dir;
                t.delivery = Delivery::Export;
            }
            _ => {
                return Err(
                    "use preview/apply/remove for workspaces; --export-dir only with Antigravity preview/export/remove",
                );
            }
        }
        let layout = adapters::layout(t.delivery, self.role);
        if self.action == Action::Remove {
            return install::remove(&self, &t, layout).await;
        }
        let cred = CredentialId(
            self.agent_credential
                .as_deref()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("--agent-credential selector required")?,
        );
        let (backend, expected) = match policy {
            CredentialPolicy::ProtectedFileOnly => {
                ("file", CredentialBackendKind::ProtectedSecretFile)
            }
            CredentialPolicy::OsKeyringOnly => ("os-keyring", CredentialBackendKind::OsKeyring),
            _ => return Err("set explicit --credential-backend file or os-keyring"),
        };
        let exe = env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|_| PATH)?;
        let idle = self.limits.idle_timeout_secs.map(|n| n.to_string());
        let total = self.limits.max_runtime_secs.map(|n| n.to_string());
        let packet_for = |exe: &str, data: &str, runtime: &str, selector: &str| {
            let mut args = vec![
                "--data-dir",
                data,
                "--runtime-dir",
                runtime,
                "--credential-backend",
                backend,
                "mcp",
                "--agent-credential",
                selector,
            ];
            if let Some(seconds) = &idle {
                args.extend(["--idle-timeout-secs", seconds]);
            }
            if let Some(seconds) = &total {
                args.extend(["--max-runtime-secs", seconds]);
            }
            if self.limits.exit_on_auth_failure {
                args.push("--exit-on-auth-failure");
            }
            adapters::render(self.client, self.role, exe, &args)
        };
        let packet = packet_for(
            adapters::literal(&exe)?,
            adapters::literal(&t.paths.data_dir)?,
            adapters::literal(&t.runtime)?,
            &cred.0.to_string(),
        )?;
        // Keep the private lock across preflight and the last authorization
        // check. No Git subprocess may delay publication after that check.
        let _guard = (self.action != Action::Preview)
            .then(|| install::lock(&t))
            .transpose()?;
        // A v2 installation is owned exclusively by daily. Reject it before
        // performing even the ordinary credential and grant probes.
        shared::require_legacy_or_absent(&t.paths.data_dir)?;
        let git = install::preflight(&t, layout).await;
        if self.action != Action::Preview {
            git?;
        }
        let principal = tokio::time::timeout(
            Duration::from_secs(15),
            self.authorize(&t, cred, policy, expected),
        )
        .await
        .map_err(|_| ACCESS)??;
        if self.action == Action::Preview {
            return Ok(
                json!({"action":"preview","client":self.client,"role":self.role,
                "relative_files":layout,"destination_preflight":git.is_ok() && install::destination(&self,&t,layout,&packet,principal).is_ok(),"workspace_install_supported":t.delivery!=Delivery::Export,
                "redacted_files":packet_for("<executable>", "<data>", "<runtime>", "<selector>")?}),
            );
        }
        install::apply(&self, &t, layout, &packet, principal)
    }

    async fn authorize(
        &self,
        t: &Target,
        cred: CredentialId,
        policy: CredentialPolicy,
        backend: CredentialBackendKind,
    ) -> Result<PrincipalId> {
        let c = ControlClient::new(t.paths.clone(), policy);
        let (endpoint, status) = c.status().await.map_err(|_| ACCESS)?;
        if endpoint.data_dir_id != t.paths.data_dir_id
            || endpoint.instance_id != status.instance_id
            || endpoint.credential_backend != backend
        {
            return Err(ACCESS);
        }
        let project = ProjectId(self.project_id);
        let binding: WorkspaceInfo = serde_json::from_value(
            c.identity(&Admin::LookupWorkspace {
                location: WorkspaceLocation {
                    path: adapters::literal(&t.source)?.into(),
                    wsl: None,
                },
            })
            .await
            .map_err(|_| ACCESS)?,
        )
        .map_err(|_| ACCESS)?;
        if binding.project_id != project
            || binding.workspace_id.0 != self.workspace_id
            || binding.environment != "native"
            || binding.canonical_path != adapters::literal(&t.source)?
        {
            return Err(ACCESS);
        }
        let info: AgentIssuanceInfo = serde_json::from_value(
            c.identity(&Admin::AgentIssuanceStatus {
                credential_id: cred,
            })
            .await
            .map_err(|_| ACCESS)?,
        )
        .map_err(|_| ACCESS)?;
        let principal = info.principal_id.ok_or(ACCESS)?;
        if info.credential_id != cred
            || info.state != AgentIssuanceState::Committed
            || info.revoked_at_ms.is_some()
            || info.credential_backend != Some(backend)
            || info.data_dir_id.is_some_and(|v| v != t.paths.data_dir_id)
            || !c
                .is_only_agent_project(status.instance_id, policy, cred, project)
                .await
                .map_err(|_| ACCESS)?
        {
            return Err(ACCESS);
        }
        let status = c
            .identity(&Admin::ProjectWriteProtectionStatus {
                project_id: project,
                principal_id: Some(principal),
                permit_id: None,
                issue_request_id: None,
            })
            .await
            .map_err(|_| ACCESS)?;
        if c.discover_endpoint().map_err(|_| ACCESS)? != endpoint
            || status["clock_unavailable"] != false
            || status["project_id"] != project.0.to_string()
        {
            return Err(ACCESS);
        }
        match self.role {
            Role::Read if status["grant"]["scope"] == "read" => Ok(principal),
            Role::Write
                if permit_matches(&status, principal, cred, info.expires_at_ms.ok_or(ACCESS)?) =>
            {
                Ok(principal)
            }
            _ => Err(ACCESS),
        }
    }
}

fn permit_matches(
    status: &Value,
    principal: PrincipalId,
    cred: CredentialId,
    credential_expiry: i64,
) -> bool {
    let p = &status["permit"];
    let (Some(issued), Some(expires), Some(deadline)) = (
        p["issued_at_ms"].as_i64(),
        p["expires_at_ms"].as_i64(),
        p["run_deadline_ms"].as_i64(),
    ) else {
        return false;
    };
    matches!(expires.checked_sub(issued), Some(1..=720_000))
        && expires <= deadline
        && expires <= credential_expiry
        && status["state"] == "protected"
        && status["grant"]["scope"] == "write"
        && p["state"] == "active"
        && p["project_id"] == status["project_id"]
        && p["credential_id"] == cred.0.to_string()
        && p["principal_id"] == principal.0.to_string()
        && p["auth_version"].is_i64()
        && p["auth_version"] == status["grant"]["auth_version"]
        && p["write_generation"].is_i64()
        && p["write_generation"] == status["write_generation"]
        && p["max_writes"] == 2
        && p["max_total_bytes"] == 12288
        && p["max_bytes_per_write"] == 8192
        && p["used_bytes"].as_u64().is_some_and(|n| n < 12288)
        && p["used_writes"].as_u64().is_some_and(|n| n < 2)
        && p["operations"].as_array().is_some_and(|ops| {
            ops.len() == 2
                && ["memory_write", "session_checkpoint"].iter().all(|name| {
                    ops.iter()
                        .any(|op| op["operation"] == *name && op["max_writes"] == 1)
                })
        })
}

pub(crate) fn compute_reader_delivery_binding(
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
    workspace_object_key: &str,
) -> Option<String> {
    use sha2::{Digest, Sha256};
    let input = mnemosyne_protocol::daily_reader::encode_delivery_binding_input(
        project_id,
        workspace_id,
        principal_id,
        workspace_object_key,
    )?;
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(&input) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Some(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InstalledReaderDetails {
    pub(crate) selector: Uuid,
    pub(crate) extra_args: Vec<String>,
    pub(crate) files: Vec<String>,
}

pub(crate) fn installed_reader_details(
    root: &Path,
    data: &Path,
    runtime: &Path,
    kind: mnemosyne_protocol::overview::OverviewClientKind,
) -> Option<InstalledReaderDetails> {
    use mnemosyne_platform::fs_sec::read_existing_workspace_private_file;
    use mnemosyne_protocol::overview::OverviewClientKind as K;
    let (client, delivery) = match kind {
        K::Codex => (Client::Codex, Delivery::Codex),
        K::Antigravity => (Client::Antigravity, Delivery::Plugin),
        _ => return None,
    };
    let files = adapters::layout(delivery, Role::Read)
        .iter()
        .map(|name| {
            let bytes = read_existing_workspace_private_file(&root.join(name), 16384).ok()?;
            String::from_utf8(bytes).ok()
        })
        .collect::<Option<Vec<_>>>()?;
    // Parsing selects only argv. The generated packet must subsequently match
    // every installed byte, including command, role, manifest and tool list.
    let first = files.first()?;
    let args: Vec<String> = match client {
        Client::Codex => {
            let raw = first.lines().nth(2)?.strip_prefix("args = ")?;
            serde_json::from_str(raw).ok()?
        }
        Client::Antigravity => {
            let config: Value = serde_json::from_str(first).ok()?;
            serde_json::from_value(config["mcpServers"]["mem-r"]["args"].clone()).ok()?
        }
    };
    let argv = args.iter().map(String::as_str).collect::<Vec<_>>();
    let [
        "--data-dir",
        d,
        "--runtime-dir",
        r,
        "--credential-backend",
        "file",
        "mcp",
        "--agent-credential",
        id,
        rest @ ..,
    ] = argv.as_slice()
    else {
        return None;
    };
    if *d != data.to_str()? || *r != runtime.to_str()? {
        return None;
    }
    let selector = Uuid::parse_str(id).ok()?;
    if selector.is_nil() || selector.to_string() != *id {
        return None;
    }
    let mut tail = rest;
    for flag in ["--idle-timeout-secs", "--max-runtime-secs"] {
        if let [name, value, more @ ..] = tail
            && *name == flag
        {
            let n = value.parse::<u64>().ok()?;
            if !(1..=86400).contains(&n) || n.to_string() != *value {
                return None;
            }
            tail = more;
        }
    }
    if !matches!(tail, [] | ["--exit-on-auth-failure"]) {
        return None;
    }
    let exe = env::current_exe().and_then(fs::canonicalize).ok()?;
    let rendered =
        adapters::render(client, Role::Read, adapters::literal(&exe).ok()?, &argv).ok()?;
    if rendered != files {
        return None;
    }
    Some(InstalledReaderDetails {
        selector,
        extra_args: rest.iter().map(|s| (*s).to_owned()).collect(),
        files,
    })
}

pub(crate) fn render_reader_files_for_selector(
    data: &Path,
    runtime: &Path,
    kind: mnemosyne_protocol::overview::OverviewClientKind,
    selector: Uuid,
    extra_args: &[String],
) -> Option<Vec<String>> {
    use mnemosyne_protocol::overview::OverviewClientKind as K;
    let client = match kind {
        K::Codex => Client::Codex,
        K::Antigravity => Client::Antigravity,
        _ => return None,
    };
    let exe = env::current_exe().and_then(fs::canonicalize).ok()?;
    let sel_str = selector.to_string();
    let mut argv: Vec<&str> = vec![
        "--data-dir",
        adapters::literal(data).ok()?,
        "--runtime-dir",
        adapters::literal(runtime).ok()?,
        "--credential-backend",
        "file",
        "mcp",
        "--agent-credential",
        &sel_str,
    ];
    for flag in extra_args {
        argv.push(flag.as_str());
    }
    adapters::render(client, Role::Read, adapters::literal(&exe).ok()?, &argv).ok()
}

pub(crate) fn installed_reader(
    root: &Path,
    data: &Path,
    runtime: &Path,
    kind: mnemosyne_protocol::overview::OverviewClientKind,
) -> Option<Uuid> {
    installed_reader_details(root, data, runtime, kind).map(|d| d.selector)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permit_delivery_obeys_effective_window_and_both_deadlines() {
        let principal = PrincipalId(Uuid::new_v4());
        let credential = CredentialId(Uuid::new_v4());
        let mut s = json!({"project_id":"p","state":"protected","grant":{"scope":"write","auth_version":1},"write_generation":1,
        "permit":{"project_id":"p","state":"active","principal_id":principal,"credential_id":credential,"auth_version":1,"write_generation":1,
        "issued_at_ms":100,"expires_at_ms":720100,"run_deadline_ms":720200,"max_writes":2,"max_total_bytes":12288,"max_bytes_per_write":8192,
        "used_bytes":0,"used_writes":0,"operations":[{"operation":"memory_write","max_writes":1},{"operation":"session_checkpoint","max_writes":1}]}});
        assert!(permit_matches(&s, principal, credential, 720100));
        assert!(!permit_matches(&s, principal, credential, 720099));
        s["permit"]["expires_at_ms"] = json!(720101);
        assert!(!permit_matches(&s, principal, credential, 720200));
        s["permit"]["expires_at_ms"] = json!(720100);
        s["permit"]["run_deadline_ms"] = json!(720099);
        assert!(!permit_matches(&s, principal, credential, 720200));
    }
}
