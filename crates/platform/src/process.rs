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
        windows_spawn(&mut cmd)
    }

    #[cfg(not(windows))]
    let _child = cmd.spawn().map_err(|e| PlatformError::Io {
        context: format!("spawn detached background process {}", exe.display()),
        detail: e.to_string(),
    })?;
    #[cfg(not(windows))]
    Ok(())
}

#[cfg(windows)]
fn windows_spawn(cmd: &mut Command) -> Result<(), PlatformError> {
    use std::{
        io,
        os::windows::{io::AsRawHandle, process::CommandExt},
    };
    use windows_sys::Win32::{
        Foundation::{
            FALSE, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
            SetHandleInformation,
        },
        System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW},
    };

    fn set_inheritable(handle: HANDLE, inherit: bool) -> io::Result<()> {
        let flags = if inherit { HANDLE_FLAG_INHERIT } else { 0 };
        // SAFETY: The caller supplies a live process standard handle. Only the inherit bit is modified.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, flags) } == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    // Stdio::null() supplies the child's three standard streams. Temporarily
    // clear inheritance on the parent's own handles during the foreground CLI's spawn.
    let mut changed = Vec::new();
    let launch = (|| -> io::Result<()> {
        for handle in [
            io::stdin().as_raw_handle(),
            io::stdout().as_raw_handle(),
            io::stderr().as_raw_handle(),
        ] {
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                continue;
            }
            let mut flags = 0;
            // SAFETY: handle came from the current process standard streams; flags is writable.
            if unsafe { GetHandleInformation(handle, &mut flags) } == FALSE {
                return Err(io::Error::last_os_error());
            }
            if flags & HANDLE_FLAG_INHERIT != 0 {
                set_inheritable(handle, false)?;
                changed.push(handle);
            }
        }
        cmd.spawn()?;
        Ok(())
    })();
    let mut restore_errors = Vec::new();
    for handle in changed {
        if let Err(err) = set_inheritable(handle, true) {
            restore_errors.push(err.to_string());
        }
    }
    if !restore_errors.is_empty() {
        return Err(PlatformError::Io {
            context: if launch.is_ok() {
                "daemon started, but restoring parent handle flags failed"
            } else {
                "daemon launch and restoring parent handle flags failed"
            }
            .to_owned(),
            detail: restore_errors.join(", "),
        });
    }
    launch.map_err(|err| PlatformError::Io {
        context: "prepare Windows handle inheritance or spawn detached daemon".to_owned(),
        detail: err.to_string(),
    })
}

#[cfg(windows)]
mod windows_checked;
#[cfg(windows)]
pub use windows_checked::BackgroundChild;
#[cfg(unix)]
pub type BackgroundChild = std::process::Child;

pub fn spawn_resume(
    exe: &Path,
) -> std::io::Result<(BackgroundChild, std::io::PipeReader, std::io::PipeWriter)> {
    let (reader, out) = std::io::pipe()?;
    let (input, writer) = std::io::pipe()?;
    let args = [OsString::from("__daily-resume-child")];
    #[cfg(windows)]
    let child = windows_checked::launch_with_input(exe, &args, out, Some(input))?;
    #[cfg(unix)]
    let child = {
        use std::os::unix::process::CommandExt;
        Command::new(exe)
            .args(args)
            .process_group(0)
            .stdin(input)
            .stdout(out)
            .stderr(Stdio::null())
            .spawn()?
    };
    Ok((child, reader, writer))
}
pub struct Launch {
    pub child: BackgroundChild,
    pub reader: std::io::PipeReader,
}

/// The launcher receives exactly one independent pipe, never a copy of its own
/// output stream. All fallible setup precedes process creation.
pub fn spawn_announcing(exe: &Path, args: &[OsString]) -> std::io::Result<Launch> {
    let (reader, writer) = std::io::pipe()?;
    #[cfg(windows)]
    let child = windows_checked::launch(exe, args, writer)?;
    #[cfg(unix)]
    let child = {
        use std::os::unix::process::CommandExt;
        Command::new(exe)
            .args(args)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(Stdio::null())
            .spawn()?
    };
    Ok(Launch { child, reader })
}
