//! Strictly read-only local workspace delivery observation for `overview` (§5.2).
//! Never creates configuration locks, never invokes Git, never scans candidate
//! directories, and never parses or emits configuration file contents.

use std::{fs, io::ErrorKind, path::Path};

use mnemosyne_platform::{
    fs_sec::{
        inspect_existing_workspace_regular_single_link, open_existing_configuration_lock,
        read_existing_private_data_file, read_existing_workspace_private_file,
    },
    workspace::managed_key,
};
use mnemosyne_protocol::overview::{
    OverviewClientKind, OverviewFilesState, OverviewLocalSection, OverviewReceiptState,
    OverviewRoleKind, is_lowercase_hex_64, parse_nonzero_canonical_uuid,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    Client, Delivery, Role, adapters,
    install::{RECORD, Receipt},
};

const MAX_RECEIPT_BYTES: usize = super::shared::LIMIT;
const MAX_ROLE_BINDING_BYTES: usize = 256;
const MAX_MANAGED_CONFIG_BYTES: usize = 16_384;
const LOCK_NAME: &str = "workspace-config.lock";

fn is_not_found(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(err) if err.kind() == ErrorKind::NotFound
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn is_valid_object_key(key: &str) -> bool {
    let Some((left, right)) = key.split_once(':') else {
        return false;
    };
    !left.is_empty()
        && left.len() <= 32
        && !right.is_empty()
        && right.len() <= 64
        && left.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && right
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn validate_receipt(raw: &[u8]) -> Option<Receipt> {
    if raw.len() > 4096 {
        return None;
    }
    let receipt: Receipt = serde_json::from_slice(raw).ok()?;
    let raw_json: Value = serde_json::from_slice(raw).ok()?;
    if raw_json
        .get("project")
        .and_then(Value::as_str)
        .and_then(parse_nonzero_canonical_uuid)
        != Some(receipt.project)
        || raw_json
            .get("workspace")
            .and_then(Value::as_str)
            .and_then(parse_nonzero_canonical_uuid)
            != Some(receipt.workspace)
    {
        return None;
    }
    if !is_lowercase_hex_64(&receipt.principal_hash)
        || !is_valid_object_key(&receipt.source_key)
        || !is_valid_object_key(&receipt.root_key)
        || !is_valid_object_key(&receipt.parent_key)
    {
        return None;
    }
    if receipt.client == Client::Codex && receipt.root_key != receipt.source_key {
        return None;
    }
    let expected_count = match receipt.client {
        Client::Codex => adapters::layout(Delivery::Codex, receipt.role).len(),
        Client::Antigravity => adapters::layout(Delivery::Plugin, receipt.role).len(),
    };
    if receipt.files.len() != expected_count {
        return None;
    }
    if receipt
        .files
        .iter()
        .any(|(obj, digest)| !is_valid_object_key(obj) || !is_lowercase_hex_64(digest))
    {
        return None;
    }
    Some(receipt)
}

pub(super) fn lock_still_matches(
    lock_file: &fs::File,
    lock_path: &Path,
    expected_key: &str,
) -> bool {
    lock_file.metadata().map(|m| m.len()).ok() == Some(0)
        && managed_key(lock_path, false).ok().as_deref() == Some(expected_key)
}

fn private_data_file_still_matches(
    path: &Path,
    expected_key: &str,
    expected_bytes: &[u8],
    max_bytes: usize,
) -> bool {
    managed_key(path, false).ok().as_deref() == Some(expected_key)
        && read_existing_private_data_file(path, max_bytes)
            .ok()
            .as_deref()
            == Some(expected_bytes)
        && managed_key(path, false).ok().as_deref() == Some(expected_key)
}

pub(crate) struct HeldDeliverySnapshot {
    pub(crate) local: OverviewLocalSection,
    pub(crate) delivery_sha256: String,
}

pub(crate) fn observe_local(
    data_dir: &Path,
    workspace_root: &Path,
    workspace_object_key: &str,
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
) -> OverviewLocalSection {
    observe_with_check(
        data_dir,
        workspace_root,
        workspace_object_key,
        project_id,
        workspace_id,
        principal_id,
        || {},
    )
}

pub(crate) struct HeldLockRef<'a> {
    pub(crate) file: &'a fs::File,
    pub(crate) key: &'a str,
}

/// Shared read-only verification for callers that already hold `workspace-config.lock`
/// (exclusively in `daily park`, or shared in `daily parked`). Never re-opens or re-locks
/// the configuration lock file.
pub(crate) fn observe_local_with_held_lock(
    held_lock: HeldLockRef<'_>,
    data_dir: &Path,
    workspace_root: &Path,
    workspace_object_key: &str,
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
) -> (OverviewLocalSection, Option<HeldDeliverySnapshot>) {
    let lock_path = data_dir.join(LOCK_NAME);
    observe_held_inner(
        held_lock.file,
        &lock_path,
        held_lock.key,
        data_dir,
        workspace_root,
        workspace_object_key,
        project_id,
        workspace_id,
        principal_id,
        || {},
    )
}

fn observe_with_check(
    data_dir: &Path,
    workspace_root: &Path,
    workspace_object_key: &str,
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
    before_recheck: impl FnOnce(),
) -> OverviewLocalSection {
    let lock_path = data_dir.join(LOCK_NAME);
    let record_path = data_dir.join(RECORD);

    match fs::symlink_metadata(&lock_path) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if is_not_found(&record_path) && is_not_found(&lock_path) && is_not_found(&record_path)
            {
                return OverviewLocalSection::absent();
            }
            return OverviewLocalSection::unknown();
        }
        Err(_) => return OverviewLocalSection::unknown(),
        Ok(_) => {}
    }

    let Ok(lock_key_before) = managed_key(&lock_path, false) else {
        return OverviewLocalSection::unknown();
    };
    let Ok(lock_file) = open_existing_configuration_lock(data_dir) else {
        return OverviewLocalSection::unknown();
    };
    if lock_file.try_lock_shared().is_err() {
        return OverviewLocalSection::unknown();
    }
    observe_held_inner(
        &lock_file,
        &lock_path,
        &lock_key_before,
        data_dir,
        workspace_root,
        workspace_object_key,
        project_id,
        workspace_id,
        principal_id,
        before_recheck,
    )
    .0
}

