use std::env;
#[cfg(target_os = "linux")]
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::PlatformError;

/// Summary of WSL2 / Interop runtime capabilities detected on the current host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslEnvironmentInfo {
    pub is_wsl_guest: bool,
    pub distro_name: Option<String>,
    pub interop_binfmt_present: bool,
}

/// Detects whether the current process is executing inside a WSL2 Linux guest and whether
/// Windows PE Interop (`WSLInterop` binfmt) is present.
pub fn detect_wsl_environment() -> WslEnvironmentInfo {
    let distro_name = env::var("WSL_DISTRO_NAME").ok().filter(|s| !s.is_empty());
    let interop_env = env::var_os("WSL_INTEROP").is_some();

    #[cfg(target_os = "linux")]
    let interop_binfmt = Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
        || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop-late").exists();

    #[cfg(not(target_os = "linux"))]
    let interop_binfmt = false;

    let is_wsl_guest =
        cfg!(target_os = "linux") && (distro_name.is_some() || interop_env || interop_binfmt);
    WslEnvironmentInfo {
        is_wsl_guest,
        distro_name,
        interop_binfmt_present: interop_binfmt || interop_env,
    }
}

fn validate_no_traversal_or_nul(raw: &str, sep: char) -> Result<Vec<&str>, PlatformError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(PlatformError::PathMapping(
            "path must be non-empty and must not contain NUL bytes".to_owned(),
        ));
    }
    let mut parts = Vec::new();
    for seg in raw.split(sep) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(PlatformError::PathMapping(
                "parent traversal ('..') is rejected in unnormalized cross-OS workspace mapping"
                    .to_owned(),
            ));
        }
        parts.push(seg);
    }
    Ok(parts)
}

