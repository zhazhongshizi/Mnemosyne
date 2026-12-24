use super::*;
use mnemosyne_platform::{
    ensure_private_dir, read_private_file_checked, verify_private_file, write_private_file_atomic,
};
use sha2::{Digest, Sha256};
use std::{
    io::{ErrorKind, Read},
    process::Stdio,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const GIT: &str =
    "need ordinary Git root, untracked targets and exact local .git/info/exclude rules";
const BLOCK: &str = "local transaction incomplete; retain exclusions and inspect before retrying";
pub(super) const RECORD: &str = "workspace-config-v1.json";

pub(super) fn absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path),Err(e) if e.kind()==ErrorKind::NotFound)
}
pub(super) fn digest(bytes: &[u8]) -> String {
    {
        use std::fmt::Write;
        let mut s = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            let _ = write!(s, "{byte:02x}");
        }
        s
    }
}

async fn git_bounded(root: &Path, args: &[&str], budget: Duration) -> Result<Vec<u8>> {
    if budget.is_zero() {
        return Err(GIT);
    }
    let mut cmd = Command::new("git");
    cmd.current_dir(root).env_clear();
    for var in ["PATH", "SystemRoot", "TEMP", "TMP", "TMPDIR"] {
        if let Some(value) = env::var_os(var) {
            cmd.env(var, value);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    timeout(budget, async {
        let mut child = cmd.spawn().map_err(|_| GIT)?;
        let mut data = Vec::new();
        child
            .stdout
            .take()
            .ok_or(GIT)?
            .take(4097)
            .read_to_end(&mut data)
            .await
            .map_err(|_| GIT)?;
        if data.len() > 4096 || !child.wait().await.map_err(|_| GIT)?.success() {
            return Err(GIT);
        }
        Ok(data)
    })
    .await
    .map_err(|_| GIT)?
}

fn only_entries(dir: &Path, allowed: &[&str]) -> Result<()> {
    // A directory cannot contain duplicate names, so we visit at most N + 1 entries.
    for entry in fs::read_dir(dir).map_err(|_| PATH)? {
        let name = entry.map_err(|_| PATH)?.file_name();
        if !allowed.iter().any(|s| name == *s) {
            return Err(CONFLICT);
        }
    }
    Ok(())
}

fn plugin_dir(t: &Target, files: &[&str]) -> Result<PathBuf> {
    Ok(t.root.join(files[0].rsplit_once('/').ok_or(PATH)?.0))
}

fn verify_plugin_slot_at(root: &Path, files: &[&str]) -> Result<()> {
    let plugin = root.join(files[0].rsplit_once('/').ok_or(PATH)?.0);
    let slots = plugin.parent().ok_or(PATH)?;
    // check-ignore uses our literal spelling. A case-insensitive filesystem
    // might still enumerate a different spelling to an ordinary git add.
    let agents = root.join(".agents");
    for (parent, child) in [(root, ".agents"), (agents.as_path(), "plugins")] {
        if !absent(&parent.join(child))
            && !fs::read_dir(parent)
                .map_err(|_| PATH)?
                .take(4096)
                .any(|e| e.is_ok_and(|e| e.file_name() == child))
        {
            return Err(CONFLICT);
        }
    }
    if !absent(&agents.join("mcp_config.json")) {
        return Err(CONFLICT);
    }
    if !absent(slots) {
        only_entries(
            slots,
            &[plugin.file_name().and_then(|v| v.to_str()).ok_or(PATH)?],
        )?;
    }
    if !absent(&plugin) {
        only_entries(&plugin, &["mcp_config.json", "plugin.json"])?;
    }
    Ok(())
}

fn verify_workspace_dirs_inner(
    root: &Path,
    root_key: &str,
    source: &Path,
    source_key: &str,
    delivery: Delivery,
    files: &[&str],
) -> Result<()> {
    if managed_key(root, true).map_err(|_| PATH)? != root_key {
        return Err(PATH);
    }
    if managed_key(source, true).map_err(|_| PATH)? != source_key {
        return Err(PATH);
    }
    if delivery == Delivery::Export {
        private_root(root)?;
        return only_entries(root, files);
    }
    for ancestor in root.ancestors().skip(1) {
        if !absent(&ancestor.join(".git")) {
            return Err(GIT);
        }
    }
    // Keep project delivery away from known global configuration locations.
    let home = env::home_dir()
        .ok_or(PATH)?
        .canonicalize()
        .map_err(|_| PATH)?;
    if home == root
        || (delivery == Delivery::Plugin
            && [".gemini", ".agents"]
                .iter()
                .any(|dir| root.starts_with(home.join(dir))))
    {
        return Err(PATH);
    }
    if let Some(config) = env::var_os("CODEX_HOME") {
        let config = PathBuf::from(config);
        if !config.is_absolute() {
            return Err(PATH);
        }
        let global = if absent(&config) {
            config
                .parent()
                .ok_or(PATH)?
                .canonicalize()
                .map_err(|_| PATH)?
                .join(config.file_name().ok_or(PATH)?)
        } else {
            config.canonicalize().map_err(|_| PATH)?
        };
        if global.starts_with(root) || root.starts_with(&global) {
            return Err(PATH);
        }
    }
    managed_key(&root.join(".git"), true).map_err(|_| GIT)?;
    managed_key(&root.join(".git/info/exclude"), false).map_err(|_| GIT)?;
    if !absent(&root.join(".git/commondir")) {
        return Err(GIT);
    }
    for name in files {
        let parent = Path::new(name).parent().ok_or(PATH)?;
        for ancestor in parent.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            let dir = root.join(ancestor);
            if !absent(&dir) {
                managed_key(&dir, true).map_err(|_| PATH)?;
                if !absent(&dir.join(".git")) {
                    return Err(GIT);
                }
            }
        }
    }
    if delivery == Delivery::Plugin {
        verify_plugin_slot_at(root, files)?;
    }
    Ok(())
}

fn verify_dirs(t: &Target, files: &[&str]) -> Result<()> {
    verify_workspace_dirs_inner(&t.root, &t.key, &t.source, &t.source_key, t.delivery, files)
}

async fn preflight_git_inner(
    root: &Path,
    delivery: Delivery,
    files: &[&str],
    deadline: Option<tokio::time::Instant>,
) -> Result<()> {
    let budget = || -> Result<Duration> {
        match deadline {
            Some(dl) => dl
                .checked_duration_since(tokio::time::Instant::now())
                .filter(|d| !d.is_zero())
                .map(|d| d.min(Duration::from_secs(3)))
                .ok_or(GIT),
            None => Ok(Duration::from_secs(3)),
        }
    };
    if git_bounded(
        root,
        &[
            "rev-parse",
            "--is-inside-work-tree",
            "--show-prefix",
            "--git-dir",
        ],
        budget()?,
    )
    .await?
        != b"true\n\n.git\n"
    {
        return Err(GIT);
    }
    if delivery == Delivery::Plugin {
        // Check the whole exclusive namespace, not just two files. A tracked
        // file or gitlink at an ancestor may be absent in the working tree.
        for specs in [
            [":(icase,literal).agents", ":(icase,exclude,glob).agents/**"],
            [
                ":(icase,literal).agents/plugins",
                ":(icase,literal).agents/mcp_config.json",
            ],
        ] {
            if !git_bounded(
                root,
                &["ls-files", "--cached", "-z", "--", specs[0], specs[1]],
                budget()?,
            )
            .await?
            .is_empty()
            {
                return Err(GIT);
            }
        }
    }
    for name in files {
        let pattern = if delivery == Delivery::Plugin {
            format!("/{}/", name.rsplit_once('/').ok_or(PATH)?.0)
        } else {
            let spec = format!(":(icase,literal){name}");
            if !git_bounded(
                root,
                &["ls-files", "--cached", "-z", "--", &spec],
                budget()?,
            )
            .await?
            .is_empty()
            {
                return Err(GIT);
            }
            format!("/{name}")
        };
        // All managed relative paths are fixed ASCII literals. -z would
        // require --stdin, so insist on the exact single verbose result.
        let out = git_bounded(root, &["check-ignore", "-v", "--", name], budget()?).await?;
        let line = std::str::from_utf8(&out)
            .map_err(|_| GIT)?
            .strip_prefix(".git/info/exclude:")
            .and_then(|s| s.strip_suffix(&format!(":{pattern}\t{name}\n")))
            .ok_or(GIT)?;
        if line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) {
            return Err(GIT);
        }
    }
    Ok(())
}

