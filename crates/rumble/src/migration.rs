//! STEP 8: the atomic "stage everything, then commit only if every single one staged cleanly" shape
//! that `identity::IdentityStore::migrate_all` (STEP 7.7) proved out first, generalized once
//! `servers::FavoritesStore` needed the exact same all-or-nothing invariant for a second, differently-
//! shaped kind of migration (favorite passwords move between plaintext and the Keychain, not files on
//! disk). This module owns only the shared invariant — stage every candidate, roll back all of them if
//! even one fails, otherwise commit all of them — never the actual stage/commit/rollback mechanics,
//! which differ per storage medium and stay with each caller.

/// The result of a whole [`run`] pass: either `migrated` holds every candidate that needed to move (and
/// `failures` is empty), or nothing changed at all and `failures` explains why. There is no partial-
/// success shape — see [`run`]'s own doc.
pub(crate) struct MigrationOutcome<T, E> {
    pub migrated: Vec<T>,
    pub failures: Vec<E>,
}

impl<T, E> MigrationOutcome<T, E> {
    pub fn all_succeeded(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Runs a two-phase atomic migration over `candidates`. First, every candidate is staged via `stage` —
/// a staging failure for one doesn't stop the rest from being staged too, so every problem is discovered
/// in one pass. Then: if every candidate staged cleanly, `commit` runs for each staged item (producing
/// this migration's reported `migrated` value) and the whole batch is done; if *any* staging failed,
/// every already-staged item is undone via `rollback` instead, and nothing commits — the caller's own
/// "did this migration happen at all" flag (e.g. `IdentityStore::use_keychain`/`FavoritesStore::
/// use_keychain`) must likewise only flip once [`MigrationOutcome::all_succeeded`] is true.
pub(crate) fn run<C, S, T, E>(
    candidates: impl IntoIterator<Item = C>,
    stage: impl Fn(&C) -> Result<S, E>,
    commit: impl Fn(&S) -> T,
    rollback: impl Fn(&S),
) -> MigrationOutcome<T, E> {
    let mut staged = Vec::new();
    let mut failures = Vec::new();

    for candidate in candidates {
        match stage(&candidate) {
            Ok(s) => staged.push(s),
            Err(e) => failures.push(e),
        }
    }

    if !failures.is_empty() {
        for s in &staged {
            rollback(s);
        }
        return MigrationOutcome { migrated: Vec::new(), failures };
    }

    let migrated = staged.iter().map(&commit).collect();
    MigrationOutcome { migrated, failures: Vec::new() }
}