#[allow(clippy::too_many_arguments)]
fn observe_held_inner(
    lock_file: &fs::File,
    lock_path: &Path,
    lock_key_before: &str,
    data_dir: &Path,
    workspace_root: &Path,
    workspace_object_key: &str,
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
    before_recheck: impl FnOnce(),
) -> (OverviewLocalSection, Option<HeldDeliverySnapshot>) {
    let record_path = data_dir.join(RECORD);
    if !lock_still_matches(lock_file, lock_path, lock_key_before) {
        return (OverviewLocalSection::unknown(), None);
    }

    match fs::symlink_metadata(&record_path) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if lock_still_matches(lock_file, lock_path, lock_key_before)
                && is_not_found(&record_path)
            {
                return (OverviewLocalSection::absent(), None);
            }
            return (OverviewLocalSection::unknown(), None);
        }
        Err(_) => return (OverviewLocalSection::unknown(), None),
        Ok(_) => {}
    }

    let Ok(record_key_before) = managed_key(&record_path, false) else {
        return (OverviewLocalSection::unknown(), None);
    };
    let Ok(record_bytes) = read_existing_private_data_file(&record_path, MAX_RECEIPT_BYTES) else {
        return (OverviewLocalSection::unknown(), None);
    };
    if managed_key(&record_path, false).ok().as_deref() != Some(&record_key_before) {
        return (OverviewLocalSection::unknown(), None);
    }

    let (receipt, member) = if let Some(legacy) = validate_receipt(&record_bytes) {
        (legacy, None)
    } else if let Ok(shared) = super::shared::parse(&record_bytes) {
        // Returning "other" uses only the same stable-read path as v1.
        let Some(selected) = shared
            .iter()
            .find(|m| m.principal_id == principal_id)
            .or(shared.first())
        else {
            return (OverviewLocalSection::unknown(), None);
        };
        (selected.receipt.clone(), Some(selected.clone()))
    } else {
        return (OverviewLocalSection::unknown(), None);
    };

    let expected_principal_hash = sha256_hex(principal_id.as_bytes());
    if receipt.project != project_id
        || receipt.workspace != workspace_id
        || receipt.principal_hash != expected_principal_hash
        || receipt.source_key != workspace_object_key
    {
        if lock_still_matches(lock_file, lock_path, lock_key_before)
            && private_data_file_still_matches(
                &record_path,
                &record_key_before,
                &record_bytes,
                MAX_RECEIPT_BYTES,
            )
        {
            return (OverviewLocalSection::other(), None);
        }
        return (OverviewLocalSection::unknown(), None);
    }

    let binding_path = data_dir.join(format!("workspace-role-{expected_principal_hash}.json"));
    let Ok(binding_key_before) = managed_key(&binding_path, false) else {
        return (OverviewLocalSection::unknown(), None);
    };
    let Ok(binding_bytes) = read_existing_private_data_file(&binding_path, MAX_ROLE_BINDING_BYTES)
    else {
        return (OverviewLocalSection::unknown(), None);
    };
    if managed_key(&binding_path, false).ok().as_deref() != Some(&binding_key_before) {
        return (OverviewLocalSection::unknown(), None);
    }
    let Ok(expected_binding) = serde_json::to_vec(&(project_id, receipt.client, receipt.role))
    else {
        return (OverviewLocalSection::unknown(), None);
    };
    if binding_bytes != expected_binding
        || member
            .as_ref()
            .is_some_and(|m| m.role_key != binding_key_before)
    {
        return (OverviewLocalSection::unknown(), None);
    }

    let client = match receipt.client {
        Client::Codex => OverviewClientKind::Codex,
        Client::Antigravity => OverviewClientKind::Antigravity,
    };
    let role = match receipt.role {
        Role::Read => OverviewRoleKind::Read,
        Role::Write => OverviewRoleKind::Write,
    };

    let files = if receipt.client == Client::Antigravity && receipt.root_key != receipt.source_key {
        // Out-of-repo Antigravity export: never probe outside the workspace or claim installed.
        OverviewFilesState::Unknown
    } else {
        inspect_workspace_files(workspace_root, workspace_object_key, &receipt)
    };

    before_recheck();
    if !lock_still_matches(lock_file, lock_path, lock_key_before)
        || !private_data_file_still_matches(
            &record_path,
            &record_key_before,
            &record_bytes,
            MAX_RECEIPT_BYTES,
        )
        || !private_data_file_still_matches(
            &binding_path,
            &binding_key_before,
            &binding_bytes,
            MAX_ROLE_BINDING_BYTES,
        )
    {
        return (OverviewLocalSection::unknown(), None);
    }

    let local = OverviewLocalSection {
        receipt: OverviewReceiptState::Matched,
        client,
        role,
        files,
    };
    let snapshot = if files != OverviewFilesState::Matched {
        None
    } else if let Some(member) = member {
        member
            .delivery_sha256()
            .ok()
            .map(|delivery_sha256| HeldDeliverySnapshot {
                local: local.clone(),
                delivery_sha256,
            })
    } else {
        let receipt_sha256 = sha256_hex(&record_bytes);
        let binding_sha256 = sha256_hex(&binding_bytes);
        serde_json::to_vec(&[
            record_key_before.as_str(),
            receipt_sha256.as_str(),
            binding_key_before.as_str(),
            binding_sha256.as_str(),
        ])
        .ok()
        .map(|compact| HeldDeliverySnapshot {
            local: local.clone(),
            delivery_sha256: sha256_hex(&compact),
        })
    };

    (local, snapshot)
}