pub(super) async fn preflight(t: &Target, files: &[&str]) -> Result<()> {
    verify_dirs(t, files)?;
    if t.delivery == Delivery::Export {
        return Ok(());
    }
    preflight_git_inner(&t.root, t.delivery, files, None).await
}

/// Strictly read-only directory and plugin-slot verification for a workspace-installed
/// read-only delivery (`Codex` or `Antigravity`). Never creates locks or edits files.
pub(crate) fn verify_readonly_installed_dirs(
    workspace_root: &Path,
    workspace_object_key: &str,
    client: mnemosyne_protocol::overview::OverviewClientKind,
) -> Result<()> {
    let delivery = match client {
        mnemosyne_protocol::overview::OverviewClientKind::Codex => Delivery::Codex,
        mnemosyne_protocol::overview::OverviewClientKind::Antigravity => Delivery::Plugin,
        mnemosyne_protocol::overview::OverviewClientKind::Unknown => return Err(CONFLICT),
    };
    let files = adapters::layout(delivery, Role::Read);
    verify_workspace_dirs_inner(
        workspace_root,
        workspace_object_key,
        workspace_root,
        workspace_object_key,
        delivery,
        files,
    )
}

/// Strictly read-only Git local-exclude, untracked, and exclusive-slot verification bounded by
/// `deadline`. Never creates locks or modifies repository files.
pub(crate) async fn verify_readonly_installed_git_before(
    workspace_root: &Path,
    workspace_object_key: &str,
    client: mnemosyne_protocol::overview::OverviewClientKind,
    deadline: tokio::time::Instant,
) -> Result<()> {
    let delivery = match client {
        mnemosyne_protocol::overview::OverviewClientKind::Codex => Delivery::Codex,
        mnemosyne_protocol::overview::OverviewClientKind::Antigravity => Delivery::Plugin,
        mnemosyne_protocol::overview::OverviewClientKind::Unknown => return Err(CONFLICT),
    };
    let files = adapters::layout(delivery, Role::Read);
    verify_workspace_dirs_inner(
        workspace_root,
        workspace_object_key,
        workspace_root,
        workspace_object_key,
        delivery,
        files,
    )?;
    preflight_git_inner(workspace_root, delivery, files, Some(deadline)).await?;
    verify_workspace_dirs_inner(
        workspace_root,
        workspace_object_key,
        workspace_root,
        workspace_object_key,
        delivery,
        files,
    )
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub(super) client: Client,
    pub(super) role: Role,
    pub(super) project: Uuid,
    pub(super) workspace: Uuid,
    pub(super) source_key: String,
    pub(super) root_key: String,
    pub(super) parent_key: String,
    pub(super) principal_hash: String,
    pub(super) files: Vec<(String, String)>,
}

