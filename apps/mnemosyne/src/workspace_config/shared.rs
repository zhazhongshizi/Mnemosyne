//! Strict v2 receipts and per-member delivery changes under workspace-config.lock.
//! plan() is read-only. apply() persisting the staged object identities via
//! the daily intent callback is a prerequisite for every visible publication.
//! The supplied query principal is always the affected member.
use super::{
    CONFLICT, Client, Delivery, PATH, Result, Role, Target, adapters,
    install::{self, RECORD, Receipt, absent, digest},
    observe::{self, HeldLockRef},
};
use mnemosyne_platform::{
    ensure_private_dir,
    fs_sec::{
        daily::{inspect_private_single_link_key, read_private_single_link_with_identity},
        read_existing_private_data_file, read_existing_workspace_private_file,
    },
    verify_private_dir,
    workspace::managed_key,
    write_private_file_atomic,
};
use mnemosyne_protocol::overview::{OverviewClientKind as Kind, OverviewStdinInput as Query};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub(crate) client: Kind,
    pub(crate) principal_id: Uuid,
    pub(crate) selector: Uuid,
    pub(crate) slot_key: String,
    pub(crate) extra_args: Vec<String>,
    pub(super) role_key: String,
    pub(super) receipt: Receipt,
}
impl Member {
    pub(crate) fn delivery_sha256(&self) -> Result<String> {
        Ok(digest(&serde_json::to_vec(self).map_err(|_| CONFLICT)?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) key: String,
    pub(crate) sha256: String,
    pub(crate) members: Vec<Member>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Edit {
    Convert,
    Add(Uuid),
    Replace(Uuid),
    Remove,
}

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;

pub(super) const LIMIT: usize = 12 * 1024;
type FileId = (String, String);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u8,
    members: Vec<Member>,
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(CONFLICT)
}
fn layout(kind: Kind) -> Result<(Client, Delivery, &'static [&'static str])> {
    let (client, delivery) = match kind {
        Kind::Codex => (Client::Codex, Delivery::Codex),
        Kind::Antigravity => (Client::Antigravity, Delivery::Plugin),
        Kind::Unknown => return Err(CONFLICT),
    };
    Ok((client, delivery, adapters::layout(delivery, Role::Read)))
}
fn marker(kind: Kind) -> Result<&'static str> {
    match kind {
        Kind::Codex => Ok("codex"),
        Kind::Antigravity => Ok("antigravity"),
        Kind::Unknown => Err(CONFLICT),
    }
}
fn tails(mut args: &[String]) -> bool {
    for flag in ["--idle-timeout-secs", "--max-runtime-secs"] {
        if let [f, value, rest @ ..] = args
            && f == flag
        {
            if !value
                .parse::<u64>()
                .is_ok_and(|n| (1..=86400).contains(&n) && *value == n.to_string())
            {
                return false;
            }
            args = rest;
        }
    }
    args.is_empty() || matches!(args, [f] if f=="--exit-on-auth-failure")
}

fn key(path: &Path, dir: bool) -> Result<String> {
    managed_key(path, dir).map_err(|_| CONFLICT)
}

fn slot_key(data: &Path, selector: Uuid) -> Result<String> {
    inspect_private_single_link_key(
        &data
            .join("agent-credentials")
            .join(format!("{selector}.token")),
    )
    .map_err(|_| CONFLICT)
}

fn role(data: &Path, receipt: &Receipt) -> Result<String> {
    let p = data.join(format!("workspace-role-{}.json", receipt.principal_hash));
    let (id, raw, _) = read_private_single_link_with_identity(&p, 256).map_err(|_| CONFLICT)?;
    require(
        raw == serde_json::to_vec(&(receipt.project, receipt.client, Role::Read))
            .map_err(|_| CONFLICT)?,
    )?;
    Ok(id)
}

fn packet(t: &Target, kind: Kind, selector: Uuid, args: &[String]) -> Result<Vec<String>> {
    require(tails(args))?;
    let mut extra = vec!["--managed-client".to_owned(), marker(kind)?.to_owned()];
    extra.extend_from_slice(args);
    super::render_reader_files_for_selector(&t.paths.data_dir, &t.runtime, kind, selector, &extra)
        .ok_or(CONFLICT)
}

fn validate_member(m: &Member) -> Result<()> {
    let r = &m.receipt;
    let bytes = serde_json::to_vec(r).map_err(|_| CONFLICT)?;
    require(
        observe::validate_receipt(&bytes).as_ref() == Some(r)
            && r.client == layout(m.client)?.0
            && r.role == Role::Read
            && r.root_key == r.source_key
            && r.principal_hash == digest(m.principal_id.as_bytes())
            && !m.principal_id.is_nil()
            && !m.selector.is_nil()
            && crate::daily::Pins::valid_key(&m.role_key)
            && crate::daily::Pins::valid_key(&m.slot_key)
            && crate::daily::Pins::valid_key(&r.parent_key)
            && crate::daily::Pins::valid_key(&r.root_key)
            && r.files
                .iter()
                .all(|(k, _)| crate::daily::Pins::valid_key(k))
            && tails(&m.extra_args)
            && serde_json::to_vec(m).map_err(|_| CONFLICT)?.len() <= 4096,
    )
}

