//! A nested host can leave additional inheritable copies of its standard
//! streams in the launcher. Restrict inheritance at CreateProcessW itself.
use std::{
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::{self, PipeWriter},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
        WaitForSingleObject,
    },
};

pub struct BackgroundChild(OwnedHandle);

impl BackgroundChild {
    pub fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        let handle = self.0.as_raw_handle();
        // SAFETY: owned process handle, zero timeout, writable exit-code slot.
        unsafe {
            match WaitForSingleObject(handle, 0) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    if GetExitCodeProcess(handle, &mut code) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

/// Inputs are executable/path names or fixed CLI switches, hashes and UUIDs.
/// None may contain a literal quote. Double final backslashes before the
/// closing quote for the Windows argv parser, preserving arbitrary UTF-16.
fn command_line(exe: &Path, args: &[OsString]) -> io::Result<Vec<u16>> {
    let mut line = Vec::new();
    for arg in std::iter::once(exe.as_os_str()).chain(args.iter().map(OsString::as_os_str)) {
        if !line.is_empty() {
            line.push(32);
        }
        line.push(34);
        let mut trailing = 0;
        for c in arg.encode_wide() {
            if c == 0 || c == 34 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            trailing = if c == 92 { trailing + 1 } else { 0 };
            line.push(c);
        }
        line.extend(std::iter::repeat_n(92, trailing));
        line.push(34);
    }
    line.push(0);
    if line.len() > 32767 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(line)
}

struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: created only after successful initialization; the caller's
        // aligned allocation and handle array both outlive this guard.
        unsafe { DeleteProcThreadAttributeList(self.0) };
    }
}

pub(super) fn launch(
    exe: &Path,
    args: &[OsString],
    writer: PipeWriter,
) -> io::Result<BackgroundChild> {
    launch_with_input(exe, args, writer, None)
}
pub(super) fn launch_with_input(
    exe: &Path,
    args: &[OsString],
    writer: PipeWriter,
    input: Option<std::io::PipeReader>,
) -> io::Result<BackgroundChild> {
    if !exe.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut line = command_line(exe, args)?;
    let image: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let sink = OpenOptions::new()
        .read(true)
        .write(true)
        .open(OsStr::new("NUL"))?;
    let mut handles = vec![writer.as_raw_handle(), sink.as_raw_handle()];
    if let Some(reader) = &input {
        handles.push(reader.as_raw_handle())
    }
    let mut bytes = 0;
    // SAFETY: Windows documents the null first call as a size query.
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
    if bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let ptr = storage.as_mut_ptr().cast();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: only the fresh private pipe ends and null device become inheritable.
    // Neither the caller's stdio flags nor its Job membership are touched.
    // Buffers, list, handles and writable command line live through the
    // synchronous call. The explicit image is not resolved through a shell.
    unsafe {
        for &handle in &handles {
            if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if InitializeProcThreadAttributeList(ptr, 1, 0, &mut bytes) == 0 {
            return Err(io::Error::last_os_error());
        }
        let attrs = Attributes(ptr);
        if UpdateProcThreadAttribute(
            attrs.0,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(handles.as_slice()),
            null_mut(),
            null(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: *handles.last().ok_or(io::ErrorKind::InvalidInput)?,
                hStdOutput: handles[0],
                hStdError: handles[1],
                ..Default::default()
            },
            lpAttributeList: attrs.0,
        };
        if CreateProcessW(
            image.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP,
            null(),
            null(),
            std::ptr::from_ref(&startup).cast(),
            &mut info,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        // CreateProcessW transferred ownership of both handles, once each.
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(BackgroundChild(OwnedHandle::from_raw_handle(info.hProcess)))
    }
}
