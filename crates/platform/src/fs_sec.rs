use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};

use uuid::Uuid;

use crate::error::PlatformError;

pub mod daily;

/// Creates a directory if absent with owner-only permissions/DACL, then strictly verifies it.
///
/// Security invariant (ADR-002 §3, ADR-006 §2):
/// If the directory ALREADY existed before this call with overly broad permissions or untrusted
/// ACL entries, we do NOT silently chmod/re-ACL a potentially tampered directory — `verify_private_dir`
/// immediately rejects it with `PlatformError::PermissionTooBroad`.
pub fn ensure_private_dir(path: &Path) -> Result<(), PlatformError> {
    validate_ancestors(path)?;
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
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent).map_err(|e| PlatformError::Io {
            context: format!("create parent directory {}", parent.display()),
            detail: e.to_string(),
        })?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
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
    }

    #[cfg(windows)]
    {
        win_acl::create_private_dir(path)?;
    }

    verify_private_dir(path)
}

/// Strictly verifies that `path` is a non-symlink directory owned by the current user with no
/// group/world permissions (Unix `0700`) or untrusted allowed SIDs (Windows Protected DACL).
pub fn verify_private_dir(path: &Path) -> Result<(), PlatformError> {
    validate_ancestors(path)?;
    let dir = open_no_follow(path, true, false, false)?;
    verify_open_object(path, &dir, true, true)?;
    Ok(())
}

/// Strictly verifies that `path` is a regular non-symlink file with owner-only permissions (`0600`)
/// or current-user-only Windows DACL.
pub fn verify_private_file(path: &Path) -> Result<(), PlatformError> {
    validate_ancestors(path)?;
    let file = open_no_follow(path, false, false, false)?;
    verify_open_object(path, &file, false, true)
}

/// Like the daemon lock, but never writes or truncates diagnostic contents.
pub fn open_configuration_lock(data_dir: &Path) -> Result<fs::File, PlatformError> {
    open_private_lock(&data_dir.join("workspace-config.lock"), true)
}

/// Opens an already-existing configuration lock read-only (`create=false, write=false`),
/// verifying private `data_dir`, regular single-link object, and zero byte length.
pub fn open_existing_configuration_lock(data_dir: &Path) -> Result<fs::File, PlatformError> {
    verify_private_dir(data_dir)?;
    let path = data_dir.join("workspace-config.lock");
    let file = open_no_follow(&path, false, false, false)?;
    verify_open_object(&path, &file, false, false)?;
    verify_single_link(&file, &path)?;
    let len = file
        .metadata()
        .map_err(|err| PlatformError::Io {
            context: "inspect configuration lock metadata".to_owned(),
            detail: err.to_string(),
        })?
        .len();
    if len != 0 {
        return Err(PlatformError::InvalidArgument(
            "configuration lock must be empty".to_owned(),
        ));
    }
    Ok(file)
}

/// Reads an existing private single-link file inside a private directory on one opened handle.
pub fn read_existing_private_data_file(
    path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, PlatformError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        verify_private_dir(parent)?;
    }
    let file = open_no_follow(path, false, false, false)?;
    verify_open_object(path, &file, false, true)?;
    verify_single_link(&file, path)?;
    read_bounded_handle(file, path, max_bytes)
}

/// Verifies an existing workspace file has no link/reparse ancestors and is a regular single-link file.
pub fn inspect_existing_workspace_regular_single_link(path: &Path) -> Result<(), PlatformError> {
    reject_link_ancestors(path)?;
    validate_ancestors(path)?;
    let file = open_no_follow(path, false, false, false)?;
    let meta = file.metadata().map_err(|err| PlatformError::Io {
        context: "inspect workspace file".to_owned(),
        detail: err.to_string(),
    })?;
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(PlatformError::SymlinkRejected(path.to_path_buf()));
    }
    if !meta.is_file() {
        return Err(PlatformError::InvalidArgument(
            "expected regular workspace file".to_owned(),
        ));
    }
    verify_single_link(&file, path)
}