pub(super) fn parse(raw: &[u8]) -> Result<Vec<Member>> {
    require(raw.len() <= LIMIT && raw.starts_with(b"{"))?;
    let doc: Envelope = serde_json::from_slice(raw).map_err(|_| CONFLICT)?;
    require(
        doc.version == 2
            && (1..=2).contains(&doc.members.len())
            && serde_json::to_vec(&doc).map_err(|_| CONFLICT)? == raw,
    )?;
    for m in &doc.members {
        validate_member(m)?;
    }
    if let [a, b] = doc.members.as_slice() {
        require(
            a.client == Kind::Codex
                && b.client == Kind::Antigravity
                && a.selector != b.selector
                && a.principal_id != b.principal_id
                && a.slot_key != b.slot_key
                && a.role_key != b.role_key
                && a.receipt.project == b.receipt.project
                && a.receipt.workspace == b.receipt.workspace
                && a.receipt.root_key == b.receipt.root_key
                && a.receipt.parent_key != b.receipt.parent_key
                && a.receipt
                    .files
                    .iter()
                    .all(|(id, _)| b.receipt.files.iter().all(|(other, _)| id != other)),
        )?;
    }
    Ok(doc.members)
}

fn raw_record(data: &Path) -> Result<(String, Vec<u8>, String)> {
    read_private_single_link_with_identity(&data.join(RECORD), LIMIT).map_err(|_| CONFLICT)
}

pub(super) fn require_legacy_or_absent(data: &Path) -> Result<()> {
    if !absent(&data.join(RECORD)) {
        let (_, raw, _) = raw_record(data)?;
        require(observe::validate_receipt(&raw).is_some())?;
    }
    // The original selector survives conversion. Losing or restoring the old
    // receipt cannot make this directory eligible for a legacy invocation.
    // Only a negative ownership check: an unrelated v1 installation does not
    // require a daily profile or a running service.
    #[derive(Deserialize)]
    struct Owner {
        version: u8,
        data_dir: PathBuf,
        pins: crate::daily::Pins,
    }
    if let Ok(store) = mnemosyne_platform::fs_sec::daily::Store::open()
        && let Some(raw) = store.bytes()
        && let Ok(owner) = serde_json::from_slice::<Owner>(raw)
        && owner.version == 2
    {
        require(owner.data_dir != data && owner.pins.data != key(data, true)?)?;
    }
    Ok(())
}

pub(crate) fn read(data: &Path) -> Result<Snapshot> {
    let (key, raw, sha256) = raw_record(data)?;
    Ok(Snapshot {
        key,
        sha256,
        members: parse(&raw)?,
    })
}

fn target(q: &Query) -> Result<Target> {
    q.validate_static().map_err(|_| CONFLICT)?;
    require(
        q.backend == mnemosyne_protocol::overview::OverviewBackend::File
            && crate::overview::valid_paths(q),
    )?;
    let t = Target::open(
        Path::new(&q.workspace_root),
        Some(Path::new(&q.data_dir)),
        Some(Path::new(&q.runtime_dir)),
    )?;
    Ok(t)
}

fn check_binding(r: &Receipt, q: &Query, t: &Target, kind: Kind) -> Result<()> {
    require(
        r.project == q.project_id
            && r.workspace == q.workspace_id
            && r.root_key == t.key
            && r.source_key == t.key
            && r.client == layout(kind)?.0
            && r.role == Role::Read
            && r.principal_hash == digest(q.principal_id.as_bytes()),
    )
}

fn check_files(t: &Target, q: &Query, m: &Member) -> Result<()> {
    let d = &t.paths.data_dir;
    let r = &m.receipt;
    check_binding(r, q, t, m.client)?;
    install::verify_readonly_installed_dirs(&t.root, &t.key, m.client)?;
    require(
        m.principal_id == q.principal_id
            && role(d, r)? == m.role_key
            && slot_key(d, m.selector)? == m.slot_key
            && observe::inspect_workspace_files(&t.root, &t.key, r)
                == mnemosyne_protocol::overview::OverviewFilesState::Matched,
    )?;
    let files = packet(t, m.client, m.selector, &m.extra_args)?;
    require(
        files.len() == r.files.len()
            && files
                .iter()
                .zip(&r.files)
                .all(|(f, (_, h))| digest(f.as_bytes()) == *h),
    )
}

pub(crate) struct Observation {
    pub(crate) receipt_key: String,
    pub(crate) receipt_sha256: String,
    pub(crate) members: Vec<ObservedMember>,
}

pub(crate) struct ObservedMember {
    pub(crate) client: Kind,
    pub(crate) principal_id: Uuid,
    pub(crate) selector: Uuid,
    pub(crate) slot_key: String,
    pub(crate) digest: String,
    pub(crate) matched: bool,
}

