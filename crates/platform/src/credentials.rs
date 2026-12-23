use std::{env, fmt, fs, io::ErrorKind, path::PathBuf};

use mnemosyne_protocol::{CredentialBackendKind, identity::CredentialId};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{
    error::PlatformError,
    fs_sec::{
        ensure_private_dir, read_private_file_checked, verify_private_dir,
        write_private_file_atomic,
    },
    paths::ResolvedPaths,
};

/// Controlled environment variable override for headless callers (ADR-006 §2).
/// Never read from workspace files, CLI argv, or vendor configurations.
pub const ENV_AUTH_TOKEN_VAR: &str = "MNEMOSYNE_AUTH_TOKEN";

const AGENT_KEYRING_SERVICE: &str = "mnemosyne-local-agent";

#[derive(Debug, PartialEq, Eq)]
pub enum AgentBackendWriteError {
    /// The native provider could not initialize; no slot write was attempted.
    UnavailableBeforeWrite,
    /// There is no affirmative proof that a selected slot is still absent.
    Uncertain,
}

struct SecretBuffer<T: AsMut<[u8]>>(T);

impl<T: AsMut<[u8]>> Drop for SecretBuffer<T> {
    fn drop(&mut self) {
        let bytes = self.0.as_mut();
        for byte in &mut *bytes {
            // SAFETY: `byte` is a valid exclusive reference into the owned buffer.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::hint::black_box(bytes);
    }
}

/// 256-bit random bearer credential encoded as 64 lowercase ASCII hexadecimal digits.
///
/// Redacts `Debug`, omits `Display`, compares in constant time, and scrubs memory on drop.
#[derive(Clone)]
pub struct SecretToken {
    hex: [u8; 64],
    agent: bool,
}

impl SecretToken {
    /// Generates a fresh 256-bit token from the OS CSPRNG.
    pub fn generate() -> Result<Self, PlatformError> {
        let mut raw = [0_u8; 32];
        getrandom::fill(&mut raw).map_err(|e| PlatformError::Io {
            context: "OS CSPRNG getrandom".to_owned(),
            detail: e.to_string(),
        })?;
        let mut hex = [0_u8; 64];
        const LUT: &[u8; 16] = b"0123456789abcdef";
        for (i, byte) in raw.iter().copied().enumerate() {
            hex[i * 2] = LUT[(byte >> 4) as usize];
            hex[i * 2 + 1] = LUT[(byte & 0x0f) as usize];
        }
        // Scrub stack raw entropy buffer
        for slot in &mut raw {
            // SAFETY: `slot` is a valid stack `u8` reference.
            unsafe { std::ptr::write_volatile(slot, 0) };
        }
        Ok(Self { hex, agent: false })
    }

    pub fn generate_agent() -> Result<Self, PlatformError> {
        let mut token = Self::generate()?;
        token.agent = true;
        Ok(token)
    }

    /// Parses and validates a 64-hex-digit token, normalizing hex letters to lowercase.
    pub fn parse_hex(input: &str) -> Result<Self, PlatformError> {
        let trimmed = input.trim_matches(|c| c == '\r' || c == '\n');
        if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PlatformError::InvalidCredentialFormat(
                "expected 32 random bytes encoded as 64 hexadecimal characters".to_owned(),
            ));
        }
        let mut hex = [0_u8; 64];
        for (dst, src) in hex.iter_mut().zip(trimmed.bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        Ok(Self { hex, agent: false })
    }

    /// Formats the HTTP `Authorization` header value (`"Bearer <token>"`).
    pub fn to_bearer_header_value(&self) -> String {
        format!("{}{}", self.bearer_prefix(), self.as_hex_str())
    }

    /// Provides a temporary bearer header buffer that is scrubbed after use.
    pub fn with_bearer_header<T>(&self, use_header: impl FnOnce(&[u8]) -> T) -> T {
        let mut header = SecretBuffer([0_u8; 76]);
        let prefix = self.bearer_prefix().as_bytes();
        let end = prefix.len() + self.hex.len();
        header.0[..prefix.len()].copy_from_slice(prefix);
        header.0[prefix.len()..end].copy_from_slice(&self.hex);
        use_header(&header.0[..end])
    }

