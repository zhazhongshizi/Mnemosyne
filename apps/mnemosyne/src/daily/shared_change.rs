//! A single operation crosses the service transaction and local delivery.
//! No reconcile path creates an agent, issues a credential, or starts the service.
use super::*;
use mnemosyne_daemon::reissue as backend;
use mnemosyne_platform::CredentialManager;
use mnemosyne_protocol::daily_reader::{DailyReissuePhase as Phase, MAX_READER_TTL_SECONDS as TTL};
#[path = "shared_offline.rs"]
mod offline;
pub(in crate::daily::park::resume) use offline::maintenance;
pub(super) use offline::run as offline;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Convert,
    Adding,
    Add,
    Remove,
    Reissue,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    version: u8,
    kind: Kind,
    operation_id: Uuid,
    instance: Uuid,
    client: Client,
    principal: Option<Uuid>,
    objects: Objects,
    endpoint_key: Option<String>,
    parked: Option<(String, String)>,
    members: Vec<Member>,
    before: Option<Evidence>,
    change: Option<ReaderChange>,
    approved_ttl_seconds: Option<u32>,
    plan: Option<delivery::Plan>,
    new_slot_key: Option<String>,
    predecessor_slot_key: Option<String>,
    next_profile_sha256: Option<String>,
    next_handoff_sha256: Option<String>,
}
impl Intent {
    fn delivery_change(&self) -> R<delivery::Change> {
        Ok(match self.kind {
            Kind::Add => delivery::Change::Add,
            Kind::Remove => delivery::Change::Remove,
            Kind::Reissue => delivery::Change::Reissue,
            Kind::Convert => delivery::Change::Convert,
            Kind::Adding => return Err(INSPECT),
        })
    }
    fn initial(site: &Site, s: &Store, t: &Roster, client: Client, operation_id: Uuid) -> R<Self> {
        let parked = match s.handoff_bytes() {
            Some(raw) => Some((s.handoff_key().ok_or(BAD)?.into(), sha256_lower_hex(raw))),
            None => None,
        };
        let endpoint_key = if parked.is_none() {
            Some(inspect_private_single_link_key(&site.paths.endpoint_file).map_err(|_| BAD)?)
        } else {
            None
        };
        Ok(Self {
            version: 2,
            kind: Kind::Adding,
            operation_id,
            instance: t.expected_instance,
            client,
            principal: None,
            objects: Objects::capture(site, s)?,
            endpoint_key,
            parked,
            members: t.members.clone(),
            before: None,
            change: None,
            approved_ttl_seconds: None,
            plan: None,
            new_slot_key: None,
            predecessor_slot_key: None,
            next_profile_sha256: None,
            next_handoff_sha256: None,
        })
    }
    fn decode(s: &Store) -> R<Self> {
        let (_, raw) = s
            .delivery_pending()
            .or(s.reissue_pending())
            .ok_or(INSPECT)?;
        let p: Self = strict(raw)?;
        require(
            p.version == 2
                && p.client != Client::Unknown
                && !p.instance.is_nil()
                && !p.operation_id.is_nil()
                && valid_members(&p.members)
                && (p.kind == Kind::Reissue) == s.reissue_pending().is_some()
                && p.parked.is_some() == s.handoff_bytes().is_some()
                && p.endpoint_key.is_some() != p.parked.is_some()
                && p.endpoint_key.as_deref().is_none_or(Pins::valid_key)
                && p.principal.is_none_or(|id| !id.is_nil())
                && p.new_slot_key.as_deref().is_none_or(Pins::valid_key)
                && p.predecessor_slot_key
                    .as_deref()
                    .is_none_or(Pins::valid_key)
                && (p.predecessor_slot_key.is_none() || p.kind == Kind::Add)
                && p.next_profile_sha256
                    .as_deref()
                    .is_none_or(is_lowercase_hex_64)
                && p.next_handoff_sha256
                    .as_deref()
                    .is_none_or(is_lowercase_hex_64),
        )?;
        Ok(p)
    }
    fn check(&self, site: &Site, s: &Store, t: &Roster) -> R<()> {
        require(
            t.expected_instance == self.instance
                && (self.members == t.members
                    || self.next_profile_sha256.is_some()
                        && self.next_profile_sha256 == s.profile_sha256()),
        )?;
        if let Some(digest) = &self.next_profile_sha256 {
            require(
                matches!(self.kind, Kind::Convert | Kind::Add | Kind::Remove)
                    && sha256_lower_hex(&encode(&self.after(t)?)?) == *digest,
            )?;
        }
        let actual = Objects::capture(site, s)?;
        require(
            self.objects == actual
                || self.next_profile_sha256.as_ref() == Some(&actual.profile_sha256)
                    && actual.config_lock_key == self.objects.config_lock_key
                    && actual.auth_key == self.objects.auth_key
                    && actual.database_key == self.objects.database_key,
        )?;
        if let Some(key) = &self.endpoint_key {
            require(
                inspect_private_single_link_key(&site.paths.endpoint_file).as_ref() == Ok(key),
            )?;
        } else {
            let (key, digest) = self.parked.as_ref().ok_or(BAD)?;
            let raw = s.handoff_bytes().ok_or(BAD)?;
            let sha = sha256_lower_hex(raw);
            require(
                self.kind == Kind::Reissue
                    && ((s.handoff_key() == Some(key) && &sha == digest)
                        || self.next_handoff_sha256.as_ref() == Some(&sha)),
            )?;
            let h: Parked = strict(raw)?;
            h.check(site, s, t)?;
        }
        if let Some(c) = &self.change {
            let original = self.original(t);
            let before = self.before.as_ref().ok_or(BAD)?;
            if let Some(plan) = &self.plan {
                require(plan.source() == (&*before.receipt_key, &*before.receipt_sha256))?;
                require(plan.matches(
                    self.client,
                    c.principal_id,
                    self.delivery_change()?,
                    c.new_credential_id.or(c.old_credential_id),
                ))?;
            }
            require(
                c.valid()
                    && c.phase == Phase::Commit
                    && c.operation_id == self.operation_id
                    && Some(c.principal_id) == self.principal
                    && c.readers == reader_set(&original, before)?,
            )?;
            match (&c.action, self.kind) {
                (
                    ReaderAction::Add {
                        delivery_binding, ..
                    },
                    Kind::Add,
                ) => require(
                    original.binding(c.principal_id)? == *delivery_binding
                        && original.members[0].client != self.client,
                )?,
                (ReaderAction::Remove { .. }, Kind::Remove)
                | (ReaderAction::Reissue { .. }, Kind::Reissue) => {
                    require(original.selected(Some(self.client))?.principal_id == c.principal_id)?
                }
                _ => return Err(INSPECT),
            }
        } else {
            require(
                matches!(self.kind, Kind::Convert | Kind::Adding)
                    && self.members.len() == 1
                    && self.members[0].client != self.client
                    && match self.kind {
                        Kind::Convert => {
                            let e = self.before.as_ref().ok_or(BAD)?;
                            e.validate(t)?;
                            let m = &e.members[0];
                            let plan = self.plan.as_ref().ok_or(BAD)?;
                            self.principal.is_none()
                                && self.new_slot_key.is_none()
                                && self.approved_ttl_seconds.is_none()
                                && m.matched
                                && plan.source() == (&*e.receipt_key, &*e.receipt_sha256)
                                && plan.matches(
                                    m.client,
                                    m.principal_id,
                                    delivery::Change::Convert,
                                    Some(m.selector),
                                )
                        }
                        Kind::Adding => self.plan.is_none(),
                        _ => false,
                    },
            )?;
        }
        Ok(())
    }
    fn original(&self, t: &Roster) -> Roster {
        Roster {
            members: self.members.clone(),
            ..t.clone()
        }
    }
    fn after(&self, t: &Roster) -> R<Roster> {
        let mut next = self.original(t);
        match self.kind {
            Kind::Add => {
                next.members.push(Member {
                    client: self.client,
                    principal_id: self.principal.ok_or(BAD)?,
                });
                next.members
                    .sort_by_key(|m| m.client == Client::Antigravity);
            }
            Kind::Remove => next.members.retain(|m| m.client != self.client),
            _ => {}
        }
        require(valid_members(&next.members))?;
        Ok(next)
    }
    fn save(&self, s: &mut Store, allowed: &impl Fn() -> bool) -> R<()> {
        let replace = s.delivery_pending().is_some() || s.reissue_pending().is_some();
        s.save_change(self.kind == Kind::Reissue, replace, encode(self)?, allowed)
            .map_err(|_| UNKNOWN)
    }
    fn apply(&mut self, s: &mut Store, q: &Query, allowed: &impl Fn() -> bool) -> R<()> {
        let mut plan = self.plan.clone().ok_or(INSPECT)?;
        require(allowed())?;
        delivery::apply(q, &mut plan, |progress| {
            if self.kind == Kind::Convert {
                let old = &self.before.as_ref().ok_or(BAD)?.members[0];
                require(progress.staged_conversion(&old.slot_key, &old.digest)?)?;
            }
            if self.plan.as_ref() == Some(progress) {
                return require(allowed() && s.verify_daily_state().is_ok());
            }
            self.plan = Some(progress.clone());
            self.save(s, allowed)
        })
        .map_err(|_| CONFIG)?;
        // apply() persists the staged plan before publication. Publication has
        // no further local state to append, so verify that very same intent.
        require(self.plan.as_ref() == Some(&plan) && allowed())?;
        s.verify_daily_state().map_err(|_| UNKNOWN)
    }
    fn profile(&mut self, s: &mut Store, t: &Roster, allowed: &impl Fn() -> bool) -> R<()> {
        let bytes = encode(t)?;
        let sha = sha256_lower_hex(&bytes);
        if s.profile_sha256().as_ref() == Some(&sha) {
            return Ok(());
        }
        require(
            self.objects.profile_sha256 == s.profile_sha256().ok_or(BAD)?
                && s.profile_key() == Some(&self.objects.profile_key),
        )?;
        self.next_profile_sha256 = Some(sha);
        self.save(s, allowed)?;
        s.update_delivery_profile(bytes, allowed)
            .map_err(|_| UNKNOWN)?;
        require(Roster::parse(s.bytes().ok_or(BAD)?)? == *t)
    }
}
pub(super) fn allow_bridge(s: &Store, client: Client) -> R<()> {
    let p = Intent::decode(s)?;
    require(p.kind != Kind::Convert && p.client != client)
}