/// Local delivery evidence only. An inaccessible member stays in the roster
/// with its original digest; the other member can still be examined.
pub(crate) fn inspect(query: &Query) -> Result<Observation> {
    let t = target(query)?;
    let d = &t.paths.data_dir;
    let s = read(d)?;
    let mut members = Vec::new();
    for m in &s.members {
        let mut q = query.clone();
        q.principal_id = m.principal_id;
        check_binding(&m.receipt, &q, &t, m.client)?;
        members.push(ObservedMember {
            client: m.client,
            principal_id: m.principal_id,
            selector: m.selector,
            slot_key: m.slot_key.clone(),
            digest: m.delivery_sha256()?,
            matched: check_files(&t, &q, m).is_ok(),
        });
    }
    require(record_id(&d.join(RECORD))? == (s.key.clone(), s.sha256.clone()))?;
    Ok(Observation {
        receipt_key: s.key,
        receipt_sha256: s.sha256,
        members,
    })
}

fn inspect_member(query: &Query, client: Kind) -> Result<Member> {
    let t = target(query)?;
    let data = &t.paths.data_dir;
    let s = read(data)?;
    let m = s
        .members
        .into_iter()
        .find(|m| m.client == client)
        .ok_or(CONFLICT)?;
    check_files(&t, query, &m)?;
    // The other member may change concurrently, including the outer receipt key.
    require(read(data)?.members.contains(&m))?;
    Ok(m)
}

fn parent(t: &Target, kind: Kind) -> Result<PathBuf> {
    Ok(t.root
        .join(layout(kind)?.2[0])
        .parent()
        .ok_or(PATH)?
        .to_owned())
}
fn vacancy(t: &Target, kind: Kind) -> Result<()> {
    let (_, delivery, files) = layout(kind)?;
    install::verify_readonly_installed_dirs(&t.root, &t.key, kind)?;
    require(
        files.iter().all(|rel| absent(&t.root.join(rel)))
            && (delivery != Delivery::Plugin || absent(&parent(t, kind)?)),
    )
}

pub(crate) async fn preflight_add(
    query: &Query,
    client: Kind,
    deadline: tokio::time::Instant,
) -> Result<()> {
    let t = target(query)?;
    vacancy(&t, client)?;
    install::verify_readonly_installed_git_before(&t.root, &t.key, client, deadline).await?;
    vacancy(&t, client)
}

/// The durable intent carries only IDs, object keys and bounded metadata.
/// No configuration payload, secrets or caller-chosen paths are persisted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Staged {
    pub(crate) operation_id: Uuid,
    pub(crate) client: Kind,
    pub(crate) change: Edit,
    lock_key: String,
    data_key: String,
    staging_key: String,
    before: FileId,
    after: FileId,
    old: Option<Receipt>,
    new: Option<Member>,
}

fn file_id(path: &Path) -> Result<FileId> {
    let k = key(path, false)?;
    let raw = read_existing_workspace_private_file(path, 16384).map_err(|_| CONFLICT)?;
    require(key(path, false)? == k)?;
    Ok((k, digest(&raw)))
}
fn verify_lock(held: &HeldLockRef<'_>, data: &Path) -> Result<()> {
    require(observe::lock_still_matches(
        held.file,
        &data.join("workspace-config.lock"),
        held.key,
    ))
}

fn stage_dir(t: &Target, id: Uuid) -> PathBuf {
    t.root.join(".git").join(format!("mnemosyne-delivery-{id}"))
}
fn record_stage(data: &Path, id: Uuid) -> PathBuf {
    // The v2 record belongs on D's volume. Use a hidden, non-token name
    // under its existing private slot directory so an interrupted offline
    // change does not invalidate the strict top-level data directory audit.
    data.join("agent-credentials")
        .join(format!(".workspace-config-{id}.stage"))
}

fn empty_receipt(q: &Query, t: &Target, kind: Kind, op: Uuid) -> Result<Receipt> {
    let (client, _, _) = layout(kind)?;
    let p = parent(t, kind)?;
    // Stage any missing directory chain below .git. The first rename of
    // a managed directory is permitted only after recording its leaf key.
    let leaf = if absent(&p) {
        let staged = stage_dir(t, op).join("leaf");
        require(absent(&staged))?;
        fs::create_dir(&staged).map_err(|_| CONFLICT)?;
        staged
    } else {
        require(kind == Kind::Codex)?;
        p
    };
    Ok(Receipt {
        client,
        role: Role::Read,
        project: q.project_id,
        workspace: q.workspace_id,
        source_key: t.key.clone(),
        root_key: t.key.clone(),
        parent_key: key(&leaf, true)?,
        principal_hash: digest(q.principal_id.as_bytes()),
        files: Vec::new(),
    })
}

fn new_role(data: &Path, receipt: &Receipt, op: Uuid) -> Result<String> {
    let path = data.join(format!("workspace-role-{}.json", receipt.principal_hash));
    require(absent(&path))?;
    let raw =
        serde_json::to_vec(&(receipt.project, receipt.client, Role::Read)).map_err(|_| CONFLICT)?;
    let tmp = role_stage(data, op);
    require(absent(&tmp))?;
    write_private_file_atomic(&tmp, &raw).map_err(|_| CONFLICT)?;
    inspect_private_single_link_key(&tmp).map_err(|_| CONFLICT)
}