pub(super) fn inspect_workspace_files(
    workspace_root: &Path,
    workspace_object_key: &str,
    receipt: &Receipt,
) -> OverviewFilesState {
    if receipt.root_key != workspace_object_key
        || managed_key(workspace_root, true).ok().as_deref() != Some(workspace_object_key)
    {
        return OverviewFilesState::Unknown;
    }

    let delivery = match receipt.client {
        Client::Codex => Delivery::Codex,
        Client::Antigravity => Delivery::Plugin,
    };
    let layout = adapters::layout(delivery, receipt.role);
    if layout.is_empty() || layout.len() != receipt.files.len() {
        return OverviewFilesState::Unknown;
    }

    let Some(rel_parent) = Path::new(layout[0]).parent() else {
        return OverviewFilesState::Unknown;
    };
    let rel_ancestors: Vec<&Path> = rel_parent
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    for rel_dir in rel_ancestors.into_iter().rev() {
        let dir = workspace_root.join(rel_dir);
        match fs::symlink_metadata(&dir) {
            Err(err) if err.kind() == ErrorKind::NotFound => return OverviewFilesState::Drift,
            Err(_) => return OverviewFilesState::Unknown,
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return OverviewFilesState::Unknown;
                }
                if !meta.is_dir() {
                    if inspect_existing_workspace_regular_single_link(&dir).is_ok() {
                        return OverviewFilesState::Drift;
                    }
                    return OverviewFilesState::Unknown;
                }
                if managed_key(&dir, true).is_err() {
                    return OverviewFilesState::Unknown;
                }
            }
        }
    }

    let parent_dir = workspace_root.join(rel_parent);
    let Ok(parent_key_before) = managed_key(&parent_dir, true) else {
        return OverviewFilesState::Unknown;
    };
    let mut saw_drift = parent_key_before != receipt.parent_key;

    for (rel_file, (expected_key, expected_digest)) in layout.iter().zip(&receipt.files) {
        let target = workspace_root.join(rel_file);
        match fs::symlink_metadata(&target) {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                saw_drift = true;
                continue;
            }
            Err(_) => return OverviewFilesState::Unknown,
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return OverviewFilesState::Unknown;
                }
            }
        }

        let Ok(file_key_before) = managed_key(&target, false) else {
            return OverviewFilesState::Unknown;
        };
        if file_key_before != *expected_key {
            if inspect_existing_workspace_regular_single_link(&target).is_err()
                || managed_key(&target, false).ok().as_deref() != Some(&file_key_before)
            {
                return OverviewFilesState::Unknown;
            }
            saw_drift = true;
            continue;
        }

        let Ok(bytes) = read_existing_workspace_private_file(&target, MAX_MANAGED_CONFIG_BYTES)
        else {
            return OverviewFilesState::Unknown;
        };
        let actual_digest = sha256_hex(&bytes);
        drop(bytes);
        if managed_key(&target, false).ok().as_deref() != Some(&file_key_before) {
            return OverviewFilesState::Unknown;
        }
        if actual_digest != *expected_digest {
            saw_drift = true;
        }
    }

    if managed_key(&parent_dir, true).ok().as_deref() != Some(&parent_key_before) {
        return OverviewFilesState::Unknown;
    }

    if saw_drift {
        return OverviewFilesState::Drift;
    }

    // Final re-check of parent and every managed file object key + SHA-256 before reporting matched.
    if managed_key(&parent_dir, true).ok().as_deref() != Some(&receipt.parent_key) {
        return OverviewFilesState::Unknown;
    }
    for (rel_file, (expected_key, expected_digest)) in layout.iter().zip(&receipt.files) {
        let target = workspace_root.join(rel_file);
        let Ok(bytes) = read_existing_workspace_private_file(&target, MAX_MANAGED_CONFIG_BYTES)
        else {
            return OverviewFilesState::Unknown;
        };
        let actual_digest = sha256_hex(&bytes);
        drop(bytes);
        if managed_key(&target, false).ok().as_deref() != Some(expected_key.as_str())
            || actual_digest != *expected_digest
        {
            return OverviewFilesState::Unknown;
        }
    }

    OverviewFilesState::Matched
}

