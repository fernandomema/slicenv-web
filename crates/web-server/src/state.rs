//! Per-user settings sync (`GET/PUT /api/state`): one opaque blob plus a version (ms since the epoch,
//! set by the client) in `<data-dir>/state/<user>.bin`. The newest version wins.
use std::{
    io::Write as _,
    path::{Path, PathBuf},
};

/// Hard cap for one user's blob (the client only sends settings, see docs/WEB-PORT.md).
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// `X-CRM-User` -> file name stem: only `[A-Za-z0-9_-]{1,64}`; anything else (empty, `..`, `/`) is refused.
pub fn sanitize(user: &str) -> Option<String> {
    let ok = (1..=64).contains(&user.len()) && user.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    ok.then(|| user.to_owned())
}

fn file(dir: &Path, user: &str) -> Option<PathBuf> {
    Some(dir.join("state").join(format!("{}.bin", sanitize(user)?)))
}

/// `(version, bytes)`, or `None` when the user has nothing saved.
pub fn read(dir: &Path, user: &str) -> Option<(u64, Vec<u8>)> {
    let raw = std::fs::read(file(dir, user)?).ok()?;
    let version = u64::from_le_bytes(raw.get(..8)?.try_into().ok()?);
    Some((version, raw[8..].to_vec()))
}

/// Err(current version) when the stored one is newer; Err(0) for a bad user name or an I/O failure.
pub fn write(dir: &Path, user: &str, version: u64, bytes: &[u8]) -> Result<(), u64> {
    let path = file(dir, user).ok_or(0u64)?;
    if let Some((current, _)) = read(dir, user)
        && current > version
    {
        return Err(current);
    }
    let tmp = path.with_extension("tmp");
    std::fs::create_dir_all(path.parent().ok_or(0u64)?).map_err(|_| 0u64)?;
    let mut f = std::fs::File::create(&tmp).map_err(|_| 0u64)?;
    f.write_all(&version.to_le_bytes()).and_then(|_| f.write_all(bytes)).and_then(|_| f.sync_all()).map_err(|_| 0u64)?;
    std::fs::rename(&tmp, &path).map_err(|_| 0u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_names_cannot_escape() {
        for bad in ["", "..", "../x", "a/b", "a\\b", "a.b", "a b", "%2e%2e", &"x".repeat(65)] {
            assert_eq!(sanitize(bad), None, "{bad}");
        }
        assert_eq!(sanitize("user_A-1").as_deref(), Some("user_A-1"));
    }

    #[test]
    fn users_are_separate_and_newest_wins() {
        let dir = std::env::temp_dir().join(format!("slicenv-state-{}", std::process::id()));
        write(&dir, "a", 10, b"one").unwrap();
        assert_eq!(read(&dir, "a"), Some((10, b"one".to_vec())));
        assert_eq!(read(&dir, "b"), None);
        assert_eq!(write(&dir, "a", 5, b"old"), Err(10));
        write(&dir, "a", 11, b"two").unwrap();
        assert_eq!(read(&dir, "a").unwrap().1, b"two");
        assert_eq!(write(&dir, "../x", 1, b"x"), Err(0));
        assert!(!dir.join("x.bin").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
