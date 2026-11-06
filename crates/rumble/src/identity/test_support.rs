//! Shared `#[cfg(test)]` helpers for the `identity` submodules (gated by `mod.rs`'s `#[cfg(test)]` on
//! the `mod test_support;` declaration, not repeated here).

use std::path::{Path, PathBuf};

/// A unique temp directory, removed on drop — used by `store`'s and `mumble_compat`'s tests so real
/// filesystem state from one test run can never bleed into another. `prefix` only affects the
/// directory name (useful for telling stray directories apart if cleanup ever fails), not behavior.
pub(crate) struct TestDir(PathBuf);

impl TestDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("rumble-{prefix}-test-{nanos}"));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