#[cfg(test)]
mod tests {
    use std::env;

    use mnemosyne_platform::{
        ensure_private_dir, fs_sec::open_configuration_lock, loosen_permissions_for_testing,
        write_private_file_atomic,
    };

    use super::*;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = env::temp_dir().join(format!("mnem-ws-observe-{}", Uuid::new_v4()));
            ensure_private_dir(&p).unwrap();
            Self(fs::canonicalize(p).unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn local_observer_covers_absent_matched_export_drift_tampering_and_never_creates_locks() {
        let tmp = TempDir::new();
        let data = tmp.0.join("data");
        let root = tmp.0.join("repo");
        ensure_private_dir(&data).unwrap();
        fs::create_dir(&root).unwrap();
        let root_key = managed_key(&root, true).unwrap();

        let project = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let principal = Uuid::new_v4();
        let p_hash = sha256_hex(principal.as_bytes());

        // 1. No lock, no receipt -> absent, and lock file is NOT created!
        let res = observe_local(&data, &root, &root_key, project, workspace, principal);
        assert_eq!(res, OverviewLocalSection::absent());
        assert!(!data.join(LOCK_NAME).exists());

        // 2. Receipt without lock -> unknown!
        write_private_file_atomic(&data.join(RECORD), b"{}").unwrap();
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal),
            OverviewLocalSection::unknown()
        );
        fs::remove_file(data.join(RECORD)).unwrap();

