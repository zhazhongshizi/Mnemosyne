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
    /// Rename or the post-rename flush returned an ambiguous error. Resolve
    /// independently under the lock, never proceed with activation.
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
        self.publish_with_steps(data, rename_witness, sync_parent)
    }

    fn publish_with_steps(
        &self,
        data: &[u8],
        rename_leaf: impl FnOnce(RawFd, &CStr) -> io::Result<()>,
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
        if let Err(err) = file.write_all(data).and_then(|()| file.sync_all()) {
            // SAFETY: unlink only the temporary entry created by this invocation,
            // before the publication call was attempted.
            let _ = unsafe { libc::unlinkat(dirfd, temporary.as_ptr(), 0) };
            return Err(PublishError::NotPublished(err));
        }
        // Keep potential evidence on an ambiguous destination result; a future
        // handler under the instance lock may discard known unreferenced temps.
        rename_leaf(dirfd, &temporary).map_err(PublishError::OutcomeUnknown)?;
        sync_parent(&self.0).map_err(PublishError::OutcomeUnknown)
    }
}

/// A pinned anchor on a locally verified ext4 mount. Kept test-only until
/// directory admission and the daemon lock are carried into SQLite startup.
struct ApprovedMount(File);

fn open_dir_at(parent: &File, name: &CStr, same_mount: bool) -> io::Result<File> {
    let how = OpenHow {
        flags: (libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64,
        mode: 0,
        // RESOLVE_NO_XDEV includes bind mounts, even of the same device.
        resolve: RESOLVE_BENEATH
            | RESOLVE_NO_MAGICLINKS
            | RESOLVE_NO_SYMLINKS
            | if same_mount { 0x01 } else { 0 },
    };
    // SAFETY: held parent and valid pointers for the exact open_how ABI.
    let result = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    wrap_fd(i32::try_from(result).map_err(|_| invalid("invalid descriptor result"))?)
}

fn checked_relative_dir(mut root: File, path: &Path, same_mount: bool) -> io::Result<File> {
    // SAFETY: geteuid has no memory inputs or outputs.
    let current_uid = unsafe { libc::geteuid() };
    for c in path.components() {
        let std::path::Component::Normal(component) = c else {
            return Err(invalid("directory contains a non-normal component"));
        };
        let name =
            CString::new(component.as_bytes()).map_err(|_| invalid("directory contains NUL"))?;
        let child = open_dir_at(&root, &name, same_mount)?;
        let meta = child.metadata()?;
        if !meta.is_dir()
            || !matches!(meta.uid(), 0) && meta.uid() != current_uid
            || meta.mode() & 0o022 != 0
        {
            return Err(invalid(
                "directory ancestor is not under the trusted owner policy",
            ));
        }
        root = child;
    }
    Ok(root)
}

fn bounded_proc_text(path: &str, limit: u64) -> io::Result<String> {
    let mut text = String::new();
    File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(invalid("kernel mount metadata exceeded bounded input"));
    }
    Ok(text)
}

fn mount_is_writable_ext4(info: &str, mount_id: u64) -> bool {
    info.lines()
        .filter_map(|line| line.split_once(" - "))
        .any(|(left, right)| {
            let mut fields = left.split_ascii_whitespace();
            let id = fields.next().and_then(|v| v.parse::<u64>().ok());
            let mount_opts = fields.nth(4);
            let kind = right.split_ascii_whitespace().next();
            id == Some(mount_id)
                && kind == Some("ext4")
                && mount_opts.is_some_and(|opts| opts.split(',').any(|opt| opt == "rw"))
        })
}