fn record(t: &Target) -> Result<Option<Receipt>> {
    let path = t.paths.data_dir.join(RECORD);
    if absent(&path) {
        return Ok(None);
    }
    let bytes = read_private_file_checked(&path, 4096).map_err(|_| CONFLICT)?;
    Ok(Some(serde_json::from_slice(&bytes).map_err(|_| CONFLICT)?))
}

pub(super) fn lock(t: &Target) -> Result<fs::File> {
    let lock = mnemosyne_platform::fs_sec::open_configuration_lock(&t.paths.data_dir)
        .map_err(|_| "local configuration lock unavailable")?;
    lock.try_lock()
        .map_err(|_| "local configuration lock busy")?;
    Ok(lock)
}

fn identity(path: &Path) -> Result<(String, String)> {
    let key = managed_key(path, false).map_err(|_| CONFLICT)?;
    verify_private_file(path).map_err(|_| CONFLICT)?;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| CONFLICT)?
        .take(16385)
        .read_to_end(&mut bytes)
        .map_err(|_| CONFLICT)?;
    if bytes.len() > 16384 || managed_key(path, false).map_err(|_| CONFLICT)? != key {
        return Err(CONFLICT);
    }
    Ok((key, digest(&bytes)))
}

fn match_owner(o: &Options, t: &Target, files: &[&str], r: &Receipt) -> Result<()> {
    if r.client != o.client
        || r.role != o.role
        || r.workspace != o.workspace_id
        || r.project != o.project_id
        || r.source_key != t.source_key
        || r.root_key != t.key
        || r.files.len() != files.len()
        || managed_key(t.root.join(files[0]).parent().ok_or(PATH)?, true).map_err(|_| CONFLICT)?
            != r.parent_key
    {
        return Err(CONFLICT);
    }
    for (name, expected) in files.iter().zip(&r.files) {
        if identity(&t.root.join(name))? != *expected {
            return Err(CONFLICT);
        }
    }
    Ok(())
}