        // 3. Create lock + residual binding without receipt (post-remove state) -> absent!
        let lock = open_configuration_lock(&data).unwrap();
        drop(lock);
        let binding_path = data.join(format!("workspace-role-{p_hash}.json"));
        write_private_file_atomic(
            &binding_path,
            &serde_json::to_vec(&(project, Client::Codex, Role::Write)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal),
            OverviewLocalSection::absent()
        );

        // 4. Busy lock -> unknown!
        let held = open_configuration_lock(&data).unwrap();
        held.try_lock().unwrap();
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal),
            OverviewLocalSection::unknown()
        );
        drop(held);

        // 5. Codex single-file matched, then same-content replacement -> drift, missing -> drift
        let codex_dir = root.join(".codex");
        fs::create_dir(&codex_dir).unwrap();
        let cfg_path = codex_dir.join("config.toml");
        // Write via staging private file + hard link, mirroring install::apply!
        let stage = data.join("stage-0");
        let payload = b"synthetic = true\n";
        write_private_file_atomic(&stage, payload).unwrap();
        fs::hard_link(&stage, &cfg_path).unwrap();
        fs::remove_file(&stage).unwrap();

        let receipt = Receipt {
            client: Client::Codex,
            role: Role::Write,
            project,
            workspace,
            source_key: root_key.clone(),
            root_key: root_key.clone(),
            parent_key: managed_key(&codex_dir, true).unwrap(),
            principal_hash: p_hash.clone(),
            files: vec![(managed_key(&cfg_path, false).unwrap(), sha256_hex(payload))],
        };
        write_private_file_atomic(&data.join(RECORD), &serde_json::to_vec(&receipt).unwrap())
            .unwrap();

        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal),
            OverviewLocalSection {
                receipt: OverviewReceiptState::Matched,
                client: OverviewClientKind::Codex,
                role: OverviewRoleKind::Write,
                files: OverviewFilesState::Matched,
            }
        );

        // Pause after the file sample, before the final receipt check. Both real
        // writer entry points must fail at the exclusive lock, before authorization.
        let runtime = tmp.0.join("runtime");
        mnemosyne_platform::resolve_and_prepare_paths(Some(&data), Some(&runtime)).unwrap();
        let observed = observe_with_check(
            &data,
            &root,
            &root_key,
            project,
            workspace,
            principal,
            || {
                use crate::workspace_config::{Action, Options};
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                for action in [Action::Apply, Action::Remove] {
                    let options = Options {
                        action,
                        root: root.clone(),
                        project_id: project,
                        workspace_id: workspace,
                        client: Client::Codex,
                        role: Role::Write,
                        confirm: true,
                        export_dir: None,
                        agent_credential: Some(Uuid::new_v4().to_string()),
                        limits: crate::BridgeLimits {
                            idle_timeout_secs: None,
                            max_runtime_secs: None,
                            exit_on_auth_failure: false,
                        },
                    };
                    assert_eq!(
                        rt.block_on(options.run(
                            Some(&data),
                            Some(&runtime),
                            mnemosyne_platform::CredentialPolicy::ProtectedFileOnly
                        )),
                        Err("local configuration lock busy")
                    );
                }
            },
        );
        assert_eq!(observed.files, OverviewFilesState::Matched);
        // A non-cooperating writer replacing the receipt cannot leave a stale match.
        let record = data.join(RECORD);
        let original = fs::read(&record).unwrap();
        let changed = observe_with_check(
            &data,
            &root,
            &root_key,
            project,
            workspace,
            principal,
            || {
                write_private_file_atomic(&record, b"{}").unwrap();
            },
        );
        assert_eq!(changed, OverviewLocalSection::unknown());
        write_private_file_atomic(&record, &original).unwrap();

        // Different principal or project -> other!
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, Uuid::new_v4()),
            OverviewLocalSection::other()
        );

        // Extra hard link compromises exclusivity -> files = unknown!
        let extra_link = codex_dir.join("extra.toml");
        fs::hard_link(&cfg_path, &extra_link).unwrap();
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal).files,
            OverviewFilesState::Unknown
        );
        fs::remove_file(&extra_link).unwrap();

        // Loosened permissions on same object -> files = unknown!
        loosen_permissions_for_testing(&cfg_path, false).unwrap();
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal).files,
            OverviewFilesState::Unknown
        );

        // Keep the old object alive so Unix cannot recycle its inode for the replacement.
        fs::rename(&cfg_path, tmp.0.join("original.toml")).unwrap();
        fs::write(&cfg_path, payload).unwrap();
        assert_ne!(managed_key(&cfg_path, false).unwrap(), receipt.files[0].0);
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal).files,
            OverviewFilesState::Drift
        );

        // Missing file -> files = drift!
        fs::remove_file(&cfg_path).unwrap();
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal).files,
            OverviewFilesState::Drift
        );

        // 6. Antigravity out-of-repo export (`root_key != source_key`) -> receipt=matched, files=unknown!
        let export_dir = tmp.0.join("export");
        ensure_private_dir(&export_dir).unwrap();
        let export_key = managed_key(&export_dir, true).unwrap();
        write_private_file_atomic(
            &binding_path,
            &serde_json::to_vec(&(project, Client::Antigravity, Role::Read)).unwrap(),
        )
        .unwrap();
        let ag_export = Receipt {
            client: Client::Antigravity,
            role: Role::Read,
            project,
            workspace,
            source_key: root_key.clone(),
            root_key: export_key.clone(),
            parent_key: export_key,
            principal_hash: p_hash,
            files: vec![
                ("1:a".into(), "a".repeat(64)),
                ("1:b".into(), "b".repeat(64)),
            ],
        };
        write_private_file_atomic(&data.join(RECORD), &serde_json::to_vec(&ag_export).unwrap())
            .unwrap();
        assert_eq!(
            observe_local(&data, &root, &root_key, project, workspace, principal),
            OverviewLocalSection {
                receipt: OverviewReceiptState::Matched,
                client: OverviewClientKind::Antigravity,
                role: OverviewRoleKind::Read,
                files: OverviewFilesState::Unknown,
            }
        );
    }
}
