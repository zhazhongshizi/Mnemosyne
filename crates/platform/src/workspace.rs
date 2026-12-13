use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use mnemosyne_protocol::identity::WorkspaceLocation;

use crate::{
    PlatformError,
    fs_sec::{is_reparse_point, validate_ancestors},
};

pub struct CanonicalWorkspace {
    pub path: String,
    pub object_key: String,
    pub environment: String,
}

/// Resolves an explicitly selected local directory. No lookup here confers a grant.
pub fn canonical_workspace(
    location: &WorkspaceLocation,
) -> Result<CanonicalWorkspace, PlatformError> {
    if location.path.len() > 4096 || location.path.contains('\0') {
        return Err(invalid());
    }
    let (path, environment) = match &location.wsl {
        None => (PathBuf::from(&location.path), "native".to_owned()),
        Some(mapping) => {
            if !cfg!(windows)
                || mapping.distro.is_empty()
                || mapping.distro.len() > 128
                || !mapping
                    .distro
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                || mapping.mount_root.len() > 256
                || !mapping.mount_root.starts_with('/')
                || mapping
                    .mount_root
                    .split('/')
                    .any(|part| matches!(part, "." | ".."))
                || mapping.mount_root.contains('\0')
                || location.path.trim() != location.path
            {
                return Err(invalid());
            }
            let translated = crate::wsl_path_to_windows(&location.path, &mapping.mount_root, None)?;
            (
                PathBuf::from(translated),
                format!("wsl:{}", mapping.distro.to_ascii_lowercase()),
            )
        }
    };
    validate_local_path(&path)?;
    // Remove spelling aliases such as a trailing /. before inspecting the leaf.
    let path: PathBuf = path.components().collect();
    validate_ancestors(&path)?;
    let leaf = fs::symlink_metadata(&path).map_err(|_| invalid())?;
    if !leaf.is_dir() || leaf.file_type().is_symlink() || is_reparse_point(&leaf) {
        return Err(invalid());
    }
    let canonical = fs::canonicalize(&path).map_err(|_| invalid())?;
    validate_local_path(&canonical)?;
    validate_ancestors(&canonical)?;
    let object_key = object_key(&canonical, true)?;
    let path = canonical
        .to_str()
        .filter(|path| path.len() <= 4096)
        .ok_or_else(invalid)?
        .to_owned();
    Ok(CanonicalWorkspace {
        path,
        object_key,
        environment,
    })
}

pub fn validate_local_path(path: &Path) -> Result<(), PlatformError> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(invalid());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(invalid());
    }
    Ok(())
}

/// Identity for a managed local file or directory. A snapshot, not a handle lease.
pub fn managed_key(path: &Path, directory: bool) -> Result<String, PlatformError> {
    for part in path.ancestors() {
        let m = fs::symlink_metadata(part).map_err(|_| invalid())?;
        if m.is_symlink() || is_reparse_point(&m) {
            return Err(invalid());
        }
    }
    validate_ancestors(path)?;
    object_key(path, directory)
}

#[cfg(unix)]
fn object_key(path: &Path, directory: bool) -> Result<String, PlatformError> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if !(if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    }) {
        return Err(invalid());
    }
    Ok(format!("{:x}:{:x}", meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn object_key(path: &Path, directory: bool) -> Result<String, PlatformError> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FileIdInfo,
        GetFileInformationByHandleEx,
    };
    let dir = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| invalid())?;
    let meta = dir.metadata().map_err(|_| invalid())?;
    if !(if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    }) || is_reparse_point(&meta)
    {
        return Err(invalid());
    }
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the open handle stays live and `info` has the documented size and layout.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            dir.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(invalid());
    }
    Ok(format!(
        "{:x}:{:032x}",
        info.VolumeSerialNumber,
        u128::from_le_bytes(info.FileId.Identifier)
    ))
}

fn invalid() -> PlatformError {
    PlatformError::PathMapping("expected an existing trusted local workspace directory".to_owned())
}
