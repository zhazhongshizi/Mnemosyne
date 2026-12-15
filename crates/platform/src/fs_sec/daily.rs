//! Private single-profile store. No discovery, recursive creation or in-place repair.
use super::*;
use crate::workspace::{managed_key, validate_local_path};
use std::{env, io::ErrorKind, path::PathBuf, time::Instant};

const NAME: &str = "target-v1.json";
const LIMIT: usize = 65536;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Conflict,
    Timeout,
    PublishUnknown,
}
use Failure::*;
type Result<T> = std::result::Result<T, Failure>;

fn base() -> Result<PathBuf> {
    let var = |key: &str| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    #[cfg(windows)]
    let u = var("LOCALAPPDATA").ok_or(Invalid)?;
    #[cfg(target_os = "macos")]
    let u = var("HOME")
        .ok_or(Invalid)?
        .join("Library")
        .join("Application Support");
    #[cfg(all(unix, not(target_os = "macos")))]
    let u = match var("XDG_DATA_HOME") {
        Some(p) => p,
        None => var("HOME").ok_or(Invalid)?.join(".local").join("share"),
    };
    Ok(u)
}

fn missing(p: &Path) -> Result<bool> {
    match fs::symlink_metadata(p) {
        Ok(m) if !m.is_symlink() && !is_reparse_point(&m) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        _ => Err(Invalid),
    }
}

fn key(path: &Path, dir: bool) -> Result<String> {
    managed_key(path, dir).map_err(|_| Invalid)
}

#[cfg(windows)]
fn trusted_base(u: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
    let mut root: Vec<u16> = u
        .ancestors()
        .last()
        .ok_or(Invalid)?
        .as_os_str()
        .encode_wide()
        .collect();
    root.push(0);
    let mut format = [0u16; 32];
    // SAFETY: root is NUL terminated, format is writable for the supplied length.
    let ok = unsafe {
        GetDriveTypeW(root.as_ptr()) == 3
            && GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                format.as_mut_ptr(),
                format.len() as u32,
            ) != 0
    };
    if !ok
        || !format
            .iter()
            .copied()
            .take_while(|c| *c != 0)
            .eq("NTFS".encode_utf16())
    {
        return Err(Invalid);
    }
    for path in u.ancestors() {
        let file = open_no_follow(path, true, false, false).map_err(|_| Invalid)?;
        win_acl::inspect_acl(&file, path, false, Some(path == u)).map_err(|_| Invalid)?;
    }
    Ok(())
}

#[cfg(unix)]
fn trusted_base(u: &Path) -> Result<()> {
    use std::os::unix::{fs::MetadataExt, io::AsRawFd};
    let file = open_no_follow(u, true, false, false).map_err(|_| Invalid)?;
    let m = file.metadata().map_err(|_| Invalid)?;
    // SAFETY: geteuid has no preconditions, file remains open and statfs is an output buffer.
    let (uid, info) = unsafe {
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        if libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) != 0 {
            return Err(Invalid);
        }
        (libc::geteuid(), info.assume_init())
    };
    #[cfg(target_os = "linux")]
    let supported = matches!(
        info.f_type as u64,
        0xef53 | 0x58465342 | 0x9123683e | 0x01021994 | 0x794c7630
    );
    #[cfg(target_os = "macos")]
    let supported = info.f_flags & libc::MNT_LOCAL as u32 != 0;
    if !supported || m.uid() != uid || m.mode() & 0o022 != 0 {
        return Err(Invalid);
    }
    Ok(())
}

fn inspect_base(raw: &Path) -> Result<(PathBuf, String)> {
    validate_local_path(raw).map_err(|_| Invalid)?;
    let id = key(raw, true)?;
    let u = fs::canonicalize(raw).map_err(|_| Invalid)?;
    validate_local_path(&u).map_err(|_| Invalid)?;
    trusted_base(&u)?;
    if key(&u, true)? != id {
        return Err(Invalid);
    }
    for ancestor in u.ancestors() {
        if !missing(&ancestor.join(".git"))? {
            return Err(Invalid);
        }
    }
    Ok((u, id))
}