fn role_stage(d: &Path, op: Uuid) -> PathBuf {
    d.join("agent-credentials")
        .join(format!(".workspace-role-{op}.stage"))
}

/// The caller has already durably recorded the operation identity and verified
/// grant / issuance facts. Staging does not replace any live file or receipt.
pub(crate) fn stage(
    held: HeldLockRef<'_>,
    query: &Query,
    client: Kind,
    change: Edit,
    operation_id: Uuid,
) -> Result<Staged> {
    require(!operation_id.is_nil())?;
    let t = target(query)?;
    let d = &t.paths.data_dir;
    verify_lock(&held, d)?;
    let (before_key, raw, before_digest) = raw_record(d)?;
    let (old, mut members, next) = if change == Edit::Convert {
        let r = observe::validate_receipt(&raw).ok_or(CONFLICT)?;
        check_binding(&r, query, &t, client)?;
        install::verify_readonly_installed_dirs(&t.root, &t.key, client)?;
        require(
            observe::inspect_workspace_files(&t.root, &t.key, &r)
                == mnemosyne_protocol::overview::OverviewFilesState::Matched,
        )?;
        let details =
            super::installed_reader_details(&t.root, d, &t.runtime, client).ok_or(CONFLICT)?;
        let id = details.selector;
        let m = Member {
            client,
            principal_id: query.principal_id,
            selector: id,
            slot_key: slot_key(d, id)?,
            extra_args: details.extra_args,
            role_key: role(d, &r)?,
            receipt: r.clone(),
        };
        (Some(r), vec![], Some(m))
    } else {
        let mut members = parse(&raw)?;
        require(members.iter().all(|m| {
            m.receipt.project == query.project_id
                && m.receipt.workspace == query.workspace_id
                && m.receipt.root_key == t.key
        }))?;
        match change {
            Edit::Add(id) => {
                require(
                    members.len() == 1
                        && !id.is_nil()
                        && members[0].client != client
                        && members[0].principal_id != query.principal_id
                        && members[0].selector != id,
                )?;
                let slot_key = slot_key(d, id)?;
                vacancy(&t, client)?;
                let staging = stage_dir(&t, operation_id);
                require(absent(&staging) && absent(&record_stage(d, operation_id)))?;
                ensure_private_dir(&staging).map_err(|_| PATH)?;
                let receipt = empty_receipt(query, &t, client, operation_id)?;
                let role_key = new_role(d, &receipt, operation_id)?;
                let m = Member {
                    client,
                    principal_id: query.principal_id,
                    selector: id,
                    slot_key,
                    extra_args: Vec::new(),
                    role_key,
                    receipt,
                };
                (None, members, Some(m))
            }
            Edit::Replace(_) | Edit::Remove => {
                let i = members
                    .iter()
                    .position(|m| m.client == client && m.principal_id == query.principal_id)
                    .ok_or(CONFLICT)?;
                let mut m = members.remove(i);
                let old = m.receipt.clone();
                check_binding(&old, query, &t, client)?;
                let next = if let Edit::Replace(id) = change {
                    require(
                        !id.is_nil()
                            && m.selector != id
                            && members.iter().all(|p| p.selector != id),
                    )?;
                    check_files(&t, query, &m)?;
                    m.selector = id;
                    m.slot_key = slot_key(d, id)?;
                    Some(m)
                } else {
                    require(!members.is_empty() && role(d, &old)? == m.role_key)?;
                    None
                };
                (Some(old), members, next)
            }
            Edit::Convert => return Err(CONFLICT),
        }
    };
    let staging = stage_dir(&t, operation_id);
    let staged = record_stage(d, operation_id);
    if !matches!(change, Edit::Add(_)) {
        require(absent(&staging) && absent(&staged))?;
        ensure_private_dir(&staging).map_err(|_| PATH)?;
    }
    let staging_key = key(&staging, true)?;
    let mut new = next;
    if let Some(m) = &mut new {
        let files = packet(&t, client, m.selector, &m.extra_args)?;
        let mut ids = Vec::new();
        for (i, bytes) in files.iter().enumerate() {
            let hash = digest(bytes.as_bytes());
            if let Some(original) = old.as_ref().and_then(|r| r.files.get(i))
                && original.1 == hash
            {
                ids.push(original.clone());
                continue;
            }
            let path = staging.join(i.to_string());
            require(key(&staging, true)? == staging_key && absent(&path))?;
            write_private_file_atomic(&path, bytes.as_bytes()).map_err(|_| CONFLICT)?;
            let id = file_id(&path)?;
            require(id.1 == hash)?;
            ids.push(id);
        }
        m.receipt.files = ids;
        members.push(m.clone());
        members.sort_by_key(|m| m.client == Kind::Antigravity);
    }
    let receipt = serde_json::to_vec(&Envelope {
        version: 2,
        members,
    })
    .map_err(|_| CONFLICT)?;
    parse(&receipt)?;
    require(raw_record(d)? == (before_key.clone(), raw, before_digest.clone()) && absent(&staged))?;
    verify_lock(&held, d)?;
    write_private_file_atomic(&staged, &receipt).map_err(|_| CONFLICT)?;
    let (k, bytes, h) =
        read_private_single_link_with_identity(&staged, LIMIT).map_err(|_| CONFLICT)?;
    require(bytes == receipt)?;
    Ok(Staged {
        operation_id,
        client,
        change,
        lock_key: held.key.into(),
        data_key: key(d, true)?,
        staging_key,
        before: (before_key, before_digest),
        after: (k, h),
        old,
        new,
    })
}

