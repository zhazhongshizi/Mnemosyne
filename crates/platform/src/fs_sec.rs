use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};

use uuid::Uuid;

use crate::error::PlatformError;

/// Creates a directory if absent with owner-only permissions/DACL, then strictly verifies it.
///
/// Security invariant (ADR-002 §3, ADR-006 §2):
/// If the directory ALREADY existed before this call with overly broad permissions or untrusted
/// ACL entries, we do NOT silently chmod/re-ACL a potentially tampered directory — `verify_private_dir`
/// immediately rejects it with `PlatformError::PermissionTooBroad`.
pub fn ensure_private_dir(path: &Path) -> Result<(), PlatformError> {
    if let Ok(sym_meta) = fs::symlink_metadata(path) {
        if sym_meta.file_type().is_symlink() || is_reparse_point(&sym_meta) {
            return Err(PlatformError::SymlinkRejected(path.to_path_buf()));
        }
        if !sym_meta.is_dir() {
            return Err(PlatformError::InvalidArgument(format!(
                "expected directory, found non-directory at {}",
                path.display()
            )));
        }
        return verify_private_dir(path);
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| PlatformError::Io {
            context: format!("create parent directory {}", parent.display()),
            detail: e.to_string(),
        })?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .or_else(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(e)
                }
            })
            .map_err(|e| PlatformError::Io {
                context: format!("create private directory {}", path.display()),
                detail: e.to_string(),
            })?;
        // Ensure umask did not leave strange bits; if filesystem ignores chmod (e.g. 0777 mount),
        // verify_private_dir below will catch and reject it!
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }

    #[cfg(windows)]
    {
        let created_fresh = match fs::create_dir(path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(e) => {
                return Err(PlatformError::Io {
                    context: format!("create private directory {}", path.display()),
                    detail: e.to_string(),
                });
            }
        };
        if created_fresh {
            win_acl::apply_user_only_dacl(path, true)?;
        }
    }

    verify_private_dir(path)
}

/// Strictly verifies that `path` is a non-symlink directory owned by the current user with no
/// group/world permissions (Unix `0700`) or untrusted allowed SIDs (Windows Protected DACL).
pub fn verify_private_dir(path: &Path) -> Result<(), PlatformError> {
    let sym_meta = fs::symlink_metadata(path).map_err(|e| PlatformError::Io {
        context: format!("stat private directory {}", path.display()),
        detail: e.to_string(),
    })?;
    if sym_meta.file_type().is_symlink() || is_reparse_point(&sym_meta) {
        return Err(PlatformError::SymlinkRejected(path.to_path_buf()));
    }
    if !sym_meta.is_dir() {
        return Err(PlatformError::InvalidArgument(format!(
            "expected directory at {}",
            path.display()
        )));
    }

    #[cfg(unix)]
    unix_sec::verify_unix_owner_and_mode(path, &sym_meta, "directory")?;

    #[cfg(windows)]
    win_acl::verify_user_only_dacl(path)?;

    Ok(())
}

/// Strictly verifies that `path` is a regular non-symlink file with owner-only permissions (`0600`)
/// or current-user-only Windows DACL.
pub fn verify_private_file(path: &Path) -> Result<(), PlatformError> {
    let sym_meta = fs::symlink_metadata(path).map_err(|e| PlatformError::Io {
        context: format!("stat private file {}", path.display()),
        detail: e.to_string(),
    })?;
    if sym_meta.file_type().is_symlink() || is_reparse_point(&sym_meta) {
        return Err(PlatformError::SymlinkRejected(path.to_path_buf()));
    }
    if !sym_meta.is_file() {
        return Err(PlatformError::InvalidArgument(format!(
            "expected regular file at {}",
            path.display()
        )));
    }

    #[cfg(unix)]
    unix_sec::verify_unix_owner_and_mode(path, &sym_meta, "file")?;

    #[cfg(windows)]
    win_acl::verify_user_only_dacl(path)?;

    Ok(())
}