async fn manage(
    ctrl: &OverviewControl,
    t: &Roster,
    c: &ReaderChange,
    phase: Phase,
    end: Instant,
) -> R<ReaderChangeResult> {
    let id = Uuid::new_v4();
    let request = ReaderChange {
        phase,
        confirm: matches!(phase, Phase::Commit | Phase::CleanupUncommitted),
        ..c.clone()
    };
    BoundReaders::from_overview(ctrl)
        .map_err(|_| BAD)?
        .manage(id, proof(ctrl, t, id)?, request, end)
        .await
        .map_err(|_| UNKNOWN)
}
fn guard<'a>(
    site: &'a Site,
    ctrl: &'a OverviewControl,
    objects: &'a Objects,
    cancel: &'a AtomicBool,
    end: Instant,
) -> impl Fn() -> bool + 'a {
    move || {
        Instant::now() < end
            && !cancel.load(Ordering::Acquire)
            && ctrl.verify_unchanged().is_ok()
            && Store::open().is_ok_and(|s| site.pins(&s).is_ok())
            && inspect_existing_database_key(&site.paths.data_dir, &site.paths.db_file).as_ref()
                == Ok(&objects.database_key)
            && inspect_private_single_link_key(&site.paths.secret_file).as_ref()
                == Ok(&objects.auth_key)
            && verify_held_config_lock(&site.c, &site.paths.data_dir, &objects.config_lock_key)
    }
}
#[allow(clippy::too_many_arguments)]
async fn convert(
    site: &Site,
    s: &mut Store,
    t: &Roster,
    p: &mut Intent,
    ctrl: &OverviewControl,
    r: &mut Report,
    end: Instant,
    allowed: &impl Fn() -> bool,
) -> R<Evidence> {
    p.check(site, s, t)?;
    let original = p.before.as_ref().ok_or(BAD)?.members[0].clone();
    if !p
        .plan
        .as_ref()
        .ok_or(BAD)?
        .staged_conversion(&original.slot_key, &original.digest)
        .map_err(|_| BAD)?
    {
        let (delivery, selector, slot) = site.delivery()?;
        require(
            delivery.delivery_sha256 == original.digest
                && selector == original.selector
                && slot == original.slot_key,
        )?;
    }
    p.apply(s, &t.first(), allowed)?;
    let evidence = Evidence::sample(site, t, end).await?;
    let first = &evidence.members[0];
    require(
        first.matched && first.selector == original.selector && first.slot_key == original.slot_key,
    )?;
    p.profile(s, t, allowed)?;
    let f = query(ctrl, t, reader_set(t, &evidence)?, end).await?;
    require(f.admitted)?;
    let facts = &f.members[0].facts;
    // Convert has no second subject or grant. Expiry can prevent continuing
    // enrollment, but cannot undo a verified one-member v2 publication.
    if facts.status == DailyReaderStatus::Expired && facts.reissue_eligible {
        p.check(site, s, t)?;
        require(verify_new_reader_slot(&site.paths, first.selector)? == first.slot_key)?;
        s.clear_change(false, || allowed() && evidence.current(t))
            .map_err(|_| UNKNOWN)?;
        r.pending = false;
        r.client = Some(first.client);
        r.members = rows(&evidence, &f);
        r.approved_ttl_seconds = None;
        return Err("reader_expired");
    }
    require(facts.status == DailyReaderStatus::Active)?;
    ctrl.confirm_active_reader_project(evidence.members[0].selector, t.project_id, end, || {
        allowed() && evidence.current(t) && s.verify_daily_state().is_ok()
    })
    .await
    .map_err(|_| FAIL)?;
    p.kind = Kind::Adding;
    p.plan = None;
    p.before = Some(evidence.clone());
    p.objects = Objects::capture(site, s)?;
    p.next_profile_sha256 = None;
    p.save(s, allowed)?;
    Ok(evidence)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn online(
    mut s: Store,
    site: Site,
    t: Roster,
    convert_v1: bool,
    cmd: Command,
    r: &mut Report,
    end: Instant,
    cancel: &AtomicBool,
) -> R<()> {
    if s.handoff_bytes().is_some() {
        return Err("already_parked");
    }
    let client = r.client.ok_or(INVALID)?;
    let add = cmd.action == "add";
    if (add && (t.members.len() != 1 || t.members[0].client == client))
        || (cmd.action == "remove" && t.members.len() != 2)
    {
        return Err(INVALID);
    }
    if !add {
        t.selected(Some(client))?;
    }
    audit(&site, &t, true)?;
    let ctrl = control(&site, &s, &t, end).await?;
    let mut p = Intent::initial(&site, &s, &t, client, Uuid::new_v4())?;
    let objects = p.objects.clone();
    let allowed = guard(&site, &ctrl, &objects, cancel, end);
    let (set, mut evidence) = if convert_v1 {
        site.git(end).await?;
        let (old, selector, slot_key) = site.delivery()?;
        let principal_id = t.members[0].principal_id;
        let set = ReaderSet {
            project_id: t.project_id,
            workspace_id: t.workspace_id,
            members: vec![ReaderMember {
                principal_id,
                credential_id: selector,
                delivery_binding: t.binding(principal_id)?,
            }],
        };
        let plan = delivery::plan(
            &t.first(),
            t.members[0].client,
            delivery::Change::Convert,
            selector,
        )
        .map_err(|_| CONFIG)?;
        let (receipt_key, receipt_sha256) = plan.source();
        let evidence = Evidence {
            receipt_key: receipt_key.into(),
            receipt_sha256: receipt_sha256.into(),
            members: vec![Installed {
                client: t.members[0].client,
                principal_id,
                selector,
                slot_key,
                digest: old.delivery_sha256,
                matched: true,
            }],
        };
        p.kind = Kind::Convert;
        p.plan = Some(plan);
        (set, Some(evidence))
    } else {
        let e = Evidence::sample(&site, &t, end).await?;
        (reader_set(&t, &e)?, Some(e))
    };
    let facts = query(&ctrl, &t, set.clone(), end).await?;
    if let Some(e) = &evidence {
        r.members = rows(e, &facts)
    }
    if add && facts.members[0].facts.credential_kind == DailyReaderCredentialKind::Legacy {
        return Err("legacy_reader");
    }
    if !facts.admitted {
        return Err("reader_not_ready");
    }
    r.service = "running";
    if add {
        if facts.members[0].facts.status != DailyReaderStatus::Active
            || evidence.as_ref().is_some_and(|e| !e.members[0].matched)
        {
            return Err("reader_not_ready");
        }
        delivery::preflight_add(&t.first(), client, end)
            .await
            .map_err(|_| CONFIG)?;
        r.approved_ttl_seconds = Some(TTL);
    }
    // A preview never publishes an intent, creates an identity, or writes a slot.
    let mut target = None;
    if !add {
        let m = t.selected(Some(client))?;
        let f = facts
            .members
            .iter()
            .find(|f| f.member.principal_id == m.principal_id)
            .ok_or(BAD)?;
        let v = f.auth_version.ok_or(BAD)?;
        if cmd.action == "reissue" {
            if !f.facts.reissue_eligible {
                return Err("reader_not_ready");
            }
            let old = evidence
                .as_ref()
                .and_then(|e| e.members.iter().find(|m| m.client == client))
                .ok_or(BAD)?;
            if !old.matched
                || !verify_old_slot_ready_for_cleanup(&site.paths, old.selector, &old.slot_key)?
            {
                return Err(CONFIG);
            }
        }
        target = Some((m.principal_id, v));
    }
    s.verify_daily_state().map_err(|_| BAD)?;
    require(objects.matches(&site, &s) && allowed())?;
    if !cmd.confirm {
        r.result = "preview";
        r.reason = "confirmation_required";
        r.next = "confirm";
        return Ok(());
    }
    if add {
        p.before = evidence.clone();
        p.save(&mut s, &allowed)?;
        r.pending = true;
        if convert_v1 {
            evidence = Some(convert(&site, &mut s, &t, &mut p, &ctrl, r, end, &allowed).await?);
        }
        require(evidence.as_ref().is_some_and(|e| e.current(&t)) && allowed())?;
        let principal = BoundReaders::from_overview(&ctrl)
            .map_err(|_| BAD)?
            .create_agent(end)
            .await
            .map_err(|_| "unprivileged_agent_unknown")?;
        require(principal != t.members[0].principal_id && !principal.is_nil())?;
        p.principal = Some(principal);
        p.save(&mut s, &allowed)?;
    }
    p.before = evidence;
    let (principal_id, action) = if let Some((id, expected_auth_version)) = target {
        p.principal = Some(id);
        if cmd.action == "remove" {
            p.kind = Kind::Remove;
            (
                id,
                ReaderAction::Remove {
                    expected_auth_version,
                },
            )
        } else {
            p.kind = Kind::Reissue;
            (
                id,
                ReaderAction::Reissue {
                    expected_auth_version,
                    requested_ttl_seconds: TTL,
                },
            )
        }
    } else {
        p.kind = Kind::Add;
        let id = p.principal.ok_or(BAD)?;
        (
            id,
            ReaderAction::Add {
                delivery_binding: t.binding(id)?,
                requested_ttl_seconds: TTL,
            },
        )
    };
    let request = ReaderChange {
        readers: set,
        principal_id,
        operation_id: p.operation_id,
        action,
        phase: Phase::Prepare,
        old_credential_id: None,
        new_credential_id: None,
        confirm: false,
    };
    let prepared = manage(&ctrl, &t, &request, Phase::Prepare, end).await?;
    p.approved_ttl_seconds = prepared.approved_ttl_seconds;
    let commit = ReaderChange {
        old_credential_id: Some(prepared.old_credential_id),
        new_credential_id: prepared.new_credential_id,
        phase: Phase::Commit,
        confirm: true,
        ..request
    };
    p.change = Some(commit.clone());
    p.save(&mut s, &allowed)?;
    r.pending = true;
    p.check(&site, &s, &t)?;
    require(p.before.as_ref().is_some_and(|e| e.current(&t)) && allowed())?;
    let done = manage(&ctrl, &t, &commit, Phase::Commit, end).await?;
    require(done.approved_ttl_seconds == p.approved_ttl_seconds)?;
    finalize(&mut s, &site, &t, &mut p, Some(&ctrl), r, end, &allowed).await
}

#[allow(clippy::too_many_arguments)]
async fn finalize(
    s: &mut Store,
    site: &Site,
    t: &Roster,
    p: &mut Intent,
    ctrl: Option<&OverviewControl>,
    r: &mut Report,
    end: Instant,
    allowed: &impl Fn() -> bool,
) -> R<()> {
    p.check(site, s, t)?;
    r.db_revoked = Some(true);
    if p.kind == Kind::Remove {
        r.files_cleaned = Some(false)
    }
    r.approved_ttl_seconds = p.approved_ttl_seconds;
    let change = p.change.clone().ok_or(INSPECT)?;
    let before = p.before.clone().ok_or(BAD)?;
    let old = change.old_credential_id.ok_or(BAD)?;
    if p.kind == Kind::Add && p.predecessor_slot_key.is_none() {
        let file = site
            .paths
            .data_dir
            .join("agent-credentials")
            .join(format!("{old}.token"));
        if !is_not_found(&file) {
            let key = inspect_private_single_link_key(&file).map_err(|_| "old_slot_changed")?;
            require(verify_old_slot_ready_for_cleanup(&site.paths, old, &key)?)?;
            p.predecessor_slot_key = Some(key);
            p.save(s, allowed)?;
        }
    }
    let predecessor_key = p.predecessor_slot_key.clone();
    let old_key = before
        .members
        .iter()
        .find(|m| m.selector == old)
        .map(|m| m.slot_key.as_str())
        .or(predecessor_key.as_deref());
    if let Some(key) = old_key {
        verify_old_slot_ready_for_cleanup(&site.paths, old, key)?;
    }
    if let Some(id) = change.new_credential_id {
        let key = verify_new_reader_slot(&site.paths, id)?;
        if let Some(saved) = &p.new_slot_key {
            require(*saved == key)?
        } else {
            p.new_slot_key = Some(key);
            p.save(s, allowed)?;
        }
        if let Some(ctrl) = ctrl
            && p.kind == Kind::Add
        {
            let mut future = change.readers.clone();
            let member = ReaderMember {
                principal_id: change.principal_id,
                credential_id: id,
                delivery_binding: t.binding(change.principal_id)?,
            };
            if p.client == Client::Codex {
                future.members.insert(0, member)
            } else {
                future.members.push(member)
            }
            let f = query(ctrl, t, future, end).await?;
            require(f.admitted)?;
            if f.members.iter().any(|m| {
                m.member.credential_id == id && m.facts.status == DailyReaderStatus::Active
            }) {
                ctrl.confirm_active_reader_project(id, t.project_id, end, || {
                    allowed() && verify_new_reader_slot(&site.paths, id).ok() == p.new_slot_key
                })
                .await
                .map_err(|_| FAIL)?;
            }
        }
    }
    let next = p.after(t)?;
    let q = t.query(change.principal_id);
    if p.plan.is_none() {
        let original = p.original(t);
        let current = Evidence::inspect(&original)?;
        require(
            before.baseline(&current)
                && before.members.iter().zip(&current.members).all(|(a, b)| {
                    a.client == p.client && p.kind == Kind::Remove || !a.matched || b.matched
                }),
        )?;
        let action = p.delivery_change()?;
        p.plan = Some(
            delivery::plan(
                &q,
                p.client,
                action,
                change.new_credential_id.unwrap_or(old),
            )
            .map_err(|_| CONFIG)?,
        );
        p.save(s, allowed)?;
    }
    p.apply(s, &q, allowed)?;
    let evidence = Evidence::sample(site, &next, end).await?;
    for peer in before.members.iter().filter(|m| m.client != p.client) {
        require(evidence.members.contains(peer))?;
    }
    if let Some(id) = change.new_credential_id {
        require(evidence.members.iter().any(|m| {
            m.client == p.client
                && m.selector == id
                && m.matched
                && Some(&m.slot_key) == p.new_slot_key.as_ref()
        }))?;
    }
    if p.kind == Kind::Remove {
        r.files_cleaned = Some(true)
    }
    if p.kind != Kind::Reissue {
        p.profile(s, &next, allowed)?;
    }
    require(evidence.current(&next) && allowed())?;
    if let Some(key) = old_key {
        if verify_old_slot_ready_for_cleanup(&site.paths, old, key)? {
            CredentialManager::cleanup_revoked_agent_file_slot(
                &site.paths,
                CredentialId(old),
                Some(key),
            )
            .map_err(|_| "old_slot_cleanup_failed")?;
        }
    } else {
        // The predecessor was created privately by the daemon in this add.
        // It never has a role or a workspace delivery.
        require(
            p.kind == Kind::Add
                && is_not_found(
                    &site
                        .paths
                        .data_dir
                        .join("agent-credentials")
                        .join(format!("{old}.token")),
                ),
        )?;
    }
    let mut expired = false;
    if let Some(ctrl) = ctrl {
        let facts = query(ctrl, &next, reader_set(&next, &evidence)?, end).await?;
        require(facts.admitted)?;
        r.members = rows(&evidence, &facts);
        if let Some(id) = change.new_credential_id {
            let f = facts
                .members
                .iter()
                .find(|f| f.member.credential_id == id)
                .ok_or(BAD)?;
            if f.facts.status == DailyReaderStatus::Active {
                ctrl.confirm_active_reader_project(id, t.project_id, end, || {
                    allowed() && evidence.current(&next) && s.verify_daily_state().is_ok()
                })
                .await
                .map_err(|_| FAIL)?;
            } else {
                expired = true;
            }
        }
        r.service = "running";
    } else {
        let mut h: Parked = strict(s.handoff_bytes().ok_or(BAD)?)?;
        h.check(site, s, t)?;
        let mut updated = evidence.clone();
        for m in updated.members.iter_mut().filter(|m| m.client != p.client) {
            m.matched = h
                .delivery
                .members
                .iter()
                .find(|peer| peer.client == m.client)
                .ok_or(BAD)?
                .matched;
        }
        if h.delivery != updated {
            require(h.delivery.baseline(&before))?;
            h.delivery = updated;
            let bytes = encode(&h)?;
            p.next_handoff_sha256 = Some(sha256_lower_hex(&bytes));
            p.save(s, allowed)?;
            s.replace_handoff_bytes(false, bytes, allowed)
                .map_err(|_| UNKNOWN)?;
        }
        Parked::read(site, s, t)?;
        r.service = "parked";
        r.members = evidence.local_rows();
    }
    let valid = || allowed() && evidence.current(&next);
    require(valid())?;
    s.clear_change(p.kind == Kind::Reissue, valid)
        .map_err(|_| UNKNOWN)?;
    r.pending = false;
    r.result = match p.kind {
        Kind::Remove => "removed",
        Kind::Add => "added",
        _ => "reissued",
    };
    r.reason = "verified";
    r.next = if ctrl.is_none() {
        "resume"
    } else if p.kind == Kind::Remove {
        "use"
    } else {
        "reload_client"
    };
    if expired {
        return Err("reader_not_ready");
    }
    Ok(())
}

pub(super) async fn reconcile(
    mut s: Store,
    site: Site,
    t: Roster,
    r: &mut Report,
    end: Instant,
    cancel: &AtomicBool,
) -> R<()> {
    let mut p = Intent::decode(&s)?;
    p.check(&site, &s, &t)?;
    let ctrl = control(&site, &s, &t, end).await?;
    let objects = p.objects.clone();
    let allowed = guard(&site, &ctrl, &objects, cancel, end);
    r.client = Some(p.client);
    r.service = "running";
    if p.kind == Kind::Convert {
        convert(&site, &mut s, &t, &mut p, &ctrl, r, end, &allowed).await?;
    }
    if p.kind == Kind::Adding {
        let e = p.before.as_ref().ok_or(BAD)?;
        require(e.current(&t) && query(&ctrl, &t, reader_set(&t, e)?, end).await?.admitted)?;
        s.clear_change(false, &allowed).map_err(|_| UNKNOWN)?;
        r.pending = false;
        r.result = "unchanged";
        r.reason = "possible_unprivileged_agent";
        r.next = "status";
        return Ok(());
    }
    let change = p.change.as_ref().ok_or(INSPECT)?;
    let result = manage(&ctrl, &t, change, Phase::Status, end).await?;
    if result.state == ReissueDbState::Committed {
        require(result.approved_ttl_seconds == p.approved_ttl_seconds)?;
        return finalize(&mut s, &site, &t, &mut p, Some(&ctrl), r, end, &allowed).await;
    }
    let before = p.before.as_ref().ok_or(BAD)?;
    require(before.current(&t) && p.plan.is_none() && p.objects.matches(&site, &s) && allowed())?;
    manage(&ctrl, &t, change, Phase::CleanupUncommitted, end).await?;
    require(
        query(&ctrl, &t, reader_set(&t, before)?, end)
            .await?
            .admitted
            && before.current(&t),
    )?;
    s.clear_change(p.kind == Kind::Reissue, &allowed)
        .map_err(|_| UNKNOWN)?;
    r.pending = false;
    r.result = "unchanged";
    r.reason = "aborted_clean";
    r.next = "status";
    Ok(())
}