impl ApprovedMount {
    fn verified_extent(path: &Path) -> io::Result<Self> {
        let relative = path
            .strip_prefix("/")
            .map_err(|_| invalid("mount anchor must be absolute"))?;
        // SAFETY: fixed root path and non-creating flags.
        let root =
            wrap_fd(unsafe { libc::open(c"/".as_ptr(), libc::O_DIRECTORY | libc::O_CLOEXEC) })?;
        let base = checked_relative_dir(root, relative, false)?;
        let fdinfo = bounded_proc_text(&format!("/proc/self/fdinfo/{}", base.as_raw_fd()), 4096)?;
        let mount_id = fdinfo
            .lines()
            .find_map(|s| s.strip_prefix("mnt_id:"))
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| invalid("kernel did not report anchor mount identity"))?;
        let mounts = bounded_proc_text("/proc/self/mountinfo", 1024 * 1024)?;
        if !mount_is_writable_ext4(&mounts, mount_id) {
            return Err(invalid("managed recovery has no verified ext4 mount"));
        }
        Ok(Self(base))
    }

    fn open_locked_dir(&self, relative: &Path) -> io::Result<LockedWitnessDirectory> {
        if relative.as_os_str().is_empty() {
            return Err(invalid("recovery directory must be beneath its anchor"));
        }
        let file = checked_relative_dir(self.0.try_clone()?, relative, true)?;
        let meta = file.metadata()?;
        // SAFETY: geteuid has no memory inputs or outputs.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(invalid("recovery directory must be private and owned"));
        }
        // SAFETY: retained directory, fixed private leaf, exclusive resolution.
        let fd = unsafe {
            libc::openat(
                file.as_raw_fd(),
                c"daemon.lock".as_ptr(),
                libc::O_RDWR
                    | libc::O_CREAT
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NONBLOCK,
                0o600 as libc::mode_t,
            )
        };
        let lock = wrap_fd(fd)?;
        let lock_meta = lock.metadata()?;
        if !lock_meta.is_file()
            || lock_meta.uid() != meta.uid()
            || lock_meta.mode() & 0o077 != 0
            || lock_meta.nlink() != 1
        {
            return Err(invalid("recovery lock is not the expected private object"));
        }
        lock.try_lock().map_err(|err| match err {
            std::fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
            std::fs::TryLockError::Error(err) => err,
        })?;
        Ok(LockedWitnessDirectory {
            directory: WitnessDirectory(file),
            _lock: lock,
        })
    }
}

struct LockedWitnessDirectory {
    directory: WitnessDirectory,
    _lock: File,
}

#[test]
fn mount_info_uses_the_pinned_anchor_id_and_exact_type() {
    let metadata = "54 21 0:3 / /tmp rw - tmpfs tmpfs rw
61 21 8:4 / /work rw - ext4 /dev/synthetic rw
62 21 8:4 / /other ro - ext4 /dev/synthetic rw
";
    assert!(mount_is_writable_ext4(metadata, 61));
    assert!(!mount_is_writable_ext4(metadata, 54));
    assert!(!mount_is_writable_ext4(metadata, 62));
    assert!(!mount_is_writable_ext4(metadata, 63));
}

/// Optional deliberate native probe. CI doesn't claim ext4-specific evidence
/// until supplied a dedicated verified isolated anchor.
#[test]
#[ignore = "requires MNEMOSYNE_TEST_EXT4_ANCHOR to identify isolated ext4 storage"]
fn native_ext4_witness_and_daemon_share_the_same_lock() {
    use std::{fs, os::unix::fs::DirBuilderExt};
    let anchor_path =
        std::path::PathBuf::from(std::env::var_os("MNEMOSYNE_TEST_EXT4_ANCHOR").unwrap());
    let anchor = ApprovedMount::verified_extent(&anchor_path).unwrap();
    let leaf = format!("mnemosyne-witness-ext4-{}", Uuid::new_v4());
    let test_dir = anchor_path.join(&leaf);
    fs::DirBuilder::new().mode(0o700).create(&test_dir).unwrap();
    let held = anchor.open_locked_dir(Path::new(&leaf)).unwrap();
    let lock_path = test_dir.join("daemon.lock");
    assert!(matches!(
        crate::DataDirLock::try_acquire(&lock_path, Uuid::new_v4()),
        Err(crate::PlatformError::AlreadyLocked(_))
    ));
    held.directory.publish(b"synthetic ext4 witness").unwrap();
    drop(held);
    let daemon_lock = crate::DataDirLock::try_acquire(&lock_path, Uuid::new_v4()).unwrap();
    assert!(
        matches!(anchor.open_locked_dir(Path::new(&leaf)), Err(err) if err.kind() == io::ErrorKind::WouldBlock)
    );
    drop(daemon_lock);
    let held = anchor.open_locked_dir(Path::new(&leaf)).unwrap();
    assert_eq!(
        held.directory.read().unwrap().as_deref(),
        Some(b"synthetic ext4 witness".as_slice())
    );
    drop(held);
    fs::remove_file(test_dir.join(WITNESS.to_str().unwrap())).unwrap();
    fs::remove_file(lock_path).unwrap();
    fs::remove_dir(test_dir).unwrap();
}