fn exact_mode(file: &fs::File, dir: bool) -> Result<()> {
    let m = file.metadata().map_err(|_| Invalid)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.mode() & 0o7777 != if dir { 0o700 } else { 0o600 } {
            return Err(Invalid);
        }
    }
    #[cfg(windows)]
    if !dir && m.permissions().readonly() {
        return Err(Invalid);
    }
    Ok(())
}

// Match the PAL key on the very handle whose ACL, link count and bytes
// we inspect. A name-only check would not bind the read to that object.
#[cfg(windows)]
fn handle_key(file: &fs::File) -> Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: file owns a live handle and info is a correctly sized output buffer.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(Invalid);
    }
    Ok(format!(
        "{:x}:{:032x}",
        info.VolumeSerialNumber,
        u128::from_le_bytes(info.FileId.Identifier)
    ))
}
#[cfg(unix)]
fn handle_key(file: &fs::File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().map_err(|_| Invalid)?;
    Ok(format!("{:x}:{:x}", m.dev(), m.ino()))
}

fn directory(p: &Path) -> Result<String> {
    let id = key(p, true)?;
    let file = open_no_follow(p, true, false, false).map_err(|_| Invalid)?;
    verify_open_object(p, &file, true, true).map_err(|_| Invalid)?;
    exact_mode(&file, true)?;
    #[cfg(unix)]
    trusted_base(p)?;
    if handle_key(&file)? != id || !missing(&p.join(".git"))? || key(p, true)? != id {
        return Err(Invalid);
    }
    Ok(id)
}

#[derive(PartialEq, Eq)]
struct Record {
    id: String,
    bytes: Vec<u8>,
}
fn read(p: &Path) -> Result<Record> {
    let id = key(p, false)?;
    let file = open_no_follow(p, false, false, false).map_err(|_| Invalid)?;
    verify_open_object(p, &file, false, true).map_err(|_| Invalid)?;
    verify_single_link(&file, p).map_err(|_| Invalid)?;
    exact_mode(&file, false)?;
    if handle_key(&file)? != id {
        return Err(Invalid);
    }
    let bytes = read_bounded_handle(file, p, LIMIT).map_err(|_| Invalid)?;
    if key(p, false)? != id {
        return Err(Invalid);
    }
    Ok(Record { id, bytes })
}

pub struct Store {
    raw: PathBuf,
    u: PathBuf,
    base_key: String,
    dir: PathBuf,
    dir_key: Option<String>,
    record: Option<Record>,
}

impl Store {
    pub fn open() -> Result<Self> {
        Self::at(base()?)
    }
    fn at(raw: PathBuf) -> Result<Self> {
        let (u, base_key) = inspect_base(&raw)?;
        let dir = u.join("mnemosyne-daily");
        let mut s = Self {
            raw,
            u,
            base_key,
            dir,
            dir_key: None,
            record: None,
        };
        if !missing(&s.dir)? {
            s.dir_key = Some(directory(&s.dir)?);
            let path = s.dir.join(NAME);
            if !missing(&path)? {
                s.record = Some(read(&path)?);
            }
        }
        s.verify()?;
        Ok(s)
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        self.record.as_ref().map(|r| r.bytes.as_slice())
    }
    pub fn identities(&self) -> Option<(&str, &str)> {
        Some((&self.base_key, self.dir_key.as_deref()?))
    }