fn record_id(path: &Path) -> Result<FileId> {
    let (id, _, h) = read_private_single_link_with_identity(path, LIMIT).map_err(|_| CONFLICT)?;
    Ok((id, h))
}

impl Staged {
    fn guard(&self, t: &Target, held: &HeldLockRef<'_>) -> Result<()> {
        let d = &t.paths.data_dir;
        verify_lock(held, d)?;
        require(
            held.key == self.lock_key
                && key(d, true)? == self.data_key
                && key(&t.root, true)? == t.key
                && !self.operation_id.is_nil(),
        )?;
        let id = record_id(&d.join(RECORD))?;
        require(id == self.before || id == self.after)
    }

    fn validate(&self, t: &Target, q: &Query) -> Result<()> {
        let d = &t.paths.data_dir;
        if let Some(old) = &self.old {
            check_binding(old, q, t, self.client)?;
            require(
                observe::validate_receipt(&serde_json::to_vec(old).map_err(|_| CONFLICT)?).as_ref()
                    == Some(old),
            )?;
        }
        if let Some(m) = &self.new {
            validate_member(m)?;
            check_binding(&m.receipt, q, t, self.client)?;
            require(
                m.principal_id == q.principal_id
                    && m.client == self.client
                    && slot_key(d, m.selector)? == m.slot_key
                    && (matches!(self.change, Edit::Add(_)) || role(d, &m.receipt)? == m.role_key)
                    && self
                        .old
                        .as_ref()
                        .is_none_or(|r| r.parent_key == m.receipt.parent_key),
            )?;
            let rendered = packet(t, self.client, m.selector, &m.extra_args)?;
            require(
                rendered
                    .iter()
                    .zip(&m.receipt.files)
                    .all(|(bytes, (_, h))| digest(bytes.as_bytes()) == *h),
            )?;
        }
        require(match self.change {
            Edit::Convert => self.old.is_some() && self.new.is_some(),
            Edit::Add(id) => {
                self.old.is_none() && self.new.as_ref().is_some_and(|m| m.selector == id)
            }
            Edit::Replace(id) => {
                self.old.is_some() && self.new.as_ref().is_some_and(|m| m.selector == id)
            }
            Edit::Remove => self.old.is_some() && self.new.is_none(),
        })?;
        let (k, raw, h) = raw_record(d)?;
        let id = (k, h);
        let staged = record_stage(d, self.operation_id);
        let members = if id == self.after {
            require(absent(&staged))?;
            parse(&raw)?
        } else {
            require(id == self.before && record_id(&staged)? == self.after)?;
            let staged_bytes =
                read_existing_private_data_file(&staged, LIMIT).map_err(|_| CONFLICT)?;
            require(digest(&staged_bytes) == self.after.1)?;
            let after = parse(&staged_bytes)?;
            let unchanged = |v: Vec<Member>| {
                v.into_iter()
                    .filter(|m| m.client != self.client)
                    .collect::<Vec<_>>()
            };
            if self.change == Edit::Convert {
                require(observe::validate_receipt(&raw) == self.old && after.len() == 1)?;
            } else {
                let before = parse(&raw)?;
                require(
                    before
                        .iter()
                        .find(|m| m.client == self.client)
                        .map(|m| &m.receipt)
                        == self.old.as_ref()
                        && unchanged(before) == unchanged(after.clone()),
                )?;
            }
            after
        };
        require(members.iter().find(|m| m.client == self.client) == self.new.as_ref())
    }

    fn publish_record(&self, t: &Target, held: &HeldLockRef<'_>) -> Result<()> {
        self.guard(t, held)?;
        let d = &t.paths.data_dir;
        let dest = d.join(RECORD);
        if record_id(&dest)? == self.after {
            return Ok(());
        }
        let source = record_stage(d, self.operation_id);
        require(record_id(&source)? == self.after && record_id(&dest)? == self.before)?;
        fs::rename(source, &dest).map_err(|_| CONFLICT)?;
        require(record_id(&dest)? == self.after)
    }