pub(super) async fn remove(o: &Options, t: &Target, files: &[&str]) -> Result<Value> {
    let _guard = lock(t)?;
    preflight(t, files).await?;
    let Some(r) = record(t)? else {
        if files.iter().all(|p| absent(&t.root.join(p)))
            && (t.delivery != Delivery::Plugin || absent(&plugin_dir(t, files)?))
        {
            return Ok(json!({"action":"absent"}));
        }
        return Err(CONFLICT);
    };
    match_owner(o, t, files, &r)?;
    rollback(t, files, &r, files.len())?;
    Ok(json!({"action":"removed","revoked":false}))
}

// Only unlink entries whose identity, parent and bytes still match our
// pre-published receipt. Never traverse or recursively remove user trees.
fn rollback(t: &Target, files: &[&str], r: &Receipt, count: usize) -> Result<()> {
    for i in (0..count).rev() {
        let target = t.root.join(files[i]);
        if managed_key(target.parent().ok_or(PATH)?, true).map_err(|_| BLOCK)? != r.parent_key
            || identity(&target).map_err(|_| BLOCK)? != r.files[i]
        {
            return Err(BLOCK);
        }
        fs::remove_file(target).map_err(|_| BLOCK)?;
    }
    if t.delivery == Delivery::Plugin {
        // Never delete an existing or competing directory entry. Only our own
        // newly created, still-identical and now-empty leaf may be removed.
        let plugin = plugin_dir(t, files)?;
        if managed_key(&plugin, true).map_err(|_| BLOCK)? != r.parent_key {
            return Err(BLOCK);
        }
        fs::remove_dir(&plugin).map_err(|_| BLOCK)?;
    }
    if record(t)?.as_ref() != Some(r) {
        return Err(BLOCK);
    }
    fs::remove_file(t.paths.data_dir.join(RECORD)).map_err(|_| BLOCK)
}

pub(super) fn destination(
    o: &Options,
    t: &Target,
    files: &[&str],
    packet: &[String],
    principal: PrincipalId,
) -> Result<Option<(String, PathBuf, String)>> {
    let principal_hash = digest(principal.0.as_bytes());
    if let Some(r) = record(t)? {
        match_owner(o, t, files, &r)?;
        if r.principal_hash != principal_hash
            || packet
                .iter()
                .zip(r.files)
                .any(|(s, (_, hash))| digest(s.as_bytes()) != hash)
        {
            return Err(CONFLICT);
        }
        return Ok(None);
    }
    if (t.delivery == Delivery::Plugin && !absent(&plugin_dir(t, files)?))
        || files.iter().any(|p| !absent(&t.root.join(p)))
    {
        return Err(CONFLICT);
    }
    let binding = t
        .paths
        .data_dir
        .join(format!("workspace-role-{principal_hash}.json"));
    let value = json!([o.project_id, o.client, o.role]).to_string();
    if !absent(&binding)
        && read_private_file_checked(&binding, 256).map_err(|_| CONFLICT)? != value.as_bytes()
    {
        return Err(CONFLICT);
    }
    Ok(Some((principal_hash, binding, value)))
}