/// Writes `contents` atomically into `path` inside an already-private directory, applying `0600`
/// (Unix) or a current-user-only Protected DACL (Windows) BEFORE renaming into place.
pub fn write_private_file_atomic(path: &Path, contents: &[u8]) -> Result<(), PlatformError> {
    let parent = path.parent().ok_or_else(|| {
        PlatformError::InvalidArgument(format!(
            "file path has no parent directory: {}",
            path.display()
        ))
    })?;
    verify_private_dir(parent)?;

    if let Ok(existing) = fs::symlink_metadata(path)
        && (existing.file_type().is_symlink() || is_reparse_point(&existing))
    {
        return Err(PlatformError::SymlinkRejected(path.to_path_buf()));
    }

    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "secret".to_owned());
    let temp_path = parent.join(format!(".{file_name}.tmp-{}", Uuid::new_v4()));

    let write_res: Result<(), PlatformError> = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let mut file = opts.open(&temp_path).map_err(|e| PlatformError::Io {
            context: format!("open temporary private file {}", temp_path.display()),
            detail: e.to_string(),
        })?;

        #[cfg(windows)]
        win_acl::apply_user_only_dacl(&temp_path, false)?;

        file.write_all(contents).map_err(|e| PlatformError::Io {
            context: format!("write temporary private file {}", temp_path.display()),
            detail: e.to_string(),
        })?;
        file.sync_all().map_err(|e| PlatformError::Io {
            context: format!("fsync temporary private file {}", temp_path.display()),
            detail: e.to_string(),
        })?;
        drop(file);

        verify_private_file(&temp_path)?;

        fs::rename(&temp_path, path).map_err(|e| PlatformError::Io {
            context: format!("atomic rename into {}", path.display()),
            detail: e.to_string(),
        })?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_res
}

/// Verifies both parent directory and file permissions/ACLs, then reads at most `max_bytes`.
pub fn read_private_file_checked(path: &Path, max_bytes: usize) -> Result<Vec<u8>, PlatformError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        verify_private_dir(parent)?;
    }
    verify_private_file(path)?;

    let file = fs::File::open(path).map_err(|e| PlatformError::Io {
        context: format!("open private file {}", path.display()),
        detail: e.to_string(),
    })?;
    let limit = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| PlatformError::Io {
            context: format!("read private file {}", path.display()),
            detail: e.to_string(),
        })?;
    if buf.len() > max_bytes {
        return Err(PlatformError::InvalidArgument(format!(
            "private file {} exceeds maximum size ({max_bytes} bytes)",
            path.display()
        )));
    }
    Ok(buf)
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &fs::Metadata) -> bool {
    false
}

/// Deliberately loosens permissions/ACL on `path` for negative security integration tests ONLY.
/// Grants `0o755`/`0o644` on Unix or `Everyone` (`WD` / `S-1-1-0`) read access on Windows.
pub fn loosen_permissions_for_testing(path: &Path, is_dir: bool) -> Result<(), PlatformError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| PlatformError::Io {
            context: format!("chmod test path {}", path.display()),
            detail: e.to_string(),
        })
    }

    #[cfg(windows)]
    {
        win_acl::grant_everyone_read_for_testing(path, is_dir)
    }
}

#[cfg(unix)]
mod unix_sec {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::Path,
    };

    use crate::error::PlatformError;

    pub(super) fn verify_unix_owner_and_mode(
        path: &Path,
        meta: &fs::Metadata,
        kind: &str,
    ) -> Result<(), PlatformError> {
        // SAFETY: `libc::geteuid()` is a pure thread-safe POSIX syscall with no pointer arguments.
        let current_euid = unsafe { libc::geteuid() };
        if meta.uid() != current_euid {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: format!(
                    "{kind} owner uid ({}) does not match current effective uid ({current_euid})",
                    meta.uid()
                ),
            });
        }
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: format!("{kind} has group/other permission bits set (mode {mode:04o})"),
            });
        }
        Ok(())
    }
}