    fn publish_add_metadata(&self, t: &Target, held: &HeldLockRef<'_>) -> Result<()> {
        let m = self.new.as_ref().ok_or(CONFLICT)?;
        let d = &t.paths.data_dir;
        let p = parent(t, self.client)?;
        let staging = stage_dir(t, self.operation_id);
        let leaf = staging.join("leaf");
        let role_src = role_stage(d, self.operation_id);
        let role_dest = d.join(format!("workspace-role-{}.json", m.receipt.principal_hash));
        install::verify_readonly_installed_dirs(&t.root, &t.key, self.client)?;
        if !absent(&leaf) {
            self.guard(t, held)?;
            require(
                record_id(&d.join(RECORD))? == self.before
                    && key(&leaf, true)? == m.receipt.parent_key
                    && key(&staging, true)? == self.staging_key
                    && absent(&p),
            )?;
            let dirs = p
                .ancestors()
                .skip(1)
                .take_while(|d| *d != t.root)
                .collect::<Vec<_>>();
            for dir in dirs.into_iter().rev() {
                if absent(dir) {
                    fs::create_dir(dir).map_err(|_| CONFLICT)?;
                }
                key(dir, true)?;
            }
            self.guard(t, held)?;
            vacancy(t, self.client)?;
            require(absent(&p) && key(&leaf, true)? == m.receipt.parent_key)?;
            fs::rename(&leaf, &p).map_err(|_| CONFLICT)?;
        }
        require(key(&p, true)? == m.receipt.parent_key)?;
        if !absent(&role_src) {
            self.guard(t, held)?;
            require(
                record_id(&d.join(RECORD))? == self.before && key(&role_src, false)? == m.role_key,
            )?;
            if absent(&role_dest) {
                let (k, bytes, _) =
                    read_private_single_link_with_identity(&role_src, 256).map_err(|_| CONFLICT)?;
                require(
                    k == m.role_key
                        && bytes
                            == serde_json::to_vec(&(
                                m.receipt.project,
                                m.receipt.client,
                                Role::Read,
                            ))
                            .map_err(|_| CONFLICT)?,
                )?;
                fs::hard_link(&role_src, &role_dest).map_err(|_| CONFLICT)?;
            }
            require(key(&role_dest, false)? == m.role_key && key(&role_src, false)? == m.role_key)?;
            fs::remove_file(role_src).map_err(|_| CONFLICT)?;
        }
        require(role(d, &m.receipt)? == m.role_key)
    }

    fn publish_files(&self, t: &Target, held: &HeldLockRef<'_>) -> Result<()> {
        let names = layout(self.client)?.2;
        let parent = parent(t, self.client)?;
        let staging = stage_dir(t, self.operation_id);
        let old = self.old.as_ref();
        let new = self.new.as_ref().map(|m| &m.receipt);
        let pk = &new.or(old).ok_or(CONFLICT)?.parent_key;
        let d = &t.paths.data_dir;
        let complete = record_id(&d.join(RECORD))? == self.after;
        let guard = || -> Result<()> {
            self.guard(t, held)?;
            install::verify_readonly_installed_dirs(&t.root, &t.key, self.client)?;
            require(key(&parent, true)? == *pk)
        };
        if self.change == Edit::Remove {
            if absent(&parent) {
                return Ok(());
            }
            guard()?;
            let r = old.ok_or(CONFLICT)?;
            // Validate the entire target before unlinking anything. Missing files
            // are acceptable after an interruption or explicit manual cleanup.
            for (rel, id) in names.iter().zip(&r.files) {
                let dest = t.root.join(rel);
                require(absent(&dest) || (!complete && file_id(&dest)? == *id))?;
            }
            for (rel, id) in names.iter().zip(&r.files).rev() {
                let dest = t.root.join(rel);
                if !absent(&dest) {
                    guard()?;
                    require(!complete && file_id(&dest)? == *id)?;
                    fs::remove_file(dest).map_err(|_| CONFLICT)?;
                }
            }
            if self.client == Kind::Antigravity {
                guard()?;
                fs::remove_dir(parent).map_err(|_| CONFLICT)?;
            }
            return Ok(());
        }
        guard()?;
        let new = new.ok_or(CONFLICT)?;
        // Validate all unchanged objects before replacing the first object.
        let mut outstanding = false;
        for (i, (rel, expected)) in names.iter().zip(&new.files).enumerate() {
            let dest = t.root.join(rel);
            let src = staging.join(i.to_string());
            let prior = old.and_then(|r| r.files.get(i));
            if !absent(&dest) && key(&dest, false)? == expected.0 {
                if !absent(&src) {
                    // Interrupted between no-overwrite hard link and unlink.
                    guard()?;
                    require(
                        prior.is_none()
                            && !outstanding
                            && !complete
                            && key(&staging, true)? == self.staging_key
                            && key(&src, false)? == expected.0
                            && key(&dest, false)? == expected.0,
                    )?;
                    fs::remove_file(&src).map_err(|_| CONFLICT)?;
                }
                require(file_id(&dest)? == *expected && (!outstanding || prior == Some(expected)))?;
                continue;
            }
            require(
                (!complete || self.change == Edit::Convert)
                    && key(&staging, true)? == self.staging_key
                    && file_id(&src)? == *expected,
            )?;
            match prior {
                Some(id) => require(file_id(&dest)? == *id && id != expected)?,
                None => require(absent(&dest))?,
            }
            outstanding = true;
        }
        for (i, (rel, expected)) in names.iter().zip(&new.files).enumerate() {
            let src = staging.join(i.to_string());
            let dest = t.root.join(rel);
            if absent(&src) {
                require(file_id(&dest)? == *expected)?;
                continue;
            }
            guard()?;
            require(key(&staging, true)? == self.staging_key && file_id(&src)? == *expected)?;
            if let Some(prior) = old.and_then(|r| r.files.get(i)) {
                require(file_id(&dest)? == *prior && prior != expected)?;
                fs::rename(&src, &dest).map_err(|_| CONFLICT)?;
            } else {
                fs::hard_link(&src, &dest).map_err(|_| CONFLICT)?;
                require(key(&dest, false)? == expected.0 && key(&src, false)? == expected.0)?;
                fs::remove_file(&src).map_err(|_| CONFLICT)?;
            }
            require(file_id(&dest)? == *expected)?;
        }
        Ok(())
    }
}