    fn bearer_prefix(&self) -> &'static str {
        if self.agent {
            "Bearer mna1_"
        } else {
            "Bearer "
        }
    }

    pub fn as_hex_str(&self) -> &str {
        std::str::from_utf8(&self.hex).unwrap_or("")
    }

    /// Only the domain-separated verifier is sent to SQLite; a verifier is never a bearer.
    pub fn agent_verifier(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"mnemosyne agent bearer v1\0");
        hash.update(self.hex);
        hash.finalize().into()
    }

    pub fn agent_verifier_from_header(header: &[u8]) -> Option<[u8; 32]> {
        let hex = header.strip_prefix(b"Bearer mna1_")?;
        if hex.len() != 64 {
            return None;
        }
        Self::parse_hex(std::str::from_utf8(hex).ok()?)
            .ok()
            .map(|token| token.agent_verifier())
    }

    /// Constant-time check against a raw HTTP `Authorization` header byte slice (`b"Bearer <64-hex>"`).
    pub fn matches_authorization_header(&self, header_bytes: &[u8]) -> bool {
        if header_bytes.len() != 71 {
            return false;
        }
        let prefix_ok = header_bytes[..7].ct_eq(b"Bearer ");
        let mut normalized = [0_u8; 64];
        let mut valid_hex = 1_u8;
        for (dst, &b) in normalized.iter_mut().zip(&header_bytes[7..]) {
            if !b.is_ascii_hexdigit() {
                valid_hex = 0;
            }
            *dst = b.to_ascii_lowercase();
        }
        let token_ok = self.hex.ct_eq(&normalized);
        for slot in &mut normalized {
            // SAFETY: `slot` is a valid stack `u8` reference.
            unsafe { std::ptr::write_volatile(slot, 0) };
        }
        bool::from(prefix_ok & token_ok) && valid_hex == 1
    }
}

/// Public credential selector, also used to bind secret delivery to a specific credential.
pub fn agent_credential_id(verifier: &[u8; 32]) -> CredentialId {
    let mut selector = [0; 16];
    selector.copy_from_slice(&verifier[..16]);
    CredentialId(Uuid::from_bytes(selector))
}

impl PartialEq for SecretToken {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.hex.ct_eq(&other.hex))
    }
}

impl Eq for SecretToken {}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

impl Drop for SecretToken {
    fn drop(&mut self) {
        for slot in &mut self.hex {
            // SAFETY: `slot` is a valid mutable `u8` inside `self.hex`.
            unsafe { std::ptr::write_volatile(slot, 0) };
        }
        std::hint::black_box(&self.hex);
    }
}

/// Policy controlling how `CredentialManager` selects secure credential backends (ADR-006).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialPolicy {
    /// Prefers OS native secure store (Credential Manager / Keychain / Secret Service);
    /// on headless systems without a desktop secret service, falls back ONLY to a verified
    /// owner-only secret file (`0700`/`0600` on Unix, User-Only Protected DACL on Windows).
    /// Never silently degrades to unverified plaintext files.
    AutoSafe,
    /// Strictly requires OS native credential store; fails closed if unavailable.
    OsKeyringOnly,
    /// Uses only the permission/ACL-enforced protected secret file (`auth.token`).
    ProtectedFileOnly,
}

/// Unified cross-platform credential manager isolated inside PAL.
#[derive(Debug, Clone)]
pub struct CredentialManager {
    policy: CredentialPolicy,
    keyring_service: String,
    keyring_account: String,
    secret_file: PathBuf,
}

impl CredentialManager {
    pub fn new(paths: &ResolvedPaths, policy: CredentialPolicy) -> Self {
        Self {
            policy,
            keyring_service: paths.keyring_service.clone(),
            keyring_account: paths.keyring_account.clone(),
            secret_file: paths.secret_file.clone(),
        }
    }