#[cfg(windows)]
mod win_acl {
    //! Windows DACL enforcement and verification isolated inside PAL (`cfg(windows)`).
    //!
    //! Safety invariants for Win32 FFI calls in this module:
    //! - All wide paths are NUL-terminated UTF-16 vectors kept alive across FFI invocations.
    //! - Security descriptors and string buffers allocated by Win32 (`ConvertSidToStringSidW`,
    //!   `ConvertStringSecurityDescriptorToSecurityDescriptorW`, `GetNamedSecurityInfoW`) are
    //!   deterministically released via RAII `LocalFreeGuard` on all control paths.
    //! - Process token handles opened via `OpenProcessToken` are closed via RAII `HandleGuard`.

    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path, ptr};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_SUCCESS, FALSE, HANDLE, HLOCAL, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
            },
            DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorDacl,
            GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    use crate::error::PlatformError;

    const ACCESS_ALLOWED_ACE_TYPE_U8: u8 = 0;
    const SID_LOCAL_SYSTEM: &str = "S-1-5-18";
    const SID_BUILTIN_ADMINS: &str = "S-1-5-32-544";

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid Win32 handle owned exclusively by this guard.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalFreeGuard(*mut core::ffi::c_void);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by a Win32 API documented to be freed with `LocalFree`.
                unsafe {
                    let _ = LocalFree(self.0 as HLOCAL);
                }
            }
        }
    }

    fn to_wide_nul(s: &OsStr) -> Vec<u16> {
        let mut wide: Vec<u16> = s.encode_wide().collect();
        wide.push(0);
        wide
    }

    fn psid_to_string(sid: PSID) -> Result<String, PlatformError> {
        let mut raw_wstr: *mut u16 = ptr::null_mut();
        // SAFETY: `sid` is a valid PSID from `TokenUser` or a validated ACE; `raw_wstr` receives a
        // `LocalAlloc`-allocated NUL-terminated UTF-16 string freed immediately via `LocalFreeGuard`.
        let ok = unsafe { ConvertSidToStringSidW(sid, &mut raw_wstr) };
        if ok == FALSE || raw_wstr.is_null() {
            return Err(PlatformError::Io {
                context: "ConvertSidToStringSidW".to_owned(),
                detail: "failed to format SID string".to_owned(),
            });
        }
        let _guard = LocalFreeGuard(raw_wstr.cast());
        // SAFETY: `raw_wstr` is non-null and NUL-terminated per `ConvertSidToStringSidW` contract.
        let len = unsafe {
            let mut n = 0_usize;
            while *raw_wstr.add(n) != 0 {
                n += 1;
            }
            n
        };
        // SAFETY: `raw_wstr` is valid for `len` `u16` elements.
        let slice = unsafe { std::slice::from_raw_parts(raw_wstr, len) };
        Ok(String::from_utf16_lossy(slice))
    }

    fn current_user_sid_string() -> Result<String, PlatformError> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `token` receives a real handle closed by `HandleGuard`.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == FALSE || token.is_null() {
            return Err(PlatformError::Io {
                context: "OpenProcessToken".to_owned(),
                detail: "failed to open current process token".to_owned(),
            });
        }
        let _token_guard = HandleGuard(token);

        let mut needed: u32 = 0;
        // SAFETY: First call queries required buffer byte length into `needed`.
        unsafe {
            let _ = GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(PlatformError::Io {
                context: "GetTokenInformation(TokenUser)".to_owned(),
                detail: "returned zero buffer size".to_owned(),
            });
        }

        let mut buffer = vec![0_u64; (needed as usize).div_ceil(8)];
        // SAFETY: `buffer` is 8-byte aligned and at least `needed` bytes long.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == FALSE {
            return Err(PlatformError::Io {
                context: "GetTokenInformation(TokenUser)".to_owned(),
                detail: "failed to read TokenUser".to_owned(),
            });
        }

        // SAFETY: `GetTokenInformation` succeeded and populated a valid `TOKEN_USER` at `buffer.as_ptr()`.
        let token_user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
        psid_to_string(token_user.User.Sid)
    }

    fn apply_sddl_dacl(path: &Path, sddl: &str) -> Result<(), PlatformError> {
        let sddl_wide = to_wide_nul(OsStr::new(sddl));
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `sddl_wide` is NUL-terminated UTF-16; `sd` is freed by `LocalFreeGuard`.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if converted == FALSE || sd.is_null() {
            return Err(PlatformError::Io {
                context: format!("parse SDDL for {}", path.display()),
                detail: "ConvertStringSecurityDescriptorToSecurityDescriptorW failed".to_owned(),
            });
        }
        let _sd_guard = LocalFreeGuard(sd);

        let mut dacl_present = FALSE;
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut dacl_defaulted = FALSE;
        // SAFETY: `sd` is a valid security descriptor returned above.
        let got_dacl = unsafe {
            GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted)
        };
        if got_dacl == FALSE || dacl_present == FALSE || dacl.is_null() {
            return Err(PlatformError::Io {
                context: format!("extract DACL for {}", path.display()),
                detail: "GetSecurityDescriptorDacl returned empty DACL".to_owned(),
            });
        }

        let path_wide = to_wide_nul(path.as_os_str());
        // SAFETY: `path_wide` is NUL-terminated and `dacl` remains valid until `_sd_guard` drops.
        let status = unsafe {
            SetNamedSecurityInfoW(
                path_wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                dacl,
                ptr::null(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(PlatformError::Io {
                context: format!("SetNamedSecurityInfoW on {}", path.display()),
                detail: format!("Win32 error code {status}"),
            });
        }
        Ok(())
    }

    pub(super) fn apply_user_only_dacl(path: &Path, is_dir: bool) -> Result<(), PlatformError> {
        let user_sid = current_user_sid_string()?;
        let inherit = if is_dir { "OICI" } else { "" };
        let sddl =
            format!("D:PAI(A;{inherit};FA;;;{user_sid})(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)");
        apply_sddl_dacl(path, &sddl)
    }

    pub(super) fn grant_everyone_read_for_testing(
        path: &Path,
        is_dir: bool,
    ) -> Result<(), PlatformError> {
        let user_sid = current_user_sid_string()?;
        let inherit = if is_dir { "OICI" } else { "" };
        // `WD` = World / Everyone (`S-1-1-0`), intentionally triggering `verify_user_only_dacl` rejection.
        let sddl = format!(
            "D:PAI(A;{inherit};FA;;;{user_sid})(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)(A;{inherit};FR;;;WD)"
        );
        apply_sddl_dacl(path, &sddl)
    }

    pub(super) fn verify_user_only_dacl(path: &Path) -> Result<(), PlatformError> {
        let user_sid = current_user_sid_string()?;
        let path_wide = to_wide_nul(path.as_os_str());
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();

        // SAFETY: `path_wide` is NUL-terminated; `sd` owns `dacl` and is freed by `LocalFreeGuard`.
        let status = unsafe {
            GetNamedSecurityInfoW(
                path_wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut sd,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(PlatformError::Io {
                context: format!("GetNamedSecurityInfoW on {}", path.display()),
                detail: format!("Win32 error code {status}"),
            });
        }
        let _sd_guard = LocalFreeGuard(sd);

        if dacl.is_null() {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "NULL DACL grants unrestricted access to Everyone".to_owned(),
            });
        }

        let mut size_info = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` is non-null and valid within `sd`.
        let info_ok = unsafe {
            GetAclInformation(
                dacl,
                (&raw mut size_info).cast(),
                u32::try_from(core::mem::size_of::<ACL_SIZE_INFORMATION>()).unwrap_or(12),
                AclSizeInformation,
            )
        };
        if info_ok == FALSE {
            return Err(PlatformError::Io {
                context: format!("GetAclInformation on {}", path.display()),
                detail: "failed to query ACE count".to_owned(),
            });
        }

        let mut saw_current_user = false;
        for idx in 0..size_info.AceCount {
            let mut ace_ptr: *mut core::ffi::c_void = ptr::null_mut();
            // SAFETY: `idx < size_info.AceCount` on valid `dacl`.
            let ace_ok = unsafe { GetAce(dacl, idx, &mut ace_ptr) };
            if ace_ok == FALSE || ace_ptr.is_null() {
                return Err(PlatformError::Io {
                    context: format!("GetAce({idx}) on {}", path.display()),
                    detail: "failed to inspect ACE".to_owned(),
                });
            }

            // SAFETY: Every ACE begins with `ACE_HEADER`.
            let header = unsafe { &*(ace_ptr.cast::<ACE_HEADER>()) };
            if header.AceType == ACCESS_ALLOWED_ACE_TYPE_U8 {
                // SAFETY: `AceType == ACCESS_ALLOWED_ACE_TYPE` guarantees `ACCESS_ALLOWED_ACE` layout,
                // where `SidStart` is the inline start of the variable-length SID structure.
                let allowed = ace_ptr.cast::<ACCESS_ALLOWED_ACE>();
                let sid_ptr: PSID = unsafe { (&raw const (*allowed).SidStart) as PSID };
                let sid_str = psid_to_string(sid_ptr)?;

                if sid_str.eq_ignore_ascii_case(&user_sid) {
                    saw_current_user = true;
                } else if sid_str != SID_LOCAL_SYSTEM && sid_str != SID_BUILTIN_ADMINS {
                    return Err(PlatformError::PermissionTooBroad {
                        path: path.to_path_buf(),
                        detail: format!(
                            "DACL grants access to untrusted principal SID {sid_str} (only current user, SYSTEM, and Administrators are permitted)"
                        ),
                    });
                }
            }
        }

        if !saw_current_user && user_sid != SID_LOCAL_SYSTEM {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "DACL does not grant access to current user SID".to_owned(),
            });
        }
        Ok(())
    }
}