    fn verify_base(&self) -> Result<()> {
        let (u, id) = inspect_base(&self.raw)?;
        if u != self.u || id != self.base_key {
            return Err(Invalid);
        }
        Ok(())
    }
    fn verify_dirs(&self) -> Result<()> {
        self.verify_base()?;
        match &self.dir_key {
            None if missing(&self.dir)? => Ok(()),
            Some(id) if directory(&self.dir)? == *id => Ok(()),
            _ => Err(Invalid),
        }
    }
    pub fn verify(&self) -> Result<()> {
        self.verify_dirs()?;
        let path = self.dir.join(NAME);
        match &self.record {
            None if self.dir_key.is_none() || missing(&path)? => Ok(()),
            Some(record) if read(&path)? == *record => Ok(()),
            _ => Err(Invalid),
        }
    }
    /// Paths come from the same canonical, pinned observation. Only the two
    /// publication names must share a filesystem.
    pub fn separated(&self, targets: [(&Path, &str); 3]) -> Result<()> {
        self.separated_with(targets, |path| key(path, true))
    }

    fn separated_with(
        &self,
        targets: [(&Path, &str); 3],
        identity: impl Fn(&Path) -> Result<String>,
    ) -> Result<()> {
        let [(data, data_id), (runtime, runtime_id), (root, _)] = targets;
        // Existing F may have a different preserved case on case-insensitive
        // volumes. Compare its canonical spelling to the canonical target paths.
        let dir = if self.dir_key.is_some() {
            fs::canonicalize(&self.dir).map_err(|_| Invalid)?
        } else {
            self.dir.clone()
        };
        for (a, b) in [(data, runtime), (&dir, data), (&dir, runtime), (&dir, root)] {
            if a.starts_with(b) || b.starts_with(a) {
                return Err(Invalid);
            }
        }

        // Include U itself: a missing F would be below any target that
        // aliases U or one of its ancestors. U may also contain siblings.
        for path in self.u.ancestors() {
            let id = identity(path)?;
            if (path == self.u && id != self.base_key)
                || targets.iter().any(|(_, target)| *target == id)
            {
                return Err(Invalid);
            }
        }
        if let Some(profile) = &self.dir_key {
            if identity(&dir)? != *profile {
                return Err(Invalid);
            }
        } else if !missing(&dir)? {
            return Err(Invalid);
        }
        // Compare each pinned leaf to the opposite chain, never two entire
        // chains: sharing an ordinary ancestor (or a volume) is legitimate.
        for (target, pin) in targets {
            for path in target.ancestors() {
                let id = identity(path)?;
                if (path == target && id != pin)
                    || self.dir_key.as_ref() == Some(&id)
                    || (target == data && id == runtime_id)
                    || (target == runtime && id == data_id)
                {
                    return Err(Invalid);
                }
            }
        }
        Ok(())
    }

    pub fn prepare(&mut self, deadline: Instant) -> Result<()> {
        if self.record.is_some() {
            return Err(Invalid);
        }
        self.verify_base()?;
        if self.dir_key.is_none() {
            if Instant::now() >= deadline {
                return Err(Timeout);
            }
            #[cfg(windows)]
            let created = win_acl::create_exclusive(&self.dir).map_err(|_| Invalid)?;
            #[cfg(unix)]
            let created = {
                use std::os::unix::fs::DirBuilderExt;
                match fs::DirBuilder::new().mode(0o700).create(&self.dir) {
                    Ok(()) => true,
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
                    _ => return Err(Invalid),
                }
            };
            self.verify_base()?;
            if !created {
                return Err(Conflict);
            }
            self.dir_key = Some(directory(&self.dir)?);
        }
        self.verify_dirs()?;
        if !missing(&self.dir.join(NAME))? {
            return Err(Conflict);
        }
        Ok(())
    }