    pub fn for_agent(paths: &ResolvedPaths, policy: CredentialPolicy, id: CredentialId) -> Self {
        Self {
            policy,
            keyring_service: AGENT_KEYRING_SERVICE.to_owned(),
            keyring_account: format!("{}-{}", paths.data_dir_id, id.0),
            secret_file: paths
                .data_dir
                .join("agent-credentials")
                .join(format!("{}.token", id.0)),
        }
    }

    /// The second value permits a file fallback only if provider initialization
    /// fails before a native write, not for write/read-back ambiguity.
    pub const fn agent_delivery_backends(
        policy: CredentialPolicy,
    ) -> (CredentialBackendKind, Option<CredentialBackendKind>) {
        match policy {
            CredentialPolicy::ProtectedFileOnly => {
                (CredentialBackendKind::ProtectedSecretFile, None)
            }
            CredentialPolicy::OsKeyringOnly => (CredentialBackendKind::OsKeyring, None),
            CredentialPolicy::AutoSafe => (
                CredentialBackendKind::OsKeyring,
                if cfg!(target_os = "linux") {
                    Some(CredentialBackendKind::ProtectedSecretFile)
                } else {
                    None
                },
            ),
        }
    }

    pub fn store_agent(&self, token: &SecretToken) -> Result<CredentialBackendKind, PlatformError> {
        let (backend, fallback) = Self::agent_delivery_backends(self.policy);
        let failed =
            |_| PlatformError::InsecureCredentialStorage("agent credential delivery failed".into());
        match (self.store_agent_at(token, backend), fallback) {
            (Ok(()), _) => Ok(backend),
            (Err(AgentBackendWriteError::UnavailableBeforeWrite), Some(alternative)) => {
                self.store_agent_at(token, alternative).map_err(failed)?;
                Ok(alternative)
            }
            (Err(err), _) => Err(failed(err)),
        }
    }

    /// Address exactly the previously recorded ordinary Agent slot/backend.
    pub fn store_agent_at(
        &self,
        token: &SecretToken,
        backend: CredentialBackendKind,
    ) -> Result<(), AgentBackendWriteError> {
        use AgentBackendWriteError::{UnavailableBeforeWrite, Uncertain};
        if self.keyring_service != AGENT_KEYRING_SERVICE || !token.agent {
            return Err(Uncertain);
        }
        match backend {
            CredentialBackendKind::OsKeyring => {
                let entry = keyring::Entry::new(&self.keyring_service, &self.keyring_account)
                    .map_err(|e| match e {
                        keyring::Error::NoDefaultStore => UnavailableBeforeWrite,
                        _ => Uncertain,
                    })?;
                Self::write_verified_keyring_entry(&entry, token).map_err(|_| Uncertain)
            }
            CredentialBackendKind::ProtectedSecretFile => {
                self.write_protected_file(token).map_err(|_| Uncertain)?;
                let stored = self.read_protected_file().map_err(|_| Uncertain)?;
                if bool::from(token.hex.ct_eq(&stored.hex)) {
                    Ok(())
                } else {
                    Err(Uncertain)
                }
            }
            CredentialBackendKind::EnvOverride => Err(Uncertain),
        }
    }