pub(super) fn apply(
    o: &Options,
    t: &Target,
    files: &[&str],
    packet: &[String],
    principal: PrincipalId,
) -> Result<Value> {
    verify_dirs(t, files)?;
    let Some((principal_hash, binding, value)) = destination(o, t, files, packet, principal)?
    else {
        return Ok(json!({"action":"unchanged"}));
    };
    if absent(&binding) {
        write_private_file_atomic(&binding, value.as_bytes()).map_err(|_| BLOCK)?;
    }

    let parent = t.root.join(files[0]).parent().ok_or(PATH)?.to_path_buf();
    for dir in parent
        .ancestors()
        .take_while(|p| *p != t.root)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        // Require exclusive creation of a new plugin, even if a competing
        // process supplied an empty directory after the initial check.
        if (t.delivery == Delivery::Plugin && dir == parent) || absent(dir) {
            fs::create_dir(dir).map_err(|_| CONFLICT)?;
        }
        managed_key(dir, true).map_err(|_| PATH)?;
    }
    let parent_key = managed_key(&parent, true).map_err(|_| PATH)?;
    let staging = if t.delivery == Delivery::Export {
        t.root.clone()
    } else {
        t.root.join(".git")
    }
    .join(format!("mnemosyne-{}", Uuid::new_v4()));
    ensure_private_dir(&staging).map_err(|_| BLOCK)?;
    let mut staged = Vec::new();
    let result = (|| {
        let mut ids = Vec::new();
        for (i, s) in packet.iter().enumerate() {
            let path = staging.join(i.to_string());
            write_private_file_atomic(&path, s.as_bytes()).map_err(|_| BLOCK)?;
            let id = identity(&path)?;
            if id.1 != digest(s.as_bytes()) {
                return Err(BLOCK);
            }
            staged.push(path);
            ids.push(id);
        }
        let r = Receipt {
            client: o.client,
            role: o.role,
            project: o.project_id,
            workspace: o.workspace_id,
            source_key: t.source_key.clone(),
            root_key: t.key.clone(),
            parent_key,
            principal_hash,
            files: ids,
        };
        let bytes = serde_json::to_vec(&r).map_err(|_| BLOCK)?;
        write_private_file_atomic(&t.paths.data_dir.join(RECORD), &bytes).map_err(|_| BLOCK)?;
        publish(t, &parent, &staged, files, &r)?;
        if (t.delivery == Delivery::Plugin && verify_dirs(t, files).is_err())
            || match_owner(o, t, files, &r).is_err()
        {
            rollback(t, files, &r, files.len())?;
            return Err(BLOCK);
        }
        Ok(
            json!({"action":if t.delivery == Delivery::Export{"exported"}else{"installed"},"client":o.client,"role":o.role}),
        )
    })();
    for path in staged {
        if !absent(&path) {
            fs::remove_file(path).map_err(|_| BLOCK)?;
        }
    }
    fs::remove_dir(staging).map_err(|_| BLOCK)?;
    result
}

fn publish(
    t: &Target,
    parent: &Path,
    staged: &[PathBuf],
    files: &[&str],
    r: &Receipt,
) -> Result<()> {
    for (linked, (src, name)) in staged.iter().zip(files).enumerate() {
        let target = t.root.join(name);
        if managed_key(parent, true).ok().as_ref() != Some(&r.parent_key)
            || fs::hard_link(src, target).is_err()
        {
            rollback(t, files, r, linked)?;
            return Err(CONFLICT);
        }
        fs::remove_file(src).map_err(|_| BLOCK)?;
    }
    Ok(())
}

