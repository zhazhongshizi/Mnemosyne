use std::{
    ffi::OsString,
    path::Path,
    process::{Command, Stdio},
};

use crate::error::PlatformError;

/// Spawns a detached background daemon process using an explicit `argv` array (zero shell usage),
/// ensuring parent `stdin`/`stdout`/`stderr` pipes are never inherited by the background daemon.
pub fn spawn_detached_background(exe: &Path, args: &[OsString]) -> Result<(), PlatformError> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    #[cfg(windows)]
    {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        // Clear HANDLE_FLAG_INHERIT on the caller's own std handles before `CreateProcessW`
        // (which uses `bInheritHandles = TRUE` when `Stdio::null()` handles are attached),
        // preventing the background daemon from keeping parent `Command::output()` pipes open.
        for raw in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            if !raw.is_null() {
                // SAFETY: `raw` is the live OS handle of std io stream; clearing `HANDLE_FLAG_INHERIT`
                // only affects child handle inheritance and keeps parent reads/writes intact.
                unsafe {
                    let _ = SetHandleInformation(raw, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }

        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    let _child = cmd.spawn().map_err(|e| PlatformError::Io {
        context: format!("spawn detached background process {}", exe.display()),
        detail: e.to_string(),
    })?;
    Ok(())
}
