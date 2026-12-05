//! Private, atomic writes for every per-user file that can hold a secret (review AR-06/H4): identity
//! private keys (`.p12`), saved server passwords (`settings.toml`), and the TLS pin store.
//!
//! - **Permissions (Unix):** directories this module creates get mode 0700, files get 0600. The mode is
//!   set when the file is created, so there is no window in which the content is readable by others.
//!   A rewrite replaces the file, so an older file with 0644 becomes 0600 the next time it is saved.
//!   On Windows the per-user profile ACL applies (no explicit ACL is set here).
//! - **Atomicity:** the content goes to a temporary file in the same directory, is flushed with `fsync`,
//!   then renamed over the target, so a crash or a full disk leaves either the old or the new file,
//!   never a truncated one.
//!
//! Pre-existing directories are never chmod-ed here (a test path's parent can be `/tmp`); callers that
//! own a directory tighten it explicitly with [`restrict_dir`].

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Mode of every file written by [`write_private`] (Unix only).
#[cfg(unix)]
pub const PRIVATE_FILE_MODE: u32 = 0o600;
/// Mode of every directory created by [`create_private_dir_all`] or tightened by [`restrict_dir`].
#[cfg(unix)]
pub const PRIVATE_DIR_MODE: u32 = 0o700;

/// Creates `dir` and any missing parents; every directory created here gets mode 0700 on Unix.
/// Directories that already exist keep their mode.
pub fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() || dir.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(PRIVATE_DIR_MODE);
    }
    builder.create(dir)
}

/// Sets an existing directory owned by rumble to 0700 on Unix (a no-op elsewhere). Used for the
/// app's own data and config directories, which older versions created with the umask default.
pub fn restrict_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir)?.permissions().mode() & 0o777;
        if mode != PRIVATE_DIR_MODE {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))?;
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Sets an existing file to 0600 on Unix (a no-op elsewhere), for files written by an older version
/// that are not rewritten (identity files are written once).
pub fn restrict_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Writes `contents` to `path` atomically, readable only by the current user (see the module doc).
/// Missing parent directories are created with 0700.
pub fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    create_private_dir_all(&dir)?;

    let tmp = temp_path_for(path);
    let result = write_and_sync(&tmp, contents).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return result;
    }
    sync_dir(&dir);
    Ok(())
}

/// Moves an unreadable file aside to `<name>.bck`, or `<name>.bck.1`, `.bck.2`, ... if earlier backups
/// exist, so no earlier backup is ever overwritten. Returns the backup's path.
pub fn back_up_unreadable(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_os_string();
    let mut candidate = {
        let mut n = name.clone();
        n.push(".bck");
        path.with_file_name(n)
    };
    let mut index = 1u32;
    while candidate.exists() {
        let mut n = name.clone();
        n.push(format!(".bck.{index}"));
        candidate = path.with_file_name(n);
        index += 1;
    }
    std::fs::rename(path, &candidate)?;
    Ok(candidate)
}

/// `.<name>.tmp-<pid>-<nanos>` next to `path`: hidden, unique per process and call, and in the same
/// directory so the final `rename` stays on one filesystem (an atomic replace).
fn temp_path_for(path: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".tmp-{}-{nanos}", std::process::id()));
    path.with_file_name(name)
}

fn write_and_sync(tmp: &Path, contents: &[u8]) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_FILE_MODE);
    }
    let mut file = options.open(tmp)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// Flushes the directory entry of the rename (Unix). Best-effort: the data itself is already synced,
/// and some filesystems refuse `fsync` on a directory.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("rumble-secure-fs-test-{nanos}-{:?}", std::thread::current().id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn write_private_creates_the_file_with_the_given_contents_and_no_leftovers() {
        let dir = TestDir::new();
        let path = dir.0.join("secret.toml");
        write_private(&path, b"first").unwrap();
        write_private(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let entries: Vec<_> = std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("secret.toml")], "no temporary file may be left behind");
    }

    #[cfg(unix)]
    #[test]
    fn write_private_creates_0600_files_in_0700_directories() {
        let dir = TestDir::new();
        let nested = dir.0.join("a").join("b");
        let path = nested.join("key.p12");
        write_private(&path, b"key").unwrap();
        assert_eq!(mode_of(&path), 0o600);
        assert_eq!(mode_of(&nested), 0o700);
        assert_eq!(mode_of(&dir.0.join("a")), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn rewriting_a_world_readable_file_tightens_it_to_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(mode_of(&path), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn existing_parent_directories_are_not_chmodded_but_restrict_dir_does() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new();
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_private(&dir.0.join("f"), b"x").unwrap();
        assert_eq!(mode_of(&dir.0), 0o755, "a directory this module did not create keeps its mode");
        restrict_dir(&dir.0).unwrap();
        assert_eq!(mode_of(&dir.0), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn restrict_file_removes_group_and_other_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new();
        let path = dir.0.join("old.p12");
        std::fs::write(&path, b"key").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664)).unwrap();
        restrict_file(&path).unwrap();
        assert_eq!(mode_of(&path), 0o600);
    }

    #[test]
    fn back_up_unreadable_never_overwrites_an_earlier_backup() {
        let dir = TestDir::new();
        let path = dir.0.join("trusted_certs.toml");
        std::fs::write(&path, b"first corruption").unwrap();
        let first = back_up_unreadable(&path).unwrap();
        std::fs::write(&path, b"second corruption").unwrap();
        let second = back_up_unreadable(&path).unwrap();
        assert_ne!(first, second);
        assert!(!path.exists());
        assert_eq!(std::fs::read(&first).unwrap(), b"first corruption");
        assert_eq!(std::fs::read(&second).unwrap(), b"second corruption");
    }
}