/// Conditionally replaces an already-installed read-only workspace delivery (Codex or
/// Antigravity) during explicit reissue or forward reconciliation, under an already-held
/// exclusive `workspace-config.lock`.
///
/// Permits ONLY selector-driven changes (exact old bytes -> exact new bytes). Rejects any
/// user edits, unknown files, wrong ownership, or parent/root drift. Also supports
/// idempotent forward-completion if some or all files already match `expected_new_files`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn replace_installed_reader_with_held_lock(
    held_lock: super::observe::HeldLockRef<'_>,
    data_dir: &Path,
    runtime_base: &Path,
    workspace_root: &Path,
    workspace_object_key: &str,
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
    client_kind: mnemosyne_protocol::overview::OverviewClientKind,
    new_selector: Uuid,
    expected_old_delivery_sha256: &str,
    expected_old_digests: &[String],
    expected_new_files: &[String],
    allow_forward_reconcile: bool,
) -> Result<super::observe::HeldDeliverySnapshot> {
    let (client, delivery) = match client_kind {
        mnemosyne_protocol::overview::OverviewClientKind::Codex => (Client::Codex, Delivery::Codex),
        mnemosyne_protocol::overview::OverviewClientKind::Antigravity => {
            (Client::Antigravity, Delivery::Plugin)
        }
        mnemosyne_protocol::overview::OverviewClientKind::Unknown => return Err(CONFLICT),
    };
    let layout = adapters::layout(delivery, Role::Read);
    if layout.len() != expected_old_digests.len() || layout.len() != expected_new_files.len() {
        return Err(CONFLICT);
    }
    verify_readonly_installed_dirs(workspace_root, workspace_object_key, client_kind)?;

    let record_path = data_dir.join(RECORD);
    let record_key_before = managed_key(&record_path, false).map_err(|_| CONFLICT)?;
    let record_bytes = read_private_file_checked(&record_path, 4096).map_err(|_| CONFLICT)?;
    if managed_key(&record_path, false).ok().as_deref() != Some(record_key_before.as_str()) {
        return Err(CONFLICT);
    }
    let receipt: Receipt = serde_json::from_slice(&record_bytes).map_err(|_| CONFLICT)?;
    let expected_principal_hash = digest(principal_id.as_bytes());
    if receipt.client != client
        || receipt.role != Role::Read
        || receipt.project != project_id
        || receipt.workspace != workspace_id
        || receipt.source_key != workspace_object_key
        || receipt.root_key != workspace_object_key
        || receipt.principal_hash != expected_principal_hash
        || receipt.files.len() != layout.len()
    {
        return Err(CONFLICT);
    }
    let binding_path = data_dir.join(format!("workspace-role-{expected_principal_hash}.json"));
    let binding_key_before = managed_key(&binding_path, false).map_err(|_| CONFLICT)?;
    let binding_bytes = read_private_file_checked(&binding_path, 256).map_err(|_| CONFLICT)?;
    let expected_binding =
        serde_json::to_vec(&(project_id, receipt.client, receipt.role)).map_err(|_| CONFLICT)?;
    if binding_bytes != expected_binding
        || managed_key(&binding_path, false).ok().as_deref() != Some(binding_key_before.as_str())
    {
        return Err(CONFLICT);
    }
    let record_sha256 = digest(&record_bytes);
    let binding_sha256 = digest(&binding_bytes);
    let compact_delivery = serde_json::to_vec(&[
        record_key_before.as_str(),
        record_sha256.as_str(),
        binding_key_before.as_str(),
        binding_sha256.as_str(),
    ])
    .map_err(|_| CONFLICT)?;
    let current_delivery_sha256 = digest(&compact_delivery);

    let parent = workspace_root
        .join(layout[0])
        .parent()
        .ok_or(PATH)?
        .to_path_buf();
    if managed_key(&parent, true).map_err(|_| CONFLICT)? != receipt.parent_key {
        return Err(CONFLICT);
    }

    let new_digests: Vec<String> = expected_new_files
        .iter()
        .map(|s| digest(s.as_bytes()))
        .collect();

    let receipt_matches_old = current_delivery_sha256 == expected_old_delivery_sha256
        && receipt
            .files
            .iter()
            .zip(expected_old_digests)
            .all(|((_, r_dig), old_dig)| r_dig == old_dig);
    let receipt_matches_new = allow_forward_reconcile
        && receipt
            .files
            .iter()
            .zip(&new_digests)
            .all(|((_, r_dig), new_dig)| r_dig == new_dig);
    if !receipt_matches_old && !receipt_matches_new {
        return Err(CONFLICT);
    }

    // Strictly verify every managed file's object key AND digest against the exact allowed
    // state (rejecting same-content-different-object replacements and drifted targets!).
    let mut current_identities = Vec::with_capacity(layout.len());
    for (i, rel_name) in layout.iter().enumerate() {
        let target_path = workspace_root.join(rel_name);
        let (cur_key, cur_digest) = identity(&target_path)?;
        if receipt_matches_new {
            if cur_key != receipt.files[i].0 || cur_digest != new_digests[i] {
                return Err(CONFLICT);
            }
        } else if expected_old_digests[i] == new_digests[i] {
            // Unchanged files (e.g. Antigravity plugin.json) MUST keep exact original object identity.
            if cur_key != receipt.files[i].0 || cur_digest != expected_old_digests[i] {
                return Err(CONFLICT);
            }
        } else if cur_digest == expected_old_digests[i] {
            if cur_key != receipt.files[i].0 {
                return Err(CONFLICT);
            }
        } else if allow_forward_reconcile && cur_digest == new_digests[i] {
            if cur_key == receipt.files[i].0 {
                return Err(CONFLICT);
            }
        } else {
            return Err(CONFLICT);
        }
        current_identities.push((cur_key, cur_digest));
    }

    // Conditionally replace only files whose digest is not yet equal to `new_digests[i]`.
    let staging = workspace_root
        .join(".git")
        .join(format!("mnemosyne-reissue-{}", Uuid::new_v4()));
    let needs_write = current_identities
        .iter()
        .zip(&new_digests)
        .any(|((_, cur), target)| cur != target);

    let mut final_files = current_identities;
    if needs_write {
        ensure_private_dir(&staging).map_err(|_| BLOCK)?;
        let mut staged_paths = Vec::new();
        let replace_res = (|| -> Result<()> {
            for (i, rel_name) in layout.iter().enumerate() {
                if final_files[i].1 == new_digests[i] {
                    continue;
                }
                let stage_file = staging.join(i.to_string());
                write_private_file_atomic(&stage_file, expected_new_files[i].as_bytes())
                    .map_err(|_| BLOCK)?;
                let staged_id = identity(&stage_file)?;
                if staged_id.1 != new_digests[i] {
                    return Err(BLOCK);
                }
                staged_paths.push(stage_file.clone());
                let dest = workspace_root.join(rel_name);
                // Re-verify parent directory AND exact target file object identity + digest
                // immediately before atomic rename so a drifted target is never overwritten.
                if managed_key(&parent, true).ok().as_ref() != Some(&receipt.parent_key)
                    || identity(&dest).ok().as_ref() != Some(&final_files[i])
                {
                    return Err(CONFLICT);
                }
                fs::rename(&stage_file, &dest).map_err(|_| BLOCK)?;
                let verified = identity(&dest)?;
                if verified.1 != new_digests[i] {
                    return Err(BLOCK);
                }
                final_files[i] = verified;
            }
            Ok(())
        })();
        for path in staged_paths {
            if !absent(&path) {
                let _ = fs::remove_file(path);
            }
        }
        let _ = fs::remove_dir(&staging);
        replace_res?;
    }

    // Conditionally update workspace-config-v1.json only if its exact pre-verified object & bytes
    // are still intact and its file entries don't yet match `final_files`.
    if receipt.files != final_files {
        if managed_key(&record_path, false).ok().as_deref() != Some(record_key_before.as_str())
            || read_private_file_checked(&record_path, 4096)
                .ok()
                .as_deref()
                != Some(record_bytes.as_slice())
            || managed_key(&binding_path, false).ok().as_deref()
                != Some(binding_key_before.as_str())
        {
            return Err(CONFLICT);
        }
        let updated_receipt = Receipt {
            client: receipt.client,
            role: receipt.role,
            project: receipt.project,
            workspace: receipt.workspace,
            source_key: receipt.source_key,
            root_key: receipt.root_key,
            parent_key: receipt.parent_key,
            principal_hash: receipt.principal_hash,
            files: final_files,
        };
        let bytes = serde_json::to_vec(&updated_receipt).map_err(|_| BLOCK)?;
        write_private_file_atomic(&record_path, &bytes).map_err(|_| BLOCK)?;
    }

    // Final strict verification under held lock + installed_reader exact selector check.
    verify_readonly_installed_dirs(workspace_root, workspace_object_key, client_kind)?;
    let (local, snapshot) = super::observe::observe_local_with_held_lock(
        held_lock,
        data_dir,
        workspace_root,
        workspace_object_key,
        project_id,
        workspace_id,
        principal_id,
    );
    let snap = snapshot.ok_or(BLOCK)?;
    if local.receipt != mnemosyne_protocol::overview::OverviewReceiptState::Matched
        || local.files != mnemosyne_protocol::overview::OverviewFilesState::Matched
        || local.role != mnemosyne_protocol::overview::OverviewRoleKind::Read
        || local.client != client_kind
        || super::installed_reader(workspace_root, data_dir, runtime_base, client_kind)
            != Some(new_selector)
    {
        return Err(BLOCK);
    }
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn second_file_race_rolls_back_first_and_preserves_competing_file() {
        second_file_race(Delivery::Export);
    }

    #[test]
    fn installed_plugin_conflict_preserves_competing_manifest_and_receipt() {
        second_file_race(Delivery::Plugin);
    }

    fn second_file_race(delivery: Delivery) {
        let tmp = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(Uuid::new_v4().to_string());
        ensure_private_dir(&tmp).unwrap();
        let dest = tmp.join("export");
        ensure_private_dir(&dest).unwrap();
        let paths =
            mnemosyne_platform::resolve_and_prepare_paths(Some(&tmp.join("data")), None).unwrap();
        let key = managed_key(&dest, true).unwrap();
        let t = Target {
            source: dest.clone(),
            source_key: key.clone(),
            root: dest.clone(),
            key: key.clone(),
            delivery,
            paths,
            runtime: tmp.clone(),
        };
        let names = adapters::layout(delivery, Role::Read);
        let parent = dest.join(names[0]).parent().unwrap().to_owned();
        fs::create_dir_all(&parent).unwrap();
        let staged = [tmp.join("stage1"), tmp.join("stage2")];
        for name in &staged {
            write_private_file_atomic(name, b"synthetic").unwrap();
        }
        let r = Receipt {
            client: Client::Antigravity,
            role: Role::Read,
            project: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            root_key: key.clone(),
            source_key: key,
            parent_key: managed_key(&parent, true).unwrap(),
            principal_hash: "synthetic".into(),
            files: staged.iter().map(|p| identity(p).unwrap()).collect(),
        };
        write_private_file_atomic(
            &t.paths.data_dir.join(RECORD),
            &serde_json::to_vec(&r).unwrap(),
        )
        .unwrap();
        fs::write(parent.join("plugin.json"), "competing").unwrap();
        let blocked = delivery == Delivery::Plugin;
        assert_eq!(
            publish(&t, &parent, &staged, names, &r),
            Err(if blocked { BLOCK } else { CONFLICT })
        );
        assert!(absent(&staged[0]) && staged[1].exists());
        assert!(absent(&parent.join("mcp_config.json")));
        assert_eq!(
            fs::read_to_string(parent.join("plugin.json")).unwrap(),
            "competing"
        );
        assert!(record(&t).unwrap().as_ref() == blocked.then_some(&r));
        fs::remove_dir_all(tmp).unwrap();
    }
}
