//! Windows-only test fixture shared by PAL unit and CLI integration tests.
use std::{fs, path::Path, process::Command};

/// Elevated runners can default to the Administrators group as owner. Model
/// a user-owned application base without changing any pre-existing directory.
pub fn create_user_base(path: &Path) {
    fs::create_dir(path).unwrap();
    let user = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .unwrap();
    assert!(user.status.success());
    // Only the final (ASCII SID) column is needed, regardless of name encoding.
    let row = String::from_utf8_lossy(&user.stdout);
    let sid = row.trim().rsplit_once(',').unwrap().1.trim_matches('"');
    assert!(sid.starts_with("S-1-") && sid[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-'));
    let set = Command::new("icacls")
        .arg(path)
        .arg("/setowner")
        .arg(format!("*{sid}"))
        .arg("/L")
        .output()
        .unwrap();
    assert!(set.status.success(), "cannot set synthetic U owner");
}
