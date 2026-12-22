//! Everything that asks the system's Keychain, away from the interface thread. The system may show a question of its own and
//! wait for the user for minutes, during which the windows and the voice controls must go on.
//!
//! What belongs together takes a [`Turn`]: reading the present settings, asking the Keychain, saving the settings, deleting an
//! old copy. Turns run one at a time, in the order in which they were asked. So between the steps of one nothing else changes
//! the saved servers, where their secrets are, or the files of the identities: every change of these takes a turn, or happens
//! at once while no turn is taken ([`is_idle`]) if it needs no Keychain. All other settings can change meanwhile, so a
//! turn applies what it does to the settings as they are then.
//!
//! The steps are tasks of the interface thread, and only what blocks runs in a thread of its own ([`Turn::call`]). A thread of
//! gpui's background executor would not do: there are few, and one that waits for the user would keep other work back. When
//! the program closes nobody waits for that thread. The order of the steps (`crate::migration`, `servers::StagedChange`) is
//! such that every secret then still has the copy that the saved settings refer to.

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, AsyncApp, Global};

use crate::identity::{IdentityError, IdentityStore};
use crate::secret_store::{KeyringSecretStore, SecretStore};
use crate::servers::FavoritesStore;
use crate::state::{NotSaved, Settings, SettingsStore};

type Work = Box<dyn FnOnce(Rc<Turn>, AsyncApp) -> Pin<Box<dyn Future<Output = ()>>>>;

struct Keychain {
    secrets: Arc<dyn SecretStore>,
    turns: async_channel::Sender<Work>,
    /// The turns asked for and not over.
    taken: Rc<Cell<usize>>,
    #[cfg(test)]
    identities: Option<std::path::PathBuf>,
}

impl Global for Keychain {}

/// The Keychain, from the first time it is needed.
fn keychain(cx: &mut App) -> &Keychain {
    if !cx.has_global::<Keychain>() {
        #[cfg(not(test))]
        let secrets = system_keychain();
        #[cfg(test)]
        let secrets = Arc::new(crate::secret_store::MockSecretStore::poisoned());
        let keychain = start(secrets, Turn::default(), cx);
        cx.set_global(keychain);
    }
    cx.global::<Keychain>()
}

#[cfg_attr(test, expect(dead_code, reason = "tests never ask the real Keychain"))]
fn system_keychain() -> Arc<dyn SecretStore> {
    Arc::new(KeyringSecretStore::new(crate::app_identity::keychain_service_name()))
}

#[cfg_attr(test, expect(dead_code, reason = "tests never use the folder of the user"))]
fn identities_of_the_user(keychain: &Keychain) -> Result<IdentityStore, IdentityError> {
    IdentityStore::open(keychain.secrets.clone())
}

fn start(secrets: Arc<dyn SecretStore>, turn: Turn, cx: &mut App) -> Keychain {
    let (turns, asked) = async_channel::unbounded::<Work>();
    let taken = Rc::new(Cell::new(0));
    let (turn, count) = (Rc::new(turn), taken.clone());
    cx.spawn(async move |cx| {
        while let Ok(work) = asked.recv().await {
            work(turn.clone(), cx.clone()).await;
            count.set(count.get() - 1);
        }
    })
    .detach();
    Keychain {
        secrets,
        turns,
        taken,
        #[cfg(test)]
        identities: None,
    }
}

/// Runs `work` when all the turns asked for before are over. Nothing ends a turn early, also not the window it was asked in.
pub(crate) fn take_turn(cx: &mut App, work: impl AsyncFnOnce(&Turn, &mut AsyncApp) + 'static) {
    let keychain = keychain(cx);
    keychain.taken.set(keychain.taken.get() + 1);
    let work: Work = Box::new(move |turn, mut cx| Box::pin(async move { work(&turn, &mut cx).await }));
    // The channel has no limit, and its other end lasts as long as the program.
    let _ = keychain.turns.try_send(work);
}

/// Whether no turn is taken, so that what needs no Keychain can be done at once.
pub(crate) fn is_idle(cx: &App) -> bool {
    cx.try_global::<Keychain>().is_none_or(|keychain| keychain.taken.get() == 0)
}

/// The store of the saved servers' secrets, in the mode that the settings ask for now.
pub(crate) fn favorites_store(cx: &mut App) -> Arc<FavoritesStore> {
    let use_keychain = cx.global::<SettingsStore>().settings().use_keychain_for_servers;
    Arc::new(FavoritesStore::new(keychain(cx).secrets.clone(), use_keychain))
}