/// Reads an existing managed workspace configuration file on one opened handle, enforcing
/// non-link/trusted ancestors, private permissions/Protected DACL, single link, and `max_bytes`.
pub fn read_existing_workspace_private_file(
    path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, PlatformError> {
    reject_link_ancestors(path)?;
    validate_ancestors(path)?;
    let file = open_no_follow(path, false, false, false)?;
    verify_open_object(path, &file, false, true)?;
    verify_single_link(&file, path)?;
    read_bounded_handle(file, path, max_bytes)
}

fn reject_link_ancestors(path: &Path) -> Result<(), PlatformError> {
    for part in path.ancestors() {
        let meta = fs::symlink_metadata(part).map_err(|err| PlatformError::Io {
            context: "inspect workspace path ancestor".to_owned(),
            detail: err.to_string(),
        })?;
        if meta.file_type().is_symlink() || is_reparse_point(&meta) {
            return Err(PlatformError::SymlinkRejected(part.to_path_buf()));
        }
    }
    Ok(())
}

fn read_bounded_handle(
    file: fs::File,
    path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, PlatformError> {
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

pub(crate) fn verify_single_link(file: &fs::File, path: &Path) -> Result<(), PlatformError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().map_err(|err| PlatformError::Io {
            context: "inspect opened file link count".to_owned(),
            detail: err.to_string(),
        })?;
        if meta.nlink() != 1 {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "protected file has multiple hard links".to_owned(),
            });
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` remains open across this synchronous call and `info` is writable.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "protected file has multiple hard links".to_owned(),
            });
        }
        Ok(())
    }
}

pub(crate) fn open_private_lock(path: &Path, create: bool) -> Result<fs::File, PlatformError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        verify_private_dir(parent)?;
    }
    let file = open_no_follow(path, false, true, create)?;
    // Lock files may inherit the private directory's ACL.
    verify_open_object(path, &file, false, false)?;
    Ok(file)
}

fn open_no_follow(
    path: &Path,
    directory: bool,
    write: bool,
    create: bool,
) -> Result<fs::File, PlatformError> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || is_reparse_point(&meta))
    {
        return Err(PlatformError::SymlinkRejected(path.to_path_buf()));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(write).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags =
            libc::O_NOFOLLOW | libc::O_NONBLOCK | if directory { libc::O_DIRECTORY } else { 0 };
        options.custom_flags(flags).mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(
            FILE_FLAG_OPEN_REPARSE_POINT
                | if directory {
                    FILE_FLAG_BACKUP_SEMANTICS
                } else {
                    0
                },
        );
    }
    options.open(path).map_err(|err| PlatformError::Io {
        context: format!("open protected path {}", path.display()),
        detail: err.to_string(),
    })
}

fn verify_open_object(
    path: &Path,
    file: &fs::File,
    directory: bool,
    protected_dacl: bool,
) -> Result<(), PlatformError> {
    let meta = file.metadata().map_err(|err| PlatformError::Io {
        context: "inspect opened protected object".to_owned(),
        detail: err.to_string(),
    })?;
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(PlatformError::SymlinkRejected(path.to_path_buf()));
    }
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(PlatformError::InvalidArgument(format!(
            "invalid protected object type at {}",
            path.display()
        )));
    }

    #[cfg(unix)]
    {
        let _ = protected_dacl;
        unix_sec::verify_unix_owner_and_mode(
            path,
            &meta,
            if directory { "directory" } else { "file" },
        )?;
    }

    #[cfg(windows)]
    win_acl::verify_user_only_dacl(file, path, protected_dacl)?;

    Ok(())
}

pub(crate) fn validate_ancestors(path: &Path) -> Result<(), PlatformError> {
    let absolute = std::path::absolute(path).map_err(|err| PlatformError::Io {
        context: "resolve protected path ancestors".to_owned(),
        detail: err.to_string(),
    })?;
    let ancestors: Vec<_> = absolute.ancestors().skip(1).collect();
    for ancestor in ancestors.into_iter().rev() {
        let meta = match fs::symlink_metadata(ancestor) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(PlatformError::Io {
                    context: format!("inspect protected ancestor {}", ancestor.display()),
                    detail: err.to_string(),
                });
            }
        };
        #[cfg(unix)]
        unix_sec::verify_ancestor(ancestor, &meta)?;
        #[cfg(windows)]
        if is_reparse_point(&meta) {
            return Err(PlatformError::SymlinkRejected(ancestor.to_path_buf()));
        }
    }
    Ok(())
}

/// Writes `contents` atomically into `path` inside an already-private directory, applying `0600`
/// (Unix) or a current-user-only Protected DACL (Windows) BEFORE renaming into place.
pub fn write_private_file_atomic(path: &Path, contents: &[u8]) -> Result<(), PlatformError> {
    write_private_file_atomic_with(path, contents, |_| Ok(()))
}

/// Prepare a guard on the verified staging object *before* exposing its name.
/// The original Windows writer denies deletion, so close it after syncing and
/// retain a checked reader (which permits renaming) across the atomic replace.
pub(crate) fn write_private_file_atomic_with<T>(
    path: &Path,
    contents: &[u8],
    prepare: impl FnOnce(fs::File) -> Result<T, PlatformError>,
) -> Result<T, PlatformError> {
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

    let mut created_temp = false;
    let write_res: Result<T, PlatformError> = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);

        let mut file = opts.open(&temp_path).map_err(|e| PlatformError::Io {
            context: format!("open temporary private file {}", temp_path.display()),
            detail: e.to_string(),
        })?;
        created_temp = true;

        #[cfg(windows)]
        {
            // Apply and check the ACL on this exact created object before any
            // payload, without resolving the name a second time for ACL setup.
            win_acl::apply_user_only_file_dacl(&file, &temp_path)?;
            verify_open_object(&temp_path, &file, false, true)?;
        }

        file.write_all(contents).map_err(|e| PlatformError::Io {
            context: format!("write temporary private file {}", temp_path.display()),
            detail: e.to_string(),
        })?;
        file.sync_all().map_err(|e| PlatformError::Io {
            context: format!("fsync temporary private file {}", temp_path.display()),
            detail: e.to_string(),
        })?;
        drop(file);

        let guard = prepare(private_reader(&temp_path)?)?;

        fs::rename(&temp_path, path).map_err(|e| PlatformError::Io {
            context: format!("atomic rename into {}", path.display()),
            detail: e.to_string(),
        })?;
        Ok(guard)
    })();

    // A failed create_new gives us no authority to remove that name.
    if created_temp && write_res.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_res
}

/// Verifies both parent directory and file permissions/ACLs, then reads at most `max_bytes`.
pub fn read_private_file_checked(path: &Path, max_bytes: usize) -> Result<Vec<u8>, PlatformError> {
    let buf = read_private_file_prefix(path, max_bytes.saturating_add(1))?;
    if buf.len() > max_bytes {
        return Err(PlatformError::InvalidArgument(format!(
            "private file {} exceeds maximum size ({max_bytes} bytes)",
            path.display()
        )));
    }
    Ok(buf)
}

/// Reads a bounded prefix only after verifying permissions on the opened file.
pub(crate) fn read_private_file_prefix(
    path: &Path,
    limit: usize,
) -> Result<Vec<u8>, PlatformError> {
    let file = private_reader(path)?;
    let limit = u64::try_from(limit).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| PlatformError::Io {
            context: format!("read private file {}", path.display()),
            detail: e.to_string(),
        })?;
    Ok(buf)
}

pub(crate) fn private_reader(path: &Path) -> Result<fs::File, PlatformError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        verify_private_dir(parent)?;
    }
    let file = open_no_follow(path, false, false, false)?;
    verify_open_object(path, &file, false, true)?;
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
pub(crate) fn is_reparse_point(_meta: &fs::Metadata) -> bool {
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

    pub(super) fn verify_ancestor(path: &Path, meta: &fs::Metadata) -> Result<(), PlatformError> {
        // SAFETY: geteuid has no pointer arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        let privileged = meta.uid() == 0;
        let writable_by_others = meta.mode() & 0o022 != 0;
        let shared_sticky = privileged && meta.is_dir() && meta.mode() & 0o1000 != 0;
        if (meta.uid() != uid && !privileged)
            || (writable_by_others && !shared_sticky && !meta.file_type().is_symlink())
        {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "protected ancestor is owned by or writable by an untrusted user"
                    .to_owned(),
            });
        }
        if meta.file_type().is_symlink() {
            let target = fs::canonicalize(path).map_err(|err| PlatformError::Io {
                context: "resolve Unix ancestor link".to_owned(),
                detail: err.to_string(),
            })?;
            // Check the resolved chain as well as the chain containing the link.
            let target_meta = fs::metadata(&target).map_err(|err| PlatformError::Io {
                context: "inspect resolved Unix ancestor".to_owned(),
                detail: err.to_string(),
            })?;
            super::validate_ancestors(&target)?;
            verify_ancestor(&target, &target_meta)?;
        }
        Ok(())
    }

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
        if meta.is_file() && meta.nlink() != 1 {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "protected file has multiple hard links".to_owned(),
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
    //!   `ConvertStringSecurityDescriptorToSecurityDescriptorW`, `GetSecurityInfo`) are
    //!   deterministically released via RAII `LocalFreeGuard` on all control paths.
    //! - Process token handles opened via `OpenProcessToken` are closed via RAII `HandleGuard`.

    use std::{
        ffi::OsStr,
        fs,
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
        path::Path,
        ptr,
    };

    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, FALSE, GENERIC_WRITE, HANDLE, HLOCAL,
            LocalFree,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
                SetSecurityInfo,
            },
            DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorControl,
            GetSecurityDescriptorDacl, GetTokenInformation, INHERIT_ONLY_ACE,
            OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
            PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{
            CreateDirectoryW, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
            READ_CONTROL, WRITE_DAC,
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

    fn sddl_descriptor(sddl: &str) -> Result<LocalFreeGuard, PlatformError> {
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
                context: "parse SDDL".to_owned(),
                detail: "ConvertStringSecurityDescriptorToSecurityDescriptorW failed".to_owned(),
            });
        }
        Ok(LocalFreeGuard(sd))
    }

    fn apply_sddl_dacl(
        path: &Path,
        api: &str,
        sddl: &str,
        apply: impl FnOnce(*const ACL) -> u32,
    ) -> Result<(), PlatformError> {
        let sd_guard = sddl_descriptor(sddl)?;
        let sd = sd_guard.0;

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

        let status = apply(dacl);
        if status != ERROR_SUCCESS {
            return Err(PlatformError::Io {
                context: format!("{api} on {}", path.display()),
                detail: format!("Win32 error code {status}"),
            });
        }
        Ok(())
    }

    pub(super) fn private_temp_file_options(opts: &mut fs::OpenOptions) {
        // OpenOptions::access_mode overrides write(true)'s default access mask.
        // Permit ACL mutation, owner/DACL and object metadata readback on the
        // retained handle. Exclude another writer/deleter while it is held.
        opts.access_mode(GENERIC_WRITE | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    pub(super) fn apply_user_only_file_dacl(
        file: &fs::File,
        path: &Path,
    ) -> Result<(), PlatformError> {
        let user_sid = current_user_sid_string()?;
        let sddl = format!("D:PAI(A;;FA;;;{user_sid})(A;;FA;;;SY)(A;;FA;;;BA)");
        apply_sddl_dacl(path, "SetSecurityInfo", &sddl, |dacl| {
            // SAFETY: `file` retains the live handle with WRITE_DAC; the
            // enclosing helper keeps the descriptor owning `dacl` alive
            // through this synchronous call. No owner/group/SACL is changed.
            unsafe {
                SetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dacl,
                    ptr::null(),
                )
            }
        })
    }

    pub(super) fn create_private_dir(path: &Path) -> Result<(), PlatformError> {
        create_exclusive(path).map(|_| ())
    }

    pub(super) fn create_exclusive(path: &Path) -> Result<bool, PlatformError> {
        let user = current_user_sid_string()?;
        let sd = sddl_descriptor(&format!(
            "D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))?;
        let absolute = std::path::absolute(path).map_err(|err| PlatformError::Io {
            context: "resolve private directory".to_owned(),
            detail: err.to_string(),
        })?;
        let absolute = match (absolute.parent(), absolute.file_name()) {
            (Some(parent), Some(name)) => parent
                .canonicalize()
                .map_err(|err| PlatformError::Io {
                    context: "canonicalize private directory parent".to_owned(),
                    detail: err.to_string(),
                })?
                .join(name),
            _ => absolute,
        };
        let wide = to_wide_nul(absolute.as_os_str());
        let attributes = SECURITY_ATTRIBUTES {
            nLength: core::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: FALSE,
        };
        // SAFETY: The NUL-terminated path and the allocated security descriptor
        // outlive the synchronous call.
        if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == FALSE {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                return Err(PlatformError::Io {
                    context: format!("create private directory {}", path.display()),
                    detail: err.to_string(),
                });
            }
            return Ok(false);
        }
        Ok(true)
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
        // Deliberately loosen only the named synthetic object in this test helper.
        let path_wide = to_wide_nul(path.as_os_str());
        apply_sddl_dacl(path, "SetNamedSecurityInfoW", &sddl, |dacl| {
            // SAFETY: The NUL-terminated path and descriptor owning the DACL
            // outlive the synchronous call.
            unsafe {
                SetNamedSecurityInfoW(
                    path_wide.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dacl,
                    ptr::null(),
                )
            }
        })
    }

    pub(super) fn verify_user_only_dacl(
        file: &fs::File,
        path: &Path,
        protected: bool,
    ) -> Result<(), PlatformError> {
        inspect_acl(file, path, protected, None)
    }

    // Some(true) is the selected app base, Some(false) an existing ancestor.
    // The original private-file/dir policy (None) stays strict.
    pub(super) fn inspect_acl(
        file: &fs::File,
        path: &Path,
        protected: bool,
        base: Option<bool>,
    ) -> Result<(), PlatformError> {
        let user_sid = current_user_sid_string()?;
        let mut owner: PSID = ptr::null_mut();
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();

        // SAFETY: `file` keeps the handle alive; `sd` owns `dacl` and `owner`.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut sd,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(PlatformError::Io {
                context: format!("GetSecurityInfo on {}", path.display()),
                detail: format!("Win32 error code {status}"),
            });
        }
        let _sd_guard = LocalFreeGuard(sd);
        let trusted =
            |sid: &str| sid == user_sid || sid == SID_LOCAL_SYSTEM || sid == SID_BUILTIN_ADMINS;
        let owner_sid = if owner.is_null() {
            String::new()
        } else {
            psid_to_string(owner)?
        };
        const INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
        if match base {
            Some(true) => owner_sid != user_sid,
            Some(false) => !trusted(&owner_sid) && owner_sid != INSTALLER,
            None => !trusted(&owner_sid),
        } {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "opened object has an untrusted owner".to_owned(),
            });
        }
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: `sd` is live and the two mutable pointers are valid outputs.
        let has_control = unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) };
        if has_control == FALSE || (protected && control & SE_DACL_PROTECTED == 0) {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "protected DACL is missing or could not be verified".to_owned(),
            });
        }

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
            if header.AceType != ACCESS_ALLOWED_ACE_TYPE_U8 {
                return Err(PlatformError::PermissionTooBroad {
                    path: path.to_path_buf(),
                    detail: "DACL contains an unsupported ACE type".to_owned(),
                });
            }
            // SAFETY: `AceType == ACCESS_ALLOWED_ACE_TYPE` guarantees `ACCESS_ALLOWED_ACE` layout.
            let allowed = ace_ptr.cast::<ACCESS_ALLOWED_ACE>();
            let sid_ptr: PSID = unsafe { (&raw const (*allowed).SidStart) as PSID };
            let sid_str = psid_to_string(sid_ptr)?;
            if let Some(leaf) = base {
                use windows_sys::Win32::Storage::FileSystem::*;
                // SAFETY: the validated allowed ACE remains within the live descriptor.
                let mask = unsafe { (*allowed).Mask };
                let mut dangerous = DELETE
                    | WRITE_DAC
                    | WRITE_OWNER
                    | FILE_DELETE_CHILD
                    | FILE_WRITE_ATTRIBUTES
                    | FILE_WRITE_EA
                    | windows_sys::Win32::Foundation::GENERIC_ALL
                    | GENERIC_WRITE;
                // Creating siblings on an ancestor does not allow replacing an existing child.
                if leaf {
                    dangerous |= FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;
                }
                if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
                    || mask & dangerous == 0
                    || sid_str == INSTALLER
                {
                    continue;
                }
            }
            if !trusted(&sid_str) {
                return Err(PlatformError::PermissionTooBroad {
                    path: path.to_path_buf(),
                    detail: format!(
                        "DACL grants access to untrusted principal SID {sid_str} (only current user, SYSTEM, and Administrators are permitted)"
                    ),
                });
            }
            if sid_str == user_sid && u32::from(header.AceFlags) & INHERIT_ONLY_ACE == 0 {
                // SAFETY: `allowed` points to an ACCESS_ALLOWED_ACE.
                saw_current_user |= unsafe { (*allowed).Mask } != 0;
            }
        }

        if base.is_none() && !saw_current_user && user_sid != SID_LOCAL_SYSTEM {
            return Err(PlatformError::PermissionTooBroad {
                path: path.to_path_buf(),
                detail: "DACL does not grant access to current user SID".to_owned(),
            });
        }
        Ok(())
    }
}