/// Idempotent, forward-only completion under the original configuration lock.
/// Conversion publishes the v2 envelope first so old installers fail closed.
pub(crate) fn publish(held: HeldLockRef<'_>, query: &Query, plan: &Staged) -> Result<Snapshot> {
    let t = target(query)?;
    plan.guard(&t, &held)?;
    plan.validate(&t, query)?;
    let staging = stage_dir(&t, plan.operation_id);
    if !absent(&staging) {
        verify_private_dir(&staging).map_err(|_| CONFLICT)?;
        require(key(&staging, true)? == plan.staging_key)?;
    }
    if plan.change == Edit::Convert {
        plan.publish_record(&t, &held)?;
    }
    if matches!(plan.change, Edit::Add(_)) {
        plan.publish_add_metadata(&t, &held)?;
    }
    plan.publish_files(&t, &held)?;
    if let Some(m) = &plan.new {
        check_files(&t, query, m)?;
    }
    plan.publish_record(&t, &held)?;
    if !absent(&staging) {
        require(key(&staging, true)? == plan.staging_key)?;
        fs::remove_dir(&staging).map_err(|_| CONFLICT)?;
    }
    plan.guard(&t, &held)?;
    let result = read(&t.paths.data_dir)?;
    require(result.key == plan.after.0 && result.sha256 == plan.after.1)?;
    Ok(result)
}

