use std::{
    env, fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use uuid::Uuid;

use crate::error::StorageError;

/// Isolated temporary directory for storage tests and reproducible benchmarks.
///
/// Creates a unique subdirectory under `std::env::temp_dir()` (with `0700` mode on Unix)
/// and removes it on drop with bounded retries to accommodate Windows file-handle release timing.
#[derive(Debug)]
pub struct IsolatedTempDir {
    path: PathBuf,
}

impl IsolatedTempDir {
    pub fn new(label: &str) -> Result<Self, StorageError> {
        if label.is_empty()
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(StorageError::InvalidArgument(
                "temporary directory label must contain only ASCII alphanumeric, '-' or '_' characters"
                    .to_owned(),
            ));
        }

        let dir_name = format!("mnemosyne-{label}-{}", Uuid::new_v4());
        let path = env::temp_dir().join(dir_name);

        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&path)
                .map_err(|e| StorageError::Io(e.to_string()))?;
        }

        #[cfg(not(unix))]
        {
            fs::create_dir_all(&path).map_err(|e| StorageError::Io(e.to_string()))?;
        }

        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolatedTempDir {
    fn drop(&mut self) {
        for attempt in 0..5_u64 {
            if !self.path.exists() || fs::remove_dir_all(&self.path).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(10 * (attempt + 1)));
        }
    }
}
