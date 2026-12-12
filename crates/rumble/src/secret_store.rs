//! STEP 7.7: abstraction over "where a secret's raw bytes live", so callers (`identity::store`,
//! `servers`) can be exercised in tests without touching a real OS credential store — same "trait +
//! mock" pattern this codebase already uses for `IdentityStore::at`/`identity::test_support::TestDir`,
//! just one layer further in (the filesystem side still uses real temp directories in tests; only the
//! Keychain side is swapped for an in-memory mock, since no Secret Service/Windows Credential Manager/
//! macOS Keychain is guaranteed to be reachable in this project's devcontainer or CI).
//!
//! Promoted from `identity::secret_store` to this crate-level module in STEP 8, when `servers::
//! FavoritesStore` became a second consumer (saved server passwords) alongside `identity::IdentityStore`
//! (private keys) — both need the exact same trait and backend, just keyed by a different kind of id
//! under the same shared Keychain "service" name (`app_identity::keychain_service_name()`).
//!
//! [`KeyringSecretStore`] wraps the `keyring` crate (v4.x's `v1`-compatibility `Entry` API — see
//! `Cargo.toml`'s own comment on that pin) — one Keychain entry per secret, keyed by a caller-chosen id.

use std::fmt;

/// A secret-store failure, decoupled from `keyring::Error` itself so [`MockSecretStore`] (test-only,
/// no dependency on the real `keyring` crate's error type) can produce one too.
#[derive(Debug)]
pub(crate) struct SecretStoreError(String);

impl fmt::Display for SecretStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SecretStoreError {}

impl From<keyring::Error> for SecretStoreError {
    fn from(e: keyring::Error) -> Self {
        Self(e.to_string())
    }
}

/// One secret per `id` (an identity's private key DER bytes, or a favorite server's password bytes).
/// `&self`, not `&mut self`, throughout: every real backend (Keychain Services, Credential Manager,
/// Secret Service) is an external service reached fresh on each call, not in-process state —
/// `MockSecretStore`'s interior `Mutex` mirrors that same "looks stateless from the outside" shape.
pub(crate) trait SecretStore: Send + Sync {
    fn set_secret(&self, id: &str, secret: &[u8]) -> Result<(), SecretStoreError>;
    fn get_secret(&self, id: &str) -> Result<Vec<u8>, SecretStoreError>;
    fn delete_secret(&self, id: &str) -> Result<(), SecretStoreError>;
}

/// The real backend: one `keyring::Entry` per call, under a single shared `service` name (see this
/// module's doc). `keyring::Entry::new` is cheap (no I/O of its own — the actual platform round-trip
/// happens in `set_secret`/`get_secret`/`delete_credential`), so there's no reason to cache entries.
pub(crate) struct KeyringSecretStore {
    service: String,
}

impl KeyringSecretStore {
    pub(crate) fn new(service: impl Into<String>) -> Self {
        Self { service: service.into() }
    }

    fn entry(&self, id: &str) -> Result<keyring::Entry, SecretStoreError> {
        Ok(keyring::Entry::new(&self.service, id)?)
    }
}

impl SecretStore for KeyringSecretStore {
    fn set_secret(&self, id: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        Ok(self.entry(id)?.set_secret(secret)?)
    }

    fn get_secret(&self, id: &str) -> Result<Vec<u8>, SecretStoreError> {
        Ok(self.entry(id)?.get_secret()?)
    }

    fn delete_secret(&self, id: &str) -> Result<(), SecretStoreError> {
        Ok(self.entry(id)?.delete_credential()?)
    }
}

/// Test-only in-memory backend — see this module's doc for why the real Keychain can't be assumed
/// reachable in tests. A plain `Mutex<HashMap<_>>` (not this codebase's usual channel/single-owner
/// preference for shared mutable state): this is a self-contained test double with no producer/
/// consumer relationship to model, and `SecretStore::set_secret` et al. take `&self` to match the real
/// backend's shape (see this module's doc), so interior mutability is the only option.
#[cfg(test)]
pub(crate) struct MockSecretStore {
    secrets: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
    /// Set by [`Self::poisoned`] — makes every operation fail, simulating a Keychain backend that's
    /// unreachable at runtime.
    fail: bool,
    /// Set by [`Self::failing_for`] — makes every operation fail only for these specific ids, so a test
    /// can simulate one item (out of several in the same `migrate_all` batch) failing to migrate while
    /// its siblings would otherwise succeed, to verify the whole batch stays atomic.
    fail_for: std::collections::HashSet<String>,
    /// Counts every operation (set, get, delete), failed ones included, so a test can prove that a code
    /// path never asked the Keychain anything — see [`Self::counting`].
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl MockSecretStore {
    pub(crate) fn new() -> Self {
        Self {
            secrets: std::sync::Mutex::new(std::collections::HashMap::new()),
            fail: false,
            fail_for: std::collections::HashSet::new(),
            calls: std::sync::Arc::default(),
        }
    }

    pub(crate) fn poisoned() -> Self {
        Self {
            fail: true,
            ..Self::new()
        }
    }

    pub(crate) fn failing_for(ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            fail_for: ids.into_iter().collect(),
            ..Self::new()
        }
    }

    /// A working mock plus a handle on its operation counter, which stays readable after the mock
    /// itself has been boxed into an owner (e.g. `identity::IdentityStore`).
    pub(crate) fn counting() -> (Self, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let mock = Self::new();
        let calls = std::sync::Arc::clone(&mock.calls);
        (mock, calls)
    }

    fn count_call(&self) {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
impl SecretStore for MockSecretStore {
    fn set_secret(&self, id: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        self.count_call();
        if self.fail || self.fail_for.contains(id) {
            return Err(SecretStoreError("simulated Keychain failure".to_string()));
        }
        self.secrets.lock().unwrap().insert(id.to_string(), secret.to_vec());
        Ok(())
    }

    fn get_secret(&self, id: &str) -> Result<Vec<u8>, SecretStoreError> {
        self.count_call();
        if self.fail || self.fail_for.contains(id) {
            return Err(SecretStoreError("simulated Keychain failure".to_string()));
        }
        self.secrets.lock().unwrap().get(id).cloned().ok_or_else(|| SecretStoreError(format!("no secret for '{id}'")))
    }

    fn delete_secret(&self, id: &str) -> Result<(), SecretStoreError> {
        self.count_call();
        if self.fail {
            return Err(SecretStoreError("simulated Keychain failure".to_string()));
        }
        self.secrets.lock().unwrap().remove(id);
        Ok(())
    }
}
