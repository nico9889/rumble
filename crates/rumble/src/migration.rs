//! Moving a batch of secrets from one place to another without a moment in which the only copy of one could be lost:
//! the identities (`identity::IdentityStore`, key files and Keychain entries) and the secrets of the saved servers
//! (`servers::FavoritesStore`, `settings.toml` and Keychain entries). This module owns the order of the steps, and each store
//! the steps themselves:
//! 1. [`stage`] writes and verifies the new copies;
//! 2. the caller saves in the settings where the secrets are now;
//! 3. [`conclude`] deletes the old copies, or the new ones if the settings were not saved.
//!
//! If the program ends at any point, each secret still has the copy that the last saved settings point to.

use crate::state::NotSaved;

/// The result of a whole migration: either everything that needed to move did, or nothing changed at all and `failures`
/// explains why. There is no partial success.
#[derive(Debug)]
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

/// Items with a verified new copy, while their old one is still there. [`conclude`] ends the migration.
#[must_use]
pub(crate) struct Staged<S>(Vec<S>);

impl<S> Staged<S> {
    pub fn items(&self) -> &[S] {
        &self.0
    }
}

/// Writes the new copy of every candidate, also after a failure, so that every problem is found in one pass. If one fails the
/// new copies are deleted again.
///
/// `stage_one` writes and verifies the new copy, leaves the old one alone, and cleans up after itself if it fails.
pub(crate) fn stage<C, S, E>(
    candidates: impl IntoIterator<Item = C>,
    stage_one: impl Fn(&C) -> Result<S, E>,
    delete_new: impl Fn(&S),
) -> Result<Staged<S>, MigrationOutcome<E>> {
    let mut staged = Vec::new();
    let mut failures = Vec::new();
    for candidate in candidates {
        match stage_one(&candidate) {
            Ok(s) => staged.push(s),
            Err(e) => failures.push(e),
        }
    }
    if failures.is_empty() {
        return Ok(Staged(staged));
    }
    staged.iter().for_each(delete_new);
    Err(MigrationOutcome { failures, leftovers: Vec::new() })
}

/// `recorded` says whether the settings with the new places are on disk. If it is not clear, both copies stay.
pub(crate) fn conclude<S, E>(
    staged: Staged<S>,
    recorded: Result<(), NotSaved>,
    as_failure: impl FnOnce(std::io::Error) -> E,
    delete_old: impl Fn(&S) -> Result<(), E>,
    delete_new: impl Fn(&S),
) -> MigrationOutcome<E> {
    let error = match recorded {
        Ok(()) => return MigrationOutcome { failures: Vec::new(), leftovers: staged.0.iter().filter_map(|s| delete_old(s).err()).collect() },
        Err(NotSaved::TakenBack(e)) => {
            staged.0.iter().for_each(delete_new);
            e
        }
        Err(NotSaved::Unclear(e)) => e,
    };
    MigrationOutcome { failures: vec![as_failure(error)], leftovers: Vec::new() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Error;

    /// Which copies are deleted when the settings are `recorded` or not.
    fn deleted(recorded: Result<(), NotSaved>) -> (Vec<&'static str>, bool) {
        let deleted = RefCell::new(Vec::new());
        let staged = stage([()], |_| Ok::<_, Error>(()), |_| ()).unwrap();
        let outcome = conclude(staged, recorded, |e| e, |_| {
            deleted.borrow_mut().push("old");
            Ok(())
        }, |_| deleted.borrow_mut().push("new"));
        (deleted.into_inner(), outcome.all_succeeded())
    }

    #[test]
    fn only_a_copy_that_the_saved_settings_do_not_need_is_deleted() {
        assert_eq!(deleted(Ok(())), (vec!["old"], true));
        assert_eq!(deleted(Err(NotSaved::TakenBack(Error::other("full")))), (vec!["new"], false));
        assert_eq!(deleted(Err(NotSaved::Unclear(Error::other("full")))), (vec![], false));
    }
}
