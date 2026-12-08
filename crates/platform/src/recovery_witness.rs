//! Linux witness-file primitive for isolated synthetic validation. This
//! tests strict path acquisition and publication order, not SQLite VFS or
//! deployed filesystem/power-loss behavior. No production bridge yet.

use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::ffi::OsStrExt,
        unix::fs::MetadataExt,
    },
    path::Path,
};
use uuid::Uuid;

const WITNESS: &CStr = c".offline-recovery-witness-v1";
const MAX_WITNESS_BYTES: usize = 4096;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

/// Refuse unsupported kernels rather than falling back to path re-resolution.
const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;

struct WitnessDirectory(File);

#[derive(Debug)]
enum PublishError {
    NotPublished(io::Error),
    /// Atomic rename succeeded; parent flush failed. Resolve independently
    /// under the lock. Never proceed to an associated visible state change.
    OutcomeUnknown(io::Error),
}

fn invalid(detail: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, detail)
}

fn wrap_fd(fd: RawFd) -> io::Result<File> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: each caller hands over a successful newly-opened fd once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

impl WitnessDirectory {
    fn open(path: &Path) -> io::Result<Self> {
        let rel = path
            .strip_prefix("/")
            .map_err(|_| invalid("witness directory must be absolute"))?;
        if rel.as_os_str().is_empty()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(invalid("witness directory path is not normalized"));
        }
        let relative = CString::new(rel.as_os_str().as_bytes())
            .map_err(|_| invalid("witness directory path contains NUL"))?;
        // SAFETY: static path, valid flags, no additional variadic argument.
        let root =
            wrap_fd(unsafe { libc::open(c"/".as_ptr(), libc::O_DIRECTORY | libc::O_CLOEXEC) })?;
        let how = OpenHow {
            flags: (libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64,
            mode: 0,
            resolve: RESOLVE_NO_MAGICLINKS | RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH,
        };
        // SAFETY: kernel consumes these valid pointers and exact open_how ABI size
        // within this call. The root descriptor is retained until it returns.
        let opened = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                root.as_raw_fd(),
                relative.as_ptr(),
                &how,
                std::mem::size_of::<OpenHow>(),
            )
        };
        let dir =
            wrap_fd(i32::try_from(opened).map_err(|_| invalid("invalid descriptor result"))?)?;
        let meta = dir.metadata()?;
        // SAFETY: geteuid has no arguments or pointer access.
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(invalid("witness directory not owned and private"));
        }
        Ok(Self(dir))
    }

    /// Read only a pinned regular private leaf relative to the retained directory.
    /// Missing is distinct from invalid and cannot authorize enrollment for an existing DB.
    fn read(&self) -> io::Result<Option<Vec<u8>>> {
        // SAFETY: valid parent fd and static NUL-terminated leaf; no creation.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                WITNESS.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            )
        };
        let file = match wrap_fd(fd) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let meta = file.metadata()?;
        // SAFETY: geteuid has no arguments or pointer access.
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0
            || meta.nlink() != 1
            || meta.len() > MAX_WITNESS_BYTES as u64
        {
            return Err(invalid(
                "witness file is not private, regular, unique and bounded",
            ));
        }
        let mut bytes = Vec::new();
        file.take((MAX_WITNESS_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_WITNESS_BYTES {
            return Err(invalid("witness file grew during read"));
        }
        Ok(Some(bytes))
    }

    fn publish(&self, data: &[u8]) -> Result<(), PublishError> {
        self.publish_with_sync(data, |parent| parent.sync_all())
    }

    fn publish_with_sync(
        &self,
        data: &[u8],
        sync_parent: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<(), PublishError> {
        if data.is_empty() || data.len() > MAX_WITNESS_BYTES {
            return Err(PublishError::NotPublished(invalid(
                "invalid witness length",
            )));
        }
        let temporary = CString::new(format!(".offline-witness-part-{}", Uuid::new_v4()))
            .map_err(|_| PublishError::NotPublished(invalid("invalid witness temp leaf")))?;
        let dirfd = self.0.as_raw_fd();
        // SAFETY: valid retained directory, generated leaf, and valid creation mode.
        let fd = unsafe {
            libc::openat(
                dirfd,
                temporary.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::mode_t,
            )
        };
        let mut file = wrap_fd(fd).map_err(PublishError::NotPublished)?;
        let moved = (|| {
            file.write_all(data)?;
            file.sync_all()?;
            // SAFETY: both names live in the same open directory; renameat uses
            // terminal entries and never follows the destination as a path.
            if unsafe { libc::renameat(dirfd, temporary.as_ptr(), dirfd, WITNESS.as_ptr()) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if let Err(err) = moved {
            // SAFETY: unlink only the temporary entry created by this invocation.
            let _ = unsafe { libc::unlinkat(dirfd, temporary.as_ptr(), 0) };
            return Err(PublishError::NotPublished(err));
        }
        sync_parent(&self.0).map_err(PublishError::OutcomeUnknown)
    }
}

#[test]
fn isolated_witness_publication_distinguishes_parent_flush_uncertainty() {
    use std::{fs, os::unix::fs::DirBuilderExt};
    let dir = std::env::temp_dir().join(format!("mnemosyne-witness-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let witness = WitnessDirectory::open(&dir).unwrap();
    assert_eq!(witness.read().unwrap(), None);
    assert!(
        matches!(witness.publish(&[]), Err(PublishError::NotPublished(err)) if err.kind() == io::ErrorKind::InvalidData)
    );
    witness.publish(b"synthetic sealed").unwrap();
    let uncertain = witness.publish_with_sync(b"synthetic pending", |_| {
        Err(io::Error::other("synthetic parent flush failure"))
    });
    assert!(
        matches!(uncertain, Err(PublishError::OutcomeUnknown(err)) if err.kind() == io::ErrorKind::Other)
    );
    drop(witness);
    let witness = WitnessDirectory::open(&dir).unwrap();
    assert_eq!(
        witness.read().unwrap().as_deref(),
        Some(b"synthetic pending".as_slice())
    );
    drop(witness);
    fs::remove_file(dir.join(WITNESS.to_str().unwrap())).unwrap();
    fs::remove_dir(dir).unwrap();
}
