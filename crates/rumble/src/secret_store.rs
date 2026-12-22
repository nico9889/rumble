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

use zeroize::Zeroizing;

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
    fn get_secret(&self, id: &str) -> Result<Zeroizing<Vec<u8>>, SecretStoreError>;
    /// Succeeds also if there is no such secret.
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

    fn get_secret(&self, id: &str) -> Result<Zeroizing<Vec<u8>>, SecretStoreError> {
        Ok(Zeroizing::new(self.entry(id)?.get_secret()?))
    }

    fn delete_secret(&self, id: &str) -> Result<(), SecretStoreError> {
        match self.entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// The operations of a [`SecretStore`], to say which ones of a [`MockSecretStore`] fail.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Operation {
    Set,
    Get,
    Delete,
}

#[cfg(test)]
impl Operation {
    pub(crate) const ALL: [Self; 3] = [Self::Set, Self::Get, Self::Delete];
}

/// Test-only in-memory backend — see this module's doc for why the real Keychain can't be assumed
/// reachable in tests. A clone is a handle on the same store: a test keeps one after giving the other to
/// an owner (e.g. `identity::IdentityStore`), to look at the secrets and to make operations fail. Hence the
/// `Mutex`, and not this codebase's usual channel/single-owner preference for shared mutable state.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct MockSecretStore(std::sync::Arc<std::sync::Mutex<MockState>>);

#[cfg(test)]
#[derive(Default)]
struct MockState {
    secrets: std::collections::HashMap<String, Vec<u8>>,
    /// The operations that fail for every id.
    failing: std::collections::HashSet<Operation>,
    /// The ids for which writing and reading fail.
    failing_ids: std::collections::HashSet<String>,
    /// How many operations were asked for, failed ones included.
    calls: usize,
}

#[cfg(test)]
impl MockSecretStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// One where everything fails, like a Keychain that cannot be reached.
    pub(crate) fn poisoned() -> Self {
        let mock = Self::new();
        mock.fail(Operation::ALL);
        mock
    }

    /// One where writing and reading fail for `ids` only, so that one item of a batch fails and the others do not.
    pub(crate) fn failing_for(ids: impl IntoIterator<Item = String>) -> Self {
        let mock = Self::new();
        mock.state().failing_ids = ids.into_iter().collect();
        mock
    }

    /// From now on exactly `operations` fail.
    pub(crate) fn fail(&self, operations: impl IntoIterator<Item = Operation>) {
        self.state().failing = operations.into_iter().collect();
    }

    pub(crate) fn calls(&self) -> usize {
        self.state().calls
    }

    /// The secret, whatever fails now.
    pub(crate) fn peek(&self, id: &str) -> Option<Vec<u8>> {
        self.state().secrets.get(id).cloned()
    }

    pub(crate) fn len(&self) -> usize {
        self.state().secrets.len()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.0.lock().unwrap()
    }

    fn begin(&self, operation: Operation, id: &str) -> Result<std::sync::MutexGuard<'_, MockState>, SecretStoreError> {
        let mut state = self.state();
        state.calls += 1;
        let id_fails = operation != Operation::Delete && state.failing_ids.contains(id);
        if id_fails || state.failing.contains(&operation) {
            return Err(SecretStoreError("simulated Keychain failure".to_string()));
        }
        Ok(state)
    }
}

#[cfg(test)]
impl SecretStore for MockSecretStore {
    fn set_secret(&self, id: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        self.begin(Operation::Set, id)?.secrets.insert(id.to_string(), secret.to_vec());
        Ok(())
    }

    fn get_secret(&self, id: &str) -> Result<Zeroizing<Vec<u8>>, SecretStoreError> {
        let secret = self.begin(Operation::Get, id)?.secrets.get(id).cloned();
        secret.map(Zeroizing::new).ok_or_else(|| SecretStoreError(format!("no secret for '{id}'")))
    }

    fn delete_secret(&self, id: &str) -> Result<(), SecretStoreError> {
        self.begin(Operation::Delete, id)?.secrets.remove(id);
        Ok(())
    }
}