fn rename_witness(dirfd: RawFd, temporary: &CStr) -> io::Result<()> {
    // SAFETY: both NUL-terminated entries are in the same retained directory.
    // renameat operates on terminal entries and does not traverse the destination.
    if unsafe { libc::renameat(dirfd, temporary.as_ptr(), dirfd, WITNESS.as_ptr()) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Pure authorization transitions. File publication is a separate, fallible
/// step. Callers may only act on a durable published state; a proposed next
/// state is not permission to open or replace anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryWitness {
    version: u8,
    installation_id: Uuid,
    device: u64,
    directory_inode: u64,
    generation: i64,
    floor_ms: i64,
    state: RecoveryState,
    last_activation: Option<Activation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "phase", deny_unknown_fields)]
enum RecoveryState {
    Open,
    Sealed {
        seal_id: Uuid,
        digest: [u8; 32],
    },
    Pending {
        operation: Uuid,
        seal_id: Uuid,
        donor_digest: [u8; 32],
        candidate_digest: [u8; 32],
        next_generation: i64,
        next_floor_ms: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Activation {
    operation: Uuid,
    digest: [u8; 32],
    generation: i64,
    floor_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveImage {
    Healthy,
    MissingOrInvalid,
}

#[derive(Debug, PartialEq, Eq)]
enum Startup {
    OpenAllowed,
    RecoveryAvailable,
    Refuse,
    ConsumeSealFirst,
}

impl RecoveryWitness {
    fn validated(
        self,
        directory: &WitnessDirectory,
        expected_installation: Uuid,
    ) -> io::Result<Self> {
        let metadata = directory.0.metadata()?;
        if self.version != 1
            || self.installation_id != expected_installation
            || self.directory_inode != metadata.ino()
            || self.device != metadata.dev()
            || self.generation < 0
            || self.floor_ms < 0
        {
            return Err(invalid(
                "recovery witness does not match the managed installation",
            ));
        }
        if let RecoveryState::Pending {
            next_generation,
            next_floor_ms,
            ..
        } = self.state
            && (Some(next_generation) != self.generation.checked_add(1)
                || next_floor_ms < self.floor_ms)
        {
            return Err(invalid("recovery transition out of order"));
        }
        Ok(self)
    }

    fn startup(self, image: ActiveImage) -> Startup {
        match (self.state, image) {
            (RecoveryState::Open, ActiveImage::Healthy) => Startup::OpenAllowed,
            (RecoveryState::Sealed { .. }, ActiveImage::Healthy) => Startup::ConsumeSealFirst,
            (RecoveryState::Sealed { .. }, ActiveImage::MissingOrInvalid) => {
                Startup::RecoveryAvailable
            }
            (_, _) => Startup::Refuse,
        }
    }

    fn consume_seal(self, image: ActiveImage) -> io::Result<Self> {
        if self.startup(image) != Startup::ConsumeSealFirst {
            return Err(invalid("valid active image required before consuming seal"));
        }
        Ok(Self {
            state: RecoveryState::Open,
            ..self
        })
    }

    fn begin(
        self,
        image: ActiveImage,
        seal_id: Uuid,
        donor_digest: [u8; 32],
        activation: Activation,
        next_floor_ms: i64,
    ) -> io::Result<Self> {
        if self.startup(image) != Startup::RecoveryAvailable
            || self.state
                != (RecoveryState::Sealed {
                    seal_id,
                    digest: donor_digest,
                })
            || Some(activation.generation) != self.generation.checked_add(1)
            || next_floor_ms < self.floor_ms
            || activation.floor_ms != next_floor_ms
        {
            return Err(invalid("restore does not match the presently usable seal"));
        }
        Ok(Self {
            state: RecoveryState::Pending {
                operation: activation.operation,
                seal_id,
                donor_digest,
                candidate_digest: activation.digest,
                next_generation: activation.generation,
                next_floor_ms,
            },
            ..self
        })
    }

    fn finish(self, verified: Activation) -> io::Result<Self> {
        let RecoveryState::Pending {
            operation,
            candidate_digest,
            next_generation,
            next_floor_ms,
            ..
        } = self.state
        else {
            return Err(invalid("restore is not pending"));
        };
        if verified
            != (Activation {
                operation,
                digest: candidate_digest,
                generation: next_generation,
                floor_ms: next_floor_ms,
            })
        {
            return Err(invalid(
                "visible image and pending restore receipt do not match",
            ));
        }
        Ok(Self {
            state: RecoveryState::Open,
            generation: next_generation,
            floor_ms: next_floor_ms,
            last_activation: Some(verified),
            ..self
        })
    }
}

#[test]
fn sealed_startup_and_activation_require_separate_matching_steps() {
    use std::{fs, os::unix::fs::DirBuilderExt};
    let path = std::env::temp_dir().join(format!("mnemosyne-witness-state-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let dir = WitnessDirectory::open(&path).unwrap();
    let metadata = dir.0.metadata().unwrap();
    let seal_id = Uuid::new_v4();
    let installation_id = Uuid::new_v4();
    let sealed = RecoveryWitness {
        version: 1,
        installation_id,
        device: metadata.dev(),
        directory_inode: metadata.ino(),
        generation: 5,
        floor_ms: 40,
        state: RecoveryState::Sealed {
            seal_id,
            digest: [1; 32],
        },
        last_activation: None,
    };
    assert!(sealed.validated(&dir, Uuid::new_v4()).is_err());
    let sealed = sealed.validated(&dir, installation_id).unwrap();
    assert_eq!(
        sealed.startup(ActiveImage::Healthy),
        Startup::ConsumeSealFirst
    );
    assert_eq!(
        sealed.startup(ActiveImage::MissingOrInvalid),
        Startup::RecoveryAvailable
    );
    assert!(sealed.consume_seal(ActiveImage::MissingOrInvalid).is_err());

    let activation = Activation {
        operation: Uuid::new_v4(),
        digest: [2; 32],
        generation: 6,
        floor_ms: 41,
    };
    let used = sealed.consume_seal(ActiveImage::Healthy).unwrap();
    assert!(
        used.begin(
            ActiveImage::MissingOrInvalid,
            seal_id,
            [1; 32],
            activation,
            41
        )
        .is_err()
    );
    assert!(
        sealed
            .begin(
                ActiveImage::MissingOrInvalid,
                seal_id,
                [3; 32],
                activation,
                41
            )
            .is_err()
    );
    let pending = sealed
        .begin(
            ActiveImage::MissingOrInvalid,
            seal_id,
            [1; 32],
            activation,
            41,
        )
        .unwrap();
    let payload = serde_json::to_vec(&pending).unwrap();
    dir.publish(&payload).unwrap();
    let loaded: RecoveryWitness = serde_json::from_slice(&dir.read().unwrap().unwrap()).unwrap();
    let pending = loaded.validated(&dir, installation_id).unwrap();
    assert_eq!(pending.startup(ActiveImage::Healthy), Startup::Refuse);
    let different_artifact = Activation {
        digest: [3; 32],
        ..activation
    };
    assert!(pending.finish(different_artifact).is_err());
    let completed = pending.finish(activation).unwrap();
    assert_eq!(
        completed.startup(ActiveImage::Healthy),
        Startup::OpenAllowed
    );
    assert_eq!(completed.last_activation, Some(activation));
    assert_eq!((completed.generation, completed.floor_ms), (6, 41));
    drop(dir);
    fs::remove_file(path.join(WITNESS.to_str().unwrap())).unwrap();
    fs::remove_dir(path).unwrap();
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
    let rename_unknown = witness.publish_with_steps(
        b"synthetic rename uncertainty",
        |_, _| Err(io::Error::from_raw_os_error(libc::EIO)),
        |_| panic!("directory flush must not run after an uncertain rename return"),
    );
    assert!(
        matches!(rename_unknown, Err(PublishError::OutcomeUnknown(err))
        if err.raw_os_error() == Some(libc::EIO))
    );
    assert_eq!(
        witness.read().unwrap().as_deref(),
        Some(b"synthetic sealed".as_slice())
    );
    // Only this test's newly created, isolated directory is involved.
    for entry in fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_str()
            .unwrap()
            .starts_with(".offline-witness-part-")
        {
            fs::remove_file(entry.path()).unwrap();
        }
    }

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

fn anchor_path_exists_guard(dir: &WitnessDirectory, leaf: &CStr) -> bool {
    // SAFETY: fixed leaf and verified retained dirfd. O_NOFOLLOW avoids following
    // any terminal link; errors other than missing are not treated as absence.
    let fd = unsafe {
        libc::openat(
            dir.0.as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    match wrap_fd(fd) {
        Ok(_) => true,
        Err(err) => err.kind() != io::ErrorKind::NotFound,
    }
}
fn hash_child(dir: &WitnessDirectory, name: &CStr) -> [u8; 32] {
    // SAFETY: fixed named test object and retained directory descriptor.
    let fd = unsafe {
        libc::openat(
            dir.0.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    let mut file = wrap_fd(fd).unwrap();
    let meta = file.metadata().unwrap();
    assert!(meta.is_file() && meta.nlink() == 1 && meta.len() < 1024 * 1024);
    let mut bytes = Vec::new();
    (&mut file)
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes.len() as u64, meta.len());
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}
#[test]
#[ignore = "child for the isolated native ext4 recovery fixture"]
fn native_ext4_pending_witness_child() {
    let anchor = std::path::PathBuf::from(std::env::var_os("MNEMOSYNE_TEST_EXT4_ANCHOR").unwrap());
    let leaf = std::env::var("MNEMOSYNE_RECOVERY_LEAF").unwrap();
    assert!(leaf.starts_with("mnemosyne-e1-ext4-") && !leaf.contains('/'));
    let id = std::env::var("MNEMOSYNE_RECOVERY_FIXTURE_ID").unwrap();
    assert_eq!(
        std::fs::read_to_string(anchor.join(&leaf).join("fixture.id")).unwrap(),
        id
    );
    let anchor = ApprovedMount::verified_extent(&anchor).unwrap();
    let locked = anchor.open_locked_dir(Path::new(&leaf)).unwrap();
    let old: RecoveryWitness =
        serde_json::from_slice(&locked.directory.read().unwrap().unwrap()).unwrap();
    let old = old
        .validated(&locked.directory, Uuid::parse_str(&id).unwrap())
        .unwrap();
    let phase =
        serde_json::from_str(&std::env::var("MNEMOSYNE_SYNTHETIC_ACTIVATION").unwrap()).unwrap();
    if std::env::var("MNEMOSYNE_FIXTURE_SWITCH").as_deref() == Ok("yes") {
        assert!(
            old.finish(phase).is_ok(),
            "verified receipt must match pending"
        );
        assert_eq!(hash_child(&locked.directory, c"candidate.db"), phase.digest);
        assert!(!anchor_path_exists_guard(
            &locked.directory,
            c"mnemosyne.db"
        ));
        let fd = locked.directory.0.as_raw_fd();
        // SAFETY: fixed validated leaf names inside the locked fixture.
        assert_eq!(
            unsafe { libc::renameat(fd, c"candidate.db".as_ptr(), fd, c"mnemosyne.db".as_ptr()) },
            0
        );
        locked.directory.0.sync_all().unwrap();
        std::process::exit(78);
    }
    let RecoveryState::Sealed { seal_id, digest } = old.state else {
        panic!("expected fresh seal")
    };
    let pending = old
        .begin(
            ActiveImage::MissingOrInvalid,
            seal_id,
            digest,
            phase,
            old.floor_ms,
        )
        .unwrap();
    locked
        .directory
        .publish(&serde_json::to_vec(&pending).unwrap())
        .unwrap();
    // Deliberately terminate this dedicated test child without unwinding. It
    // owns no user data; process-exit releases its native lock.
    std::process::exit(77);
}

#[test]
#[ignore = "requires documented build of the Storage test binary and a fresh ext4 anchor"]
fn native_ext4_synthetic_recovery_process_roundtrip() {
    use std::{
        env, fs,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        process::Command,
    };

    let anchor_path = std::path::PathBuf::from(env::var_os("MNEMOSYNE_TEST_EXT4_ANCHOR").unwrap());
    let storage_test =
        std::path::PathBuf::from(env::var_os("MNEMOSYNE_RECOVERY_STORAGE_TEST").unwrap());
    assert!(storage_test.is_absolute() && storage_test.is_file());
    let anchor = ApprovedMount::verified_extent(&anchor_path).unwrap();
    let installation = Uuid::new_v4();
    let leaf = format!("mnemosyne-e1-ext4-{installation}");
    let dir = anchor_path.join(&leaf);
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(dir.join("fixture.id"))
        .unwrap()
        .write_all(installation.to_string().as_bytes())
        .unwrap();
    let op = Uuid::new_v4();
    let spawn = |phase: &str, hash: [u8; 32]| {
        let hex: String = hash.iter().map(|v| format!("{v:02x}")).collect();
        let output = Command::new(&storage_test)
            .args([
                "--exact",
                "memory::tests::native_ext4_recovery_storage_child",
                "--ignored",
                "--nocapture",
            ])
            .env("MNEMOSYNE_RECOVERY_FIXTURE", &dir)
            .env("MNEMOSYNE_RECOVERY_FIXTURE_ID", installation.to_string())
            .env("MNEMOSYNE_RECOVERY_OPERATION", op.to_string())
            .env("MNEMOSYNE_RECOVERY_DIGEST", hex)
            .env("MNEMOSYNE_FIXTURE_PHASE", phase)
            .output()
            .unwrap();
        let output_text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && output_text.contains("1 passed"),
            "{phase}: {output_text} {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let held = anchor.open_locked_dir(Path::new(&leaf)).unwrap();
    spawn("seed", [0; 32]);
    for sidecar in [
        "mnemosyne.db-wal",
        "mnemosyne.db-shm",
        "mnemosyne.db-journal",
    ] {
        assert!(
            !dir.join(sidecar).exists(),
            "fixture is not clean: {sidecar}"
        );
    }
    let live = dir.join("mnemosyne.db");
    let donor = dir.join("sealed.db");
    let mut source = fs::File::open(&live).unwrap();
    let mut snapshot = fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(&donor)
        .unwrap();
    let written = std::io::copy(&mut (&mut source).take(1024 * 1024), &mut snapshot).unwrap();
    assert!(written < 1024 * 1024);
    snapshot.sync_all().unwrap();
    drop(snapshot);
    drop(source);
    held.directory.0.sync_all().unwrap();
    let digest = hash_child(&held.directory, c"sealed.db");
    assert_eq!(digest, hash_child(&held.directory, c"mnemosyne.db"));
    assert!(std::fs::metadata(&donor).unwrap().len() < 1024 * 1024);
    let proof: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("synthetic-proof.json")).unwrap()).unwrap();
    let meta = held.directory.0.metadata().unwrap();
    let sealed = RecoveryWitness {
        version: 1,
        installation_id: installation,
        device: meta.dev(),
        directory_inode: meta.ino(),
        generation: proof["generation"].as_i64().unwrap(),
        floor_ms: proof["floor"].as_i64().unwrap(),
        state: RecoveryState::Sealed {
            seal_id: Uuid::new_v4(),
            digest,
        },
        last_activation: None,
    };
    held.directory
        .publish(&serde_json::to_vec(&sealed).unwrap())
        .unwrap();
    fs::rename(&live, dir.join("synthetic-media-retired.db")).unwrap();
    held.directory.0.sync_all().unwrap();
    assert_eq!(
        sealed.startup(ActiveImage::MissingOrInvalid),
        Startup::RecoveryAvailable
    );
    spawn("prepare", digest);
    for sidecar in [
        "candidate.db-wal",
        "candidate.db-shm",
        "candidate.db-journal",
    ] {
        assert!(
            !dir.join(sidecar).exists(),
            "candidate is not clean: {sidecar}"
        );
    }
    let staged = Activation {
        operation: op,
        digest: hash_child(&held.directory, c"candidate.db"),
        generation: 1,
        floor_ms: sealed.floor_ms,
    };
    spawn("inspect_candidate", staged.digest);
    assert_eq!(hash_child(&held.directory, c"candidate.db"), staged.digest);
    drop(held);

    let child = |switch| {
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "recovery_witness::native_ext4_pending_witness_child",
                "--ignored",
            ])
            .env("MNEMOSYNE_TEST_EXT4_ANCHOR", &anchor_path)
            .env("MNEMOSYNE_RECOVERY_LEAF", &leaf)
            .env("MNEMOSYNE_RECOVERY_FIXTURE_ID", installation.to_string())
            .env(
                "MNEMOSYNE_SYNTHETIC_ACTIVATION",
                serde_json::to_string(&staged).unwrap(),
            )
            .env("MNEMOSYNE_FIXTURE_SWITCH", switch)
            .output()
            .unwrap()
    };
    let exited = child("no");
    assert_eq!(exited.status.code(), Some(77), "{exited:?}");
    let held = anchor.open_locked_dir(Path::new(&leaf)).unwrap();
    let pending: RecoveryWitness =
        serde_json::from_slice(&held.directory.read().unwrap().unwrap()).unwrap();
    let pending = pending.validated(&held.directory, installation).unwrap();
    assert_eq!(
        pending.startup(ActiveImage::MissingOrInvalid),
        Startup::Refuse
    );
    assert!(!live.exists());
    assert_eq!(hash_child(&held.directory, c"candidate.db"), staged.digest);
    drop(held);
    let switched = child("yes");
    assert_eq!(switched.status.code(), Some(78), "{switched:?}");
    let held = anchor.open_locked_dir(Path::new(&leaf)).unwrap();
    let pending: RecoveryWitness =
        serde_json::from_slice(&held.directory.read().unwrap().unwrap()).unwrap();
    let pending = pending.validated(&held.directory, installation).unwrap();
    assert_eq!(pending.startup(ActiveImage::Healthy), Startup::Refuse);
    assert!(live.exists());
    assert!(!anchor_path_exists_guard(&held.directory, c"candidate.db"));
    assert_eq!(hash_child(&held.directory, c"mnemosyne.db"), staged.digest);
    spawn("inspect_active", staged.digest);
    assert_eq!(hash_child(&held.directory, c"mnemosyne.db"), staged.digest);
    let activation = pending.finish(staged).unwrap();
    held.directory
        .publish(&serde_json::to_vec(&activation).unwrap())
        .unwrap();
    let reopened: RecoveryWitness =
        serde_json::from_slice(&held.directory.read().unwrap().unwrap()).unwrap();
    assert_eq!(reopened.last_activation, Some(staged));
    assert_eq!(reopened.startup(ActiveImage::Healthy), Startup::OpenAllowed);
    spawn("verify", digest);
    assert_eq!(hash_child(&held.directory, c"sealed.db"), digest);
    drop(held);
    fs::remove_dir_all(&dir).unwrap();
}
