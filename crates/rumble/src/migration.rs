//! Moving a batch of secrets from one place to another without a moment in which the only copy of one could be lost:
//! `identity::IdentityStore::migrate_all` (key files and Keychain entries) and `servers::FavoritesStore::migrate_all`
//! (`settings.toml` and Keychain entries). This module owns the order of the steps, and each store the steps themselves.

/// The result of a whole [`run`] pass: either everything that needed to move did, or nothing changed at all and `failures`
/// explains why. There is no partial success.
pub(crate) struct MigrationOutcome<E> {
    pub failures: Vec<E>,
    /// The old copies that could not be deleted after a successful migration.
    pub leftovers: Vec<E>,
}

impl<E> MigrationOutcome<E> {
    pub fn all_succeeded(&self) -> bool {
        self.failures.is_empty()
    }
}

/// The steps of a migration, each for one item, in the order in which [`run`] does them.
pub(crate) struct Steps<Stage, Describe, DeleteOld, DeleteNew> {
    /// Writes and verifies the new copy, and leaves the old one alone. Cleans up after itself if it fails.
    pub stage: Stage,
    /// What a staged item becomes.
    pub describe: Describe,
    /// Deletes the old copy.
    pub delete_old: DeleteOld,
    /// Deletes the new copy, to take the migration back.
    pub delete_new: DeleteNew,
}

/// Migrates `candidates`:
/// 1. every candidate is staged, also after a failure, so that every problem is found in one pass;
/// 2. `record` saves where the secrets are now. It must return only once that is on disk;
/// 3. the old copies are deleted.
///
/// If a step before the third fails, the new copies are deleted instead, and the old ones are as they were. If the
/// program ends at any point, each secret still has the copy that the last saved record points to.
pub(crate) fn run<C, S, T, E>(
    candidates: impl IntoIterator<Item = C>,
    steps: Steps<impl Fn(&C) -> Result<S, E>, impl Fn(&S) -> T, impl Fn(&S) -> Result<(), E>, impl Fn(&S)>,
    record: impl FnOnce(&[T]) -> Result<(), E>,
) -> MigrationOutcome<E> {
    let mut staged = Vec::new();
    let mut failures = Vec::new();
    for candidate in candidates {
        match (steps.stage)(&candidate) {
            Ok(s) => staged.push(s),
            Err(e) => failures.push(e),
        }
    }

    if failures.is_empty() {
        let migrated: Vec<T> = staged.iter().map(steps.describe).collect();
        failures.extend(record(&migrated).err());
    }
    if !failures.is_empty() {
        staged.iter().for_each(steps.delete_new);
        return MigrationOutcome { failures, leftovers: Vec::new() };
    }

    let leftovers = staged.iter().filter_map(|s| (steps.delete_old)(s).err()).collect();
    MigrationOutcome { failures, leftovers }
}