/// The store of the identities, in the mode that the settings ask for now.
pub(crate) fn identity_store(cx: &mut App) -> Result<Arc<IdentityStore>, IdentityError> {
    let use_keychain = cx.global::<SettingsStore>().settings().use_keychain_for_identities;
    let keychain = keychain(cx);
    #[cfg(not(test))]
    let store = identities_of_the_user(keychain)?;
    #[cfg(test)]
    let store = IdentityStore::at_with_secrets(keychain.identities.clone().ok_or(IdentityError::NoHomeDirectory)?, keychain.secrets.clone());
    store.set_use_keychain(use_keychain);
    Ok(Arc::new(store))
}

/// The right to ask the Keychain, which one piece of work has at a time.
#[derive(Default)]
pub(crate) struct Turn {
    #[cfg(test)]
    held: Option<HeldCalls>,
}

impl Turn {
    /// Runs `call`, which may block for as long as it wants, away from the interface thread.
    pub async fn call<R: Send + 'static>(&self, call: impl FnOnce() -> R + Send + 'static) -> R {
        let (answer, answered) = async_channel::bounded(1);
        let call = move || {
            let _ = answer.try_send(call());
        };
        #[cfg(test)]
        if let Some(held) = &self.held {
            held.0.borrow_mut().push_back(Box::new(call));
            return match answered.recv().await {
                Ok(answer) => answer,
                Err(_) => std::future::pending().await,
            };
        }
        let thread = std::thread::Builder::new().name("keychain".into()).spawn(call).expect("the system can start a thread");
        match answered.recv().await {
            Ok(answer) => answer,
            // It panicked.
            Err(_) => match thread.join() {
                Err(panic) => std::panic::resume_unwind(panic),
                Ok(()) => unreachable!("the thread answers before it ends"),
            },
        }
    }

    /// Changes the settings as they are now, and returns once they are on disk. If they cannot be saved, `take_back` undoes
    /// the change, in the settings as they are by then.
    pub async fn change_and_save(
        &self,
        cx: &mut AsyncApp,
        change: impl FnOnce(&mut Settings),
        take_back: impl FnOnce(&mut Settings),
    ) -> Result<(), NotSaved> {
        let save = cx.update(|cx| cx.global_mut::<SettingsStore>().change(change));
        let changed = save.revision();
        let Err(error) = self.call(move || save.write()).await else { return Ok(()) };
        let Some(save) = cx.update(|cx| cx.global_mut::<SettingsStore>().take_back(changed, take_back)) else { return Ok(()) };
        match self.call(move || save.write_without(changed)).await {
            Ok(()) => Err(NotSaved::TakenBack(error)),
            Err(_) => Err(NotSaved::Unclear(error)),
        }
    }
}

/// The calls that wait for the test to let them run, as those to a Keychain that waits for the user.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct HeldCalls(Rc<std::cell::RefCell<std::collections::VecDeque<HeldCall>>>);

#[cfg(test)]
type HeldCall = Box<dyn FnOnce()>;

#[cfg(test)]
impl HeldCalls {
    /// Installs `secrets` as the Keychain, and `identities` as the folder of the identities.
    pub fn install(secrets: &crate::secret_store::MockSecretStore, identities: &std::path::Path, cx: &mut App) -> Self {
        let held = Self::default();
        let keychain = start(Arc::new(secrets.clone()), Turn { held: Some(held.clone()) }, cx);
        cx.set_global(Keychain { identities: Some(identities.to_path_buf()), ..keychain });
        held
    }

    pub fn waiting(&self) -> usize {
        self.0.borrow().len()
    }

    /// Lets the call that waits run, and then everything that follows until the next one.
    pub fn answer_next(&self, cx: &gpui::TestAppContext) {
        let call = self.0.borrow_mut().pop_front().expect("a call is waiting");
        call();
        cx.run_until_parked();
    }

    pub fn answer_all(&self, cx: &gpui::TestAppContext) {
        cx.run_until_parked();
        while self.waiting() > 0 {
            self.answer_next(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    /// With the thread that the program uses, and not the calls held by the test.
    #[gpui::test]
    async fn a_call_that_blocks_holds_back_only_the_next_turns(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (answer, question) = std::sync::mpsc::channel::<u32>();
        let (log, done) = async_channel::unbounded();
        cx.update(|cx| {
            let first = log.clone();
            take_turn(cx, async move |turn, _| {
                let answered = turn.call(move || question.recv().unwrap()).await;
                first.try_send(answered).unwrap();
            });
            take_turn(cx, async move |turn, _| log.try_send(turn.call(|| 2).await).unwrap());
        });
        cx.run_until_parked();
        assert!(!cx.update(|cx| is_idle(cx)) && done.is_empty(), "the interface went on without an answer");

        answer.send(1).unwrap();
        assert_eq!((done.recv().await, done.recv().await), (Ok(1), Ok(2)));
        cx.run_until_parked();
        assert!(cx.update(|cx| is_idle(cx)));
    }
}