    /// Synchronous through confirmation. No detached writer can publish on timeout.
    pub fn publish(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        check: impl FnMut(&Self) -> bool,
    ) -> Result<()> {
        self.publish_inner(bytes, deadline, check, Instant::now)
    }
    fn publish_inner(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        mut check: impl FnMut(&Self) -> bool,
        now: impl Fn() -> Instant,
    ) -> Result<()> {
        if self.record.is_some()
            || self.dir_key.is_none()
            || bytes.is_empty()
            || bytes.len() > LIMIT
        {
            return Err(Invalid);
        }
        self.verify_dirs()?;
        let dest = self.dir.join(NAME);
        let tmp = self.dir.join(format!(".daily-{}.tmp", Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| Invalid)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| Invalid)?;
        let id = handle_key(&file)?;
        if key(&tmp, false)? != id {
            return Err(Invalid);
        }
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| Invalid)?;
        drop(file);
        let pending = Record { id, bytes };
        let result = (|| {
            if !check(self) {
                return Err(Invalid);
            }
            self.verify_dirs()?;
            if read(&tmp)? != pending {
                return Err(Invalid);
            }
            if !missing(&dest)? {
                return Err(Conflict);
            }
            if now() >= deadline {
                return Err(Timeout);
            }
            match fs::hard_link(&tmp, &dest) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(Conflict),
                Err(_) => Err(PublishUnknown),
            }
        })();
        if let Err(e) = result {
            if e != PublishUnknown
                && self.verify_dirs().is_ok()
                && read(&tmp).is_ok_and(|r| r == pending)
            {
                let _ = fs::remove_file(&tmp);
            }
            return Err(e);
        }
        // A second name may now exist. From here on all uncertainty dominates
        // timeouts, loss of the target and conflicts. Never roll back dest.
        if self.verify_dirs().is_err()
            || key(&tmp, false).as_ref() != Ok(&pending.id)
            || key(&dest, false).as_ref() != Ok(&pending.id)
            || fs::remove_file(&tmp).is_err()
        {
            return Err(PublishUnknown);
        }
        self.record = Some(pending);
        if !check(self) || self.verify().is_err() || now() >= deadline {
            return Err(PublishUnknown);
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
#[path = "../../tests/support/daily_base.rs"]
mod daily_base;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, time::Duration};
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            #[cfg(windows)]
            let root = PathBuf::from(env::var_os("USERPROFILE").unwrap());
            #[cfg(unix)]
            let root = env::temp_dir().canonicalize().unwrap();
            let dir = root.join(format!("mnem-daily-test-{}", Uuid::new_v4()));
            ensure_private_dir(&dir).unwrap();
            let f = Self(dir);
            f.create_base();
            f
        }
        fn create_base(&self) {
            #[cfg(windows)]
            daily_base::create_user_base(&self.u());
            #[cfg(unix)]
            ensure_private_dir(&self.u()).unwrap();
        }
        fn u(&self) -> PathBuf {
            self.0.join("U")
        }
        fn open(&self) -> Store {
            Store::at(self.u()).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn end() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[test]
    fn trusted_absent_existing_and_indeterminate_never_adopt_a_racing_directory() {
        let f = Fixture::new();
        let mut loser = f.open();
        assert!(loser.identities().is_none());
        let mut winner = f.open();
        winner.prepare(end()).unwrap();
        assert_eq!(loser.prepare(end()), Err(Conflict));
        assert!(loser.identities().is_none());
        assert_eq!(winner.identities(), f.open().identities());
        assert!(fs::read_dir(&winner.dir).unwrap().next().is_none());
        fs::rename(&winner.dir, f.0.join("old")).unwrap();
        ensure_private_dir(&winner.dir).unwrap();
        assert_eq!(winner.verify(), Err(Invalid));
        fs::write(winner.dir.join(".git"), b"gitdir: elsewhere").unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::rename(&winner.dir, f.0.join("in-git")).unwrap();
        fs::write(&winner.dir, b"not a directory").unwrap();
        assert!(Store::at(f.u()).is_err());
        assert_eq!(fs::read(&winner.dir).unwrap(), b"not a directory");
    }

    #[test]
    fn replaced_base_before_load_or_before_creation_is_never_used() {
        let f = Fixture::new();
        let mut s = f.open();
        fs::rename(f.u(), f.0.join("old")).unwrap();
        assert!(Store::at(f.u()).is_err());
        f.create_base();
        assert_eq!(s.verify(), Err(Invalid));
        assert_eq!(s.prepare(end()), Err(Invalid));
        assert!(!s.dir.exists());
        fs::write(f.0.join(".git"), b"").unwrap();
        assert!(Store::at(f.u()).is_err());
    }

    #[test]
    fn sync_then_expiry_or_drift_never_dispatches_even_after_return() {
        for expired in [true, false] {
            let f = Fixture::new();
            let mut s = f.open();
            s.prepare(end()).unwrap();
            let deadline = end();
            let mut calls = 0;
            let result = s.publish_inner(
                b"pending".to_vec(),
                deadline,
                |_| {
                    calls += 1;
                    expired
                },
                || deadline,
            );
            assert_eq!(result, Err(if expired { Timeout } else { Invalid }));
            assert_eq!(calls, 1);
            assert!(!s.dir.join(NAME).exists());
            std::thread::sleep(Duration::from_millis(20));
            assert!(fs::read_dir(&s.dir).unwrap().next().is_none());
        }
    }

    #[test]
    fn competing_profile_and_truncated_temporary_file_are_not_overwritten() {
        let f = Fixture::new();
        let mut a = f.open();
        a.prepare(end()).unwrap();
        let mut b = f.open();
        let dest = a.dir.join(NAME);
        let partial = a.dir.join(".daily-interrupted.tmp");
        write_private_file_atomic(&partial, b"{").unwrap();
        assert!(f.open().bytes().is_none());
        a.publish(b"winner".to_vec(), end(), |_| true).unwrap();
        assert_eq!(b.publish(b"loser".to_vec(), end(), |_| true), Err(Conflict));
        assert_eq!(fs::read(&dest).unwrap(), b"winner");
        assert_eq!(fs::read(partial).unwrap(), b"{");
        write_private_file_atomic(&dest, b"winner").unwrap();
        assert_eq!(a.verify(), Err(Invalid));
    }

    #[test]
    fn unconfirmed_commit_dominates_expiry_or_target_drift() {
        for drift in [false, true] {
            let f = Fixture::new();
            let mut s = f.open();
            s.prepare(end()).unwrap();
            let deadline = end();
            let committed = Cell::new(false);
            let checked = Cell::new(false);
            let result = s.publish_inner(
                b"published".to_vec(),
                deadline,
                |_| {
                    if committed.replace(true) {
                        return !drift;
                    }
                    true
                },
                || {
                    if checked.replace(true) {
                        deadline
                    } else {
                        Instant::now()
                    }
                },
            );
            assert_eq!(result, Err(PublishUnknown));
            assert_eq!(f.open().bytes(), Some(b"published".as_slice()));
        }
    }

    #[test]
    fn unsafe_directory_or_changed_temporary_object_never_publishes() {
        let f = Fixture::new();
        let mut s = f.open();
        s.prepare(end()).unwrap();
        let dir = s.dir.clone();
        let result = s.publish(b"not committed".to_vec(), end(), |_| {
            let tmp = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
            fs::write(tmp, b"{").unwrap();
            true
        });
        assert_eq!(result, Err(Invalid));
        assert!(!dir.join(NAME).exists());
        loosen_permissions_for_testing(&dir, true).unwrap();
        assert!(Store::at(f.u()).is_err());
        assert!(verify_private_dir(&dir).is_err());
    }

    #[test]
    fn replacement_after_sync_cannot_redirect_publication() {
        for replace_base in [false, true] {
            let f = Fixture::new();
            let mut s = f.open();
            s.prepare(end()).unwrap();
            let path = if replace_base { f.u() } else { s.dir.clone() };
            let res = s.publish(b"private".to_vec(), end(), |_| {
                fs::rename(&path, f.0.join("saved")).unwrap();
                if replace_base {
                    f.create_base();
                } else {
                    ensure_private_dir(&path).unwrap();
                }
                true
            });
            assert_eq!(res, Err(Invalid));
            assert!(!s.dir.join(NAME).exists());
            assert!(!f.0.join("saved").join(NAME).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_read_only_directory_fail_closed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let f = Fixture::new();
        let dir = f.open().dir;
        symlink(f.0.join("missing"), &dir).unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::remove_file(&dir).unwrap();
        ensure_private_dir(&dir).unwrap();
        symlink(f.0.join("missing"), dir.join(NAME)).unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::remove_file(dir.join(NAME)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(f.u(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(Store::at(f.u()).is_err());
    }

    #[test]
    fn lexical_nesting_rejected_before_object_lookup() {
        let f = Fixture::new();
        let s = f.open();
        let d = f.0.join("D");
        let r = f.0.join("R");
        let root = f.0.join("root");
        let check = |data: &Path, runtime: &Path, workspace: &Path| {
            s.separated_with([(data, "d"), (runtime, "r"), (workspace, "w")], |_| {
                panic!("lexical overlap must reject before lookup")
            })
        };
        for p in [&s.dir, &s.u, &s.dir.join("child")] {
            assert!(check(p, &r, &root).is_err());
            assert!(check(&d, p, &root).is_err());
            assert!(check(&d, &r, p).is_err());
        }
        assert!(check(&d, &d.join("r"), &root).is_err());
        assert!(check(&r.join("d"), &r, &root).is_err());
    }

    #[test]
    fn aliases_in_either_direction_fail_before_and_after_creation() {
        let f = Fixture::new();
        let mut s = f.open();
        let ancestor = s.u.parent().unwrap().to_owned();
        let dirs = ["D", "R", "Root"].map(|name| ancestor.join(name).join("leaf"));
        // The same file index on two distinct synthetic volumes is legal.
        let targets = [
            (dirs[0].as_path(), "a:1"),
            (dirs[1].as_path(), "a:2"),
            (dirs[2].as_path(), "b:1"),
        ];
        let resolve = |p: &Path| -> Result<String> {
            for (path, id) in targets {
                if path == p {
                    return Ok(id.into());
                }
                if path.parent() == Some(p) {
                    return Ok(format!("parent-{id}"));
                }
            }
            key(p, true)
        };
        // Inject one alias, drift or failed lookup without changing any path.
        let reject =
            |store: &Store, pins: [(&Path, &str); 3], alias: &Path, value: Option<&str>| {
                let result = store.separated_with(pins, |p| {
                    if p == alias {
                        value.map(str::to_owned).ok_or(Invalid)
                    } else {
                        resolve(p)
                    }
                });
                assert_eq!(result, Err(Invalid));
            };
        s.separated_with(targets, resolve).unwrap();
        for (i, (_, id)) in targets.iter().enumerate() {
            reject(&s, targets, &ancestor, Some(id));
            let mut same_base = targets;
            same_base[i].1 = &s.base_key;
            reject(&s, same_base, targets[i].0, Some(&s.base_key));
        }
        assert!(!s.dir.exists());
        s.prepare(end()).unwrap();
        s.separated_with(targets, resolve).unwrap();
        let profile = s.dir_key.as_deref().unwrap();
        for (i, (target, id)) in targets.iter().copied().enumerate() {
            let mut same = targets;
            same[i].1 = profile;
            reject(&s, same, target, Some(profile));
            reject(&s, targets, target.parent().unwrap(), Some(profile));
            reject(&s, targets, &ancestor, Some(id));
            reject(&s, targets, target.parent().unwrap(), None);
            reject(&s, targets, target, Some("changed"));
        }
        reject(&s, targets, dirs[0].parent().unwrap(), Some(targets[1].1));
        reject(&s, targets, dirs[1].parent().unwrap(), Some(targets[0].1));
    }
}