/// Translates an absolute Windows path (drive path or `\\wsl.localhost\<Distro>\...` UNC path)
/// into its corresponding WSL2 POSIX path under `mount_root` (typically `"/mnt"`).
///
/// Pure PAL string/component parser — zero hardcoded usernames, drive letters, or shell calls.
pub fn windows_path_to_wsl(
    win_path: &str,
    mount_root: &str,
    expected_distro: Option<&str>,
) -> Result<String, PlatformError> {
    let trimmed = win_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(PlatformError::PathMapping(
            "Windows path must be non-empty".to_owned(),
        ));
    }

    // Strip Win32 verbatim prefix `\\?\` if present (unless `\\?\UNC\...`)
    let normalized_unc;
    let body = if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        normalized_unc = format!(r"\\{rest}");
        normalized_unc.as_str()
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest
    } else {
        trimmed
    };

    // Case 1: WSL UNC path `\\wsl.localhost\<Distro>\...` or `\\wsl$\<Distro>\...`
    let unc_rest = body
        .strip_prefix(r"\\wsl.localhost\")
        .or_else(|| body.strip_prefix(r"\\wsl$\"));
    if let Some(after_host) = unc_rest {
        let unified = after_host.replace('/', r"\");
        let mut iter = unified.splitn(2, '\\');
        let distro = iter.next().unwrap_or("");
        if distro.is_empty() {
            return Err(PlatformError::PathMapping(
                "WSL UNC path is missing distribution name".to_owned(),
            ));
        }
        if let Some(exp) = expected_distro
            && !distro.eq_ignore_ascii_case(exp)
        {
            return Err(PlatformError::PathMapping(format!(
                "WSL UNC distribution '{distro}' does not match expected '{exp}'"
            )));
        }
        let remainder = iter.next().unwrap_or("");
        let segments = validate_no_traversal_or_nul(remainder, '\\')?;
        if segments.is_empty() {
            return Ok("/".to_owned());
        }
        return Ok(format!("/{}", segments.join("/")));
    }

    // Case 2: Standard Windows drive path `<DriveLetter>:\...` or `<DriveLetter>:/...`
    let bytes = body.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive_lower = char::from(bytes[0].to_ascii_lowercase());
        let after_colon = &body[2..];
        if !after_colon.is_empty()
            && !after_colon.starts_with('\\')
            && !after_colon.starts_with('/')
        {
            return Err(PlatformError::PathMapping(
                "relative drive path (e.g. 'C:foo') is not allowed; supply an absolute path"
                    .to_owned(),
            ));
        }
        let unified = after_colon.replace('/', r"\");
        let segments = validate_no_traversal_or_nul(&unified, '\\')?;
        let clean_root = mount_root.trim_end_matches('/');
        if clean_root.is_empty() || !clean_root.starts_with('/') {
            return Err(PlatformError::PathMapping(
                "WSL mount_root must be an absolute POSIX prefix such as '/mnt'".to_owned(),
            ));
        }
        if segments.is_empty() {
            return Ok(format!("{clean_root}/{drive_lower}"));
        }
        return Ok(format!("{clean_root}/{drive_lower}/{}", segments.join("/")));
    }

    Err(PlatformError::PathMapping(format!(
        "unsupported Windows path format: '{trimmed}'"
    )))
}

/// Translates an absolute WSL2 POSIX path into its corresponding Windows host path:
/// - Paths under `mount_root/<drive>` (e.g. `/mnt/d/work/repo`) map to `D:\work\repo`.
/// - Native Linux filesystem paths (e.g. `/home/dev/repo`) require `distro_name` and map to
///   `\\wsl.localhost\<distro_name>\home\dev\repo`.
pub fn wsl_path_to_windows(
    wsl_path: &str,
    mount_root: &str,
    distro_name: Option<&str>,
) -> Result<String, PlatformError> {
    let trimmed = wsl_path.trim();
    if !trimmed.starts_with('/') {
        return Err(PlatformError::PathMapping(
            "WSL POSIX path must begin with '/'".to_owned(),
        ));
    }
    if trimmed.contains('\\') {
        return Err(PlatformError::PathMapping(
            "WSL POSIX path must not contain backslashes".to_owned(),
        ));
    }

    let clean_root = mount_root.trim_end_matches('/');
    if clean_root.is_empty() || !clean_root.starts_with('/') {
        return Err(PlatformError::PathMapping(
            "WSL mount_root must be an absolute POSIX prefix such as '/mnt'".to_owned(),
        ));
    }

    let segments = validate_no_traversal_or_nul(trimmed, '/')?;
    let root_segments = validate_no_traversal_or_nul(clean_root, '/')?;

    if segments.len() > root_segments.len()
        && segments[..root_segments.len()] == root_segments[..]
        && segments[root_segments.len()].len() == 1
        && segments[root_segments.len()].as_bytes()[0].is_ascii_alphabetic()
    {
        let drive_upper =
            char::from(segments[root_segments.len()].as_bytes()[0].to_ascii_uppercase());
        let tail = &segments[root_segments.len() + 1..];
        if tail.is_empty() {
            return Ok(format!(r"{drive_upper}:\"));
        }
        return Ok(format!(r"{drive_upper}:\{}", tail.join(r"\")));
    }

    let distro = distro_name
        .filter(|d| !d.trim().is_empty())
        .ok_or_else(|| {
            PlatformError::PathMapping(
                "distro_name is required to map native Linux WSL paths outside DrvFs mount root"
                    .to_owned(),
            )
        })?;
    if segments.is_empty() {
        Ok(format!(r"\\wsl.localhost\{distro}\"))
    } else {
        Ok(format!(r"\\wsl.localhost\{distro}\{}", segments.join(r"\")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_windows_drive_and_wsl_unc_paths() {
        let wsl = windows_path_to_wsl(r"D:\Apps\Mnemosyne\crates\storage", "/mnt", None)
            .expect("win -> wsl");
        assert_eq!(wsl, "/mnt/d/Apps/Mnemosyne/crates/storage");

        let back = wsl_path_to_windows(&wsl, "/mnt", None).expect("wsl -> win");
        assert_eq!(back, r"D:\Apps\Mnemosyne\crates\storage");

        let native_win = wsl_path_to_windows("/home/builder/project_x", "/mnt", Some("archlinux"))
            .expect("native linux -> unc");
        assert_eq!(
            native_win,
            r"\\wsl.localhost\archlinux\home\builder\project_x"
        );

        let native_wsl =
            windows_path_to_wsl(&native_win, "/mnt", Some("archlinux")).expect("unc -> linux");
        assert_eq!(native_wsl, "/home/builder/project_x");

        // Reject traversal and relative paths
        assert!(windows_path_to_wsl(r"D:\Apps\..\secret", "/mnt", None).is_err());
        assert!(windows_path_to_wsl(r"D:relative\path", "/mnt", None).is_err());
        assert!(wsl_path_to_windows("/mnt/d/../../etc/passwd", "/mnt", None).is_err());
    }
}
