use super::*;
use mnemosyne_platform::{
    DataDirLock, ENV_AUTH_TOKEN_VAR, endpoint::publication_is_live, lock::LockObservation,
    workspace::managed_key,
};
use mnemosyne_protocol::{CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// A single operator-selected publication. Rediscovery can confirm it, never
/// select another one. Only the credential generation may advance on a 401.
pub struct TargetedControl {
    client: ControlClient,
    original: EndpointMetadata,
    keys: [String; 4],
    #[cfg(test)]
    pub(super) loads: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(super) connects: std::sync::atomic::AtomicUsize,
}

pub(super) fn target_keys(p: &ResolvedPaths) -> Result<[String; 4], BridgeError> {
    let base = p
        .runtime_dir
        .parent()
        .ok_or(BridgeError::UnverifiedTarget)?;
    mnemosyne_platform::verify_private_dir(base)?;
    Ok([
        managed_key(&p.data_dir, true)?,
        managed_key(base, true)?,
        managed_key(&p.runtime_dir, true)?,
        managed_key(&p.lock_file, false)?,
    ])
}

pub(super) fn verify_live_publication(
    p: &ResolvedPaths,
    expected_keys: &[String; 4],
    ep: &EndpointMetadata,
) -> Result<(), BridgeError> {
    if ep.credential_generation == 0
        || ep.credential_revoked
        || ep.control_path != DEFAULT_CONTROL_PATH
        || ep.mcp_path != DEFAULT_MCP_PATH
        || std::env::var_os(ENV_AUTH_TOKEN_VAR).is_some()
        || &target_keys(p)? != expected_keys
        || DataDirLock::observe(&p.lock_file)? != LockObservation::Busy
        || !publication_is_live(p, ep)
        || read_endpoint_checked(p)? != *ep
    {
        return Err(BridgeError::UnverifiedTarget);
    }
    Ok(())
}

impl TargetedControl {
    pub fn new(
        paths: ResolvedPaths,
        expected: Uuid,
        original: EndpointMetadata,
    ) -> Result<Self, BridgeError> {
        if expected.is_nil()
            || original.instance_id != expected
            || !paths.data_dir.is_absolute()
            || !paths.runtime_dir.is_absolute()
        {
            return Err(BridgeError::UnverifiedTarget);
        }
        let keys = target_keys(&paths)?;
        Ok(Self {
            client: ControlClient::new(paths, CredentialPolicy::ProtectedFileOnly),
            original,
            keys,
            #[cfg(test)]
            loads: Default::default(),
            #[cfg(test)]
            connects: Default::default(),
        })
    }

    /// Also pin the directories and lock object while waiting for a receipt.
    pub fn same_layout(&self) -> bool {
        target_keys(self.client.paths()).is_ok_and(|current| current == self.keys)
    }

    pub(super) fn verify(&self, ep: &EndpointMetadata) -> Result<(), BridgeError> {
        let p = self.client.paths();
        let mut expected = self.original.clone();
        expected.credential_generation = ep.credential_generation;
        if ep != &expected
            || ep.credential_generation < self.original.credential_generation
            || ep.credential_backend != CredentialBackendKind::ProtectedSecretFile
        {
            return Err(BridgeError::UnverifiedTarget);
        }
        verify_live_publication(p, &self.keys, ep)
    }

    pub async fn status(&self) -> Result<(EndpointMetadata, DaemonStatusPayload), BridgeError> {
        let (ep, status) = self
            .client
            .call_control_for_instance(
                Method::GET,
                "/status",
                None,
                Some(self.original.instance_id),
                Some(self),
            )
            .await?;
        self.verify(&ep)?;
        Ok((ep, status))
    }

    pub async fn shutdown(&self) -> Result<(), BridgeError> {
        let id = self.original.instance_id;
        let (_, ack): (_, ControlAckResponse) = self
            .client
            .call_control_for_instance(
                Method::POST,
                "/shutdown",
                Some(Bytes::from_static(b"{}")),
                Some(id),
                Some(self),
            )
            .await?;
        if ack.instance_id != id || ack.status != "shutting_down" {
            return Err(BridgeError::InvalidResponse("unconfirmed shutdown".into()));
        }
        Ok(())
    }
}