/// For a shared installation, match the entire generated argv and the private
/// target before the bridge gets any opportunity to load the selected slot.
/// Re-check after the local observation to fence concurrent target changes.
pub(crate) fn check_bridge(
    data: &Path,
    runtime: Option<&Path>,
    client: Option<Client>,
    selector: Uuid,
    args: impl IntoIterator<Item = std::ffi::OsString>,
    resolve: impl Fn(&Path, &Path, Kind) -> Result<Query>,
) -> Result<()> {
    let Some(selected) = client else {
        return require_legacy_or_absent(data);
    };
    let (_, raw, _) = raw_record(data)?;
    let members = parse(&raw)?;
    let kind = match selected {
        Client::Codex => Kind::Codex,
        Client::Antigravity => Kind::Antigravity,
    };
    let m = members
        .into_iter()
        .find(|m| m.client == kind && m.selector == selector)
        .ok_or(CONFLICT)?;
    let runtime = runtime.ok_or(PATH)?;
    let q = resolve(data, runtime, kind)?;
    let t = target(&q)?;
    require(t.paths.data_dir == data && t.runtime == runtime && m.principal_id == q.principal_id)?;
    let id = selector.to_string();
    let mut expected = vec![
        "--data-dir",
        adapters::literal(data)?,
        "--runtime-dir",
        adapters::literal(runtime)?,
        "--credential-backend",
        "file",
        "mcp",
        "--agent-credential",
        &id,
        "--managed-client",
        marker(kind)?,
    ];
    expected.extend(m.extra_args.iter().map(String::as_str));
    require(
        args.into_iter()
            .eq(expected.into_iter().map(std::ffi::OsString::from)),
    )?;
    require(inspect_member(&q, kind)? == m && resolve(data, runtime, kind)? == q)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Change {
    Convert,
    Add,
    Reissue,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    change: Change,
    client: Kind,
    principal_id: Uuid,
    selector: Uuid,
    operation_id: Uuid,
    before: FileId,
    lock_key: String,
    staged: Option<Staged>,
}

impl Plan {
    pub(crate) fn matches(
        &self,
        client: Kind,
        principal: Uuid,
        change: Change,
        id: Option<Uuid>,
    ) -> bool {
        self.change == change
            && self.client == client
            && self.principal_id == principal
            && Some(self.selector) == id
    }

    pub(crate) fn source(&self) -> (&str, &str) {
        (&self.before.0, &self.before.1)
    }

    /// Conversion can resume when the outer receipt has already been replaced.
    /// Reconstruct the v1 digest from the pinned old receipt and exact role
    /// object, never from whichever configuration happens to be visible now.
    pub(crate) fn staged_conversion(&self, slot_key: &str, delivery_hash: &str) -> Result<bool> {
        let Some(s) = &self.staged else {
            return Ok(false);
        };
        let m = s.new.as_ref().ok_or(CONFLICT)?;
        let old = s.old.as_ref().ok_or(CONFLICT)?;
        let role =
            serde_json::to_vec(&(old.project, old.client, Role::Read)).map_err(|_| CONFLICT)?;
        let compact =
            serde_json::to_vec(&[&self.before.0, &self.before.1, &m.role_key, &digest(&role)])
                .map_err(|_| CONFLICT)?;
        require(
            self.change == Change::Convert
                && self.before.1 == digest(&serde_json::to_vec(old).map_err(|_| CONFLICT)?)
                && m.slot_key == slot_key
                && digest(&compact) == delivery_hash,
        )?;
        Ok(true)
    }
}

/// Only capture evidence during preview. The operation ID here scopes local
/// staging names and is nested inside the caller's separate service intent.
pub(crate) fn plan(query: &Query, client: Kind, change: Change, selector: Uuid) -> Result<Plan> {
    let t = target(query)?;
    let d = &t.paths.data_dir;
    require(!selector.is_nil() && !query.principal_id.is_nil())?;
    let (key, raw, h) = raw_record(d)?;
    let (_, lock_key) = mnemosyne_platform::fs_sec::daily::open_existing_config_lock_with_key(d)
        .map_err(|_| CONFLICT)?;
    match change {
        Change::Convert => {
            let r = observe::validate_receipt(&raw).ok_or(CONFLICT)?;
            check_binding(&r, query, &t, client)?;
            require(super::installed_reader(&t.root, d, &t.runtime, client) == Some(selector))?;
        }
        Change::Add => {
            let list = parse(&raw)?;
            require(
                list.len() == 1
                    && list[0].client != client
                    && list[0].principal_id != query.principal_id
                    && list[0].selector != selector,
            )?;
            vacancy(&t, client)?;
        }
        Change::Reissue | Change::Remove => {
            let list = parse(&raw)?;
            let m = list
                .iter()
                .find(|m| m.client == client && m.principal_id == query.principal_id)
                .ok_or(CONFLICT)?;
            check_binding(&m.receipt, query, &t, client)?;
            if change == Change::Remove {
                require(list.len() == 2 && m.selector == selector)?;
            } else {
                require(list.iter().all(|m| m.selector != selector))?;
            }
        }
    }
    Ok(Plan {
        change,
        client,
        principal_id: query.principal_id,
        selector,
        operation_id: Uuid::new_v4(),
        before: (key, h),
        lock_key,
        staged: None,
    })
}

/// Daily holds the exclusive configuration lock for the entire operation. This
/// opens a metadata handle to verify its identity without taking a second lock.
pub(crate) fn apply(
    query: &Query,
    plan: &mut Plan,
    mut save: impl FnMut(&Plan) -> Result<()>,
) -> Result<()> {
    let t = target(query)?;
    let d = &t.paths.data_dir;
    require(
        query.principal_id == plan.principal_id
            && !plan.selector.is_nil()
            && !plan.operation_id.is_nil(),
    )?;
    let (f, k) = mnemosyne_platform::fs_sec::daily::open_existing_config_lock_with_key(d)
        .map_err(|_| CONFLICT)?;
    require(k == plan.lock_key)?;
    let held = || HeldLockRef { file: &f, key: &k };
    let edit = match plan.change {
        Change::Convert => Edit::Convert,
        Change::Add => Edit::Add(plan.selector),
        Change::Reissue => Edit::Replace(plan.selector),
        Change::Remove => Edit::Remove,
    };
    if plan.staged.is_none() {
        require(record_id(&d.join(RECORD))? == plan.before)?;
        // A crash during staging may leave unpublished private files. They
        // were never bound by the durable callback. Do not adopt or remove them.
        if !absent(&stage_dir(&t, plan.operation_id))
            || !absent(&record_stage(d, plan.operation_id))
            || !absent(&role_stage(d, plan.operation_id))
        {
            plan.operation_id = Uuid::new_v4();
        }
        let staged = stage(held(), query, plan.client, edit, plan.operation_id)?;
        require(staged.before == plan.before)?;
        plan.staged = Some(staged);
    }
    let s = plan.staged.as_ref().ok_or(CONFLICT)?;
    require(
        s.operation_id == plan.operation_id
            && s.before == plan.before
            && s.change == edit
            && s.client == plan.client
            && s.lock_key == plan.lock_key
            && s.new.as_ref().is_none_or(|m| m.selector == plan.selector),
    )?;
    // No durable callback for an inconsistent staging record. Recheck under
    // the same lock again inside publish after the callback.
    s.guard(&t, &held())?;
    s.validate(&t, query)?;
    save(plan)?;
    publish(held(), query, s)?;
    Ok(())
}