    /// Called only after a durable DB fence proves this recorded ordinary slot
    /// cannot authorize. Recheck the exact selector before removal. Do not use
    /// this for administrator rotation or for committed Agent revocation.
    pub fn cleanup_unissued_agent(
        paths: &ResolvedPaths,
        id: CredentialId,
        backend: CredentialBackendKind,
    ) -> Result<(), PlatformError> {
        let slot = Self::for_agent(paths, CredentialPolicy::ProtectedFileOnly, id);
        let unresolved = || {
            PlatformError::InsecureCredentialStorage(
                "unissued agent slot could not be safely reconciled".to_owned(),
            )
        };
        let matches_selector =
            |token: &SecretToken| agent_credential_id(&token.agent_verifier()) == id;
        match backend {
            CredentialBackendKind::OsKeyring => {
                let entry = keyring::Entry::new(&slot.keyring_service, &slot.keyring_account)
                    .map_err(|_| unresolved())?;
                let secret = match entry.get_secret() {
                    Ok(bytes) => SecretBuffer(bytes),
                    Err(keyring::Error::NoEntry) => return Ok(()),
                    Err(_) => return Err(unresolved()),
                };
                let token = parse_secret_bytes(&secret.0).map_err(|_| unresolved())?;
                if !matches_selector(&token) {
                    return Err(unresolved());
                }
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(_) => Err(unresolved()),
                }
            }
            CredentialBackendKind::ProtectedSecretFile => {
                match fs::symlink_metadata(&slot.secret_file) {
                    Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                    Err(_) => return Err(unresolved()),
                    Ok(_) => {}
                }
                let token = slot.read_protected_file().map_err(|_| unresolved())?;
                if !matches_selector(&token) {
                    return Err(unresolved());
                }
                slot.revoke(backend)
            }
            CredentialBackendKind::EnvOverride => Err(unresolved()),
        }
    }

    /// Precisely removes a revoked file-backed ordinary Agent slot after verifying
    /// its exact object identity (when provided) and selector match. Never deletes
    /// another credential's slot.
    pub fn cleanup_revoked_agent_file_slot(
        paths: &ResolvedPaths,
        id: CredentialId,
        expected_slot_key: Option<&str>,
    ) -> Result<(), PlatformError> {
        let slot = Self::for_agent(paths, CredentialPolicy::ProtectedFileOnly, id);
        let unresolved = || {
            PlatformError::InsecureCredentialStorage(
                "revoked agent slot could not be safely removed".to_owned(),
            )
        };
        match fs::symlink_metadata(&slot.secret_file) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(unresolved()),
            Ok(_) => {}
        }
        let actual_key = crate::fs_sec::daily::inspect_private_single_link_key(&slot.secret_file)
            .map_err(|_| unresolved())?;
        if let Some(expected) = expected_slot_key
            && actual_key != expected
        {
            return Err(unresolved());
        }
        let token = slot.read_protected_file().map_err(|_| unresolved())?;
        if agent_credential_id(&token.agent_verifier()) != id {
            return Err(unresolved());
        }
        if crate::fs_sec::daily::inspect_private_single_link_key(&slot.secret_file)
            .ok()
            .as_deref()
            != Some(actual_key.as_str())
        {
            return Err(unresolved());
        }
        slot.revoke(CredentialBackendKind::ProtectedSecretFile)
    }

    pub fn load_agent(&self, id: CredentialId) -> Result<SecretToken, PlatformError> {
        let (mut token, _) = self.load_local(None)?;
        if agent_credential_id(&token.agent_verifier()) != id {
            return Err(PlatformError::CredentialNotFound(
                "agent credential does not match the configured selector".to_owned(),
            ));
        }
        token.agent = true;
        Ok(token)
    }

    pub fn policy(&self) -> CredentialPolicy {
        self.policy
    }

    pub fn secret_file_path(&self) -> &std::path::Path {
        &self.secret_file
    }

    /// Probes whether the OS native credential store can initialize on the current host.
    pub fn is_os_keyring_available(&self) -> bool {
        keyring::Entry::store_status().is_ok()
    }

    /// Initializes or rotates the Daemon's authentication credential according to `policy`.
    /// If `ENV_AUTH_TOKEN_VAR` is set in the Daemon environment, validates and adopts it without writing to disk.
    pub fn initialize_or_rotate(
        &self,
        force_new_random: bool,
    ) -> Result<(SecretToken, CredentialBackendKind), PlatformError> {
        if !force_new_random && let Some(raw_os) = env::var_os(ENV_AUTH_TOKEN_VAR) {
            let raw = raw_os.to_str().ok_or_else(|| {
                PlatformError::InvalidCredentialFormat(
                    "MNEMOSYNE_AUTH_TOKEN contains non-UTF-8 bytes".to_owned(),
                )
            })?;
            let token = SecretToken::parse_hex(raw)?;
            return Ok((token, CredentialBackendKind::EnvOverride));
        }

        let token = SecretToken::generate()?;
        let backend = self.store_secret(&token)?;
        Ok((token, backend))
    }

    fn store_secret(&self, token: &SecretToken) -> Result<CredentialBackendKind, PlatformError> {
        match self.policy {
            CredentialPolicy::OsKeyringOnly => {
                self.write_os_keyring(token)?;
                Ok(CredentialBackendKind::OsKeyring)
            }
            CredentialPolicy::ProtectedFileOnly => {
                self.write_protected_file(token)?;
                Ok(CredentialBackendKind::ProtectedSecretFile)
            }
            CredentialPolicy::AutoSafe => {
                if self.write_os_keyring(token).is_ok() {
                    Ok(CredentialBackendKind::OsKeyring)
                } else {
                    self.write_protected_file(token).map_err(|err| {
                        PlatformError::InsecureCredentialStorage(format!(
                            "OS keyring unavailable and protected secret file validation failed: {err}"
                        ))
                    })?;
                    Ok(CredentialBackendKind::ProtectedSecretFile)
                }
            }
        }
    }

    /// Loads the active credential for a client/CLI/stdio thin bridge.
    ///
    /// - Fails closed if `MNEMOSYNE_AUTH_TOKEN` is set to an invalid value.
    /// - Fails closed if the protected secret file's permissions/ACL were loosened (`PermissionTooBroad`).
    pub fn load(
        &self,
        expected_backend: Option<CredentialBackendKind>,
    ) -> Result<(SecretToken, CredentialBackendKind), PlatformError> {
        if (expected_backend.is_none()
            || expected_backend == Some(CredentialBackendKind::EnvOverride))
            && let Some(raw_os) = env::var_os(ENV_AUTH_TOKEN_VAR)
        {
            let raw = raw_os.to_str().ok_or_else(|| {
                PlatformError::InvalidCredentialFormat(
                    "MNEMOSYNE_AUTH_TOKEN contains non-UTF-8 bytes".to_owned(),
                )
            })?;
            let token = SecretToken::parse_hex(raw)?;
            return Ok((token, CredentialBackendKind::EnvOverride));
        }

        self.load_local(expected_backend)
    }

    fn load_local(
        &self,
        expected_backend: Option<CredentialBackendKind>,
    ) -> Result<(SecretToken, CredentialBackendKind), PlatformError> {
        match expected_backend {
            Some(CredentialBackendKind::EnvOverride) => Err(PlatformError::CredentialNotFound(
                "daemon uses MNEMOSYNE_AUTH_TOKEN override, which is not set in client environment"
                    .to_owned(),
            )),
            Some(CredentialBackendKind::OsKeyring) => {
                let tok = self.read_os_keyring()?;
                Ok((tok, CredentialBackendKind::OsKeyring))
            }
            Some(CredentialBackendKind::ProtectedSecretFile) => {
                let tok = self.read_protected_file()?;
                Ok((tok, CredentialBackendKind::ProtectedSecretFile))
            }
            None => match self.policy {
                CredentialPolicy::OsKeyringOnly => {
                    Ok((self.read_os_keyring()?, CredentialBackendKind::OsKeyring))
                }
                CredentialPolicy::ProtectedFileOnly => Ok((
                    self.read_protected_file()?,
                    CredentialBackendKind::ProtectedSecretFile,
                )),
                CredentialPolicy::AutoSafe => {
                    if self.secret_file.exists() {
                        Ok((
                            self.read_protected_file()?,
                            CredentialBackendKind::ProtectedSecretFile,
                        ))
                    } else {
                        Ok((self.read_os_keyring()?, CredentialBackendKind::OsKeyring))
                    }
                }
            },
        }
    }

    /// Replaces the credential in the backend selected at daemon startup.
    pub fn rotate(&self, backend: CredentialBackendKind) -> Result<SecretToken, PlatformError> {
        let token = SecretToken::generate()?;
        match backend {
            CredentialBackendKind::OsKeyring => self.write_os_keyring(&token)?,
            CredentialBackendKind::ProtectedSecretFile => self.write_protected_file(&token)?,
            CredentialBackendKind::EnvOverride => return Err(Self::external_credential()),
        }
        Ok(token)
    }

    /// Deletes the active backend entry and propagates deletion failures.
    pub fn revoke(&self, backend: CredentialBackendKind) -> Result<(), PlatformError> {
        match backend {
            CredentialBackendKind::OsKeyring => {
                let entry = keyring::Entry::new(&self.keyring_service, &self.keyring_account)
                    .map_err(|_| {
                        PlatformError::InsecureCredentialStorage(
                            "OS keyring unavailable for deletion".to_owned(),
                        )
                    })?;
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(_) => Err(PlatformError::InsecureCredentialStorage(
                        "OS keyring deletion failed".to_owned(),
                    )),
                }
            }
            CredentialBackendKind::ProtectedSecretFile => {
                if let Some(parent) = self.secret_file.parent() {
                    verify_private_dir(parent)?;
                }
                match fs::remove_file(&self.secret_file) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(PlatformError::Io {
                        context: "remove protected credential".to_owned(),
                        detail: err.to_string(),
                    }),
                }
            }
            CredentialBackendKind::EnvOverride => Err(Self::external_credential()),
        }
    }

    fn external_credential() -> PlatformError {
        PlatformError::InvalidArgument(
            "environment credentials must be managed by the caller".to_owned(),
        )
    }

    fn write_os_keyring(&self, token: &SecretToken) -> Result<(), PlatformError> {
        let entry =
            keyring::Entry::new(&self.keyring_service, &self.keyring_account).map_err(|_| {
                PlatformError::InsecureCredentialStorage("OS keyring unavailable".to_owned())
            })?;
        Self::write_verified_keyring_entry(&entry, token)
    }

    fn write_verified_keyring_entry(
        entry: &keyring::Entry,
        token: &SecretToken,
    ) -> Result<(), PlatformError> {
        entry.set_secret(&token.hex).map_err(|_| {
            PlatformError::InsecureCredentialStorage("OS keyring write failed".to_owned())
        })?;
        // Read-back verification ensures headless/locked keyrings do not silently drop secrets.
        let read_back = SecretBuffer(entry.get_secret().map_err(|_| {
            PlatformError::InsecureCredentialStorage("OS keyring read-back failed".to_owned())
        })?);
        if !bool::from(token.hex.ct_eq(read_back.0.as_slice())) {
            return Err(PlatformError::InsecureCredentialStorage(
                "OS keyring read-back mismatch".to_owned(),
            ));
        }
        Ok(())
    }

    fn read_os_keyring(&self) -> Result<SecretToken, PlatformError> {
        let entry = keyring::Entry::new(&self.keyring_service, &self.keyring_account)
            .map_err(|_| PlatformError::CredentialNotFound("OS keyring unavailable".to_owned()))?;
        let raw = SecretBuffer(entry.get_secret().map_err(|_| {
            PlatformError::CredentialNotFound("OS keyring lookup failed".to_owned())
        })?);
        parse_secret_bytes(&raw.0)
    }

    fn write_protected_file(&self, token: &SecretToken) -> Result<(), PlatformError> {
        if let Some(parent) = self.secret_file.parent() {
            ensure_private_dir(parent)?;
        }
        write_private_file_atomic(&self.secret_file, token.as_hex_str().as_bytes())
    }

    fn read_protected_file(&self) -> Result<SecretToken, PlatformError> {
        if !self.secret_file.exists() {
            return Err(PlatformError::CredentialNotFound(
                "protected credential file does not exist (not started or revoked)".to_owned(),
            ));
        }
        let bytes = SecretBuffer(read_private_file_checked(&self.secret_file, 256)?);
        parse_secret_bytes(&bytes.0)
    }
}

fn parse_secret_bytes(bytes: &[u8]) -> Result<SecretToken, PlatformError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        PlatformError::InvalidCredentialFormat("stored credential is not valid UTF-8".to_owned())
    })?;
    SecretToken::parse_hex(text)
}
