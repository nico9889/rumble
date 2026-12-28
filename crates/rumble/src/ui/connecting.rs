//! Starting a connection from what the user entered or saved, and what follows from the server's answer: asking again
//! for what it refused, and saving a correction once it is accepted (STEP 9.21, `planning/WP-R08-connecting.md`).

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{div, prelude::*, AnyWindowHandle, App, AsyncApp, Context, Entity, SharedString, Subscription, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::{DialogFooter, DialogId};
use gpui_component::input::{Input, InputState};
use gpui_component::{v_flex, ActiveTheme, Disableable, Selectable, Sizable, WindowExt};
use mumble_client::handshake::RejectKind;
use zeroize::Zeroizing;

use crate::identity::{self, ClientCertificate, IdentityError, IdentityStore, StoredIdentity};
use crate::keychain::{self, Turn};
use crate::net::{ConnectParams, NetworkBridge};
use crate::servers::{AccessTokens, Favorite, FavoritesStore, NewFavorite, PasswordChange, SavedSecret, StagedChange};
use crate::state::{NotSaved, Settings, SettingsStore};
use crate::ui::{background, colors};
use crate::ui::connection_status::{self, ConnectTarget, Phase, Preparation};

/// What an attempt to connect is for.
pub(crate) enum Destination {
    /// The saved server with this id.
    Saved(String),
    /// This server, with this password.
    Entered(ConnectTarget, Option<Zeroizing<String>>),
}

/// Where the secrets of an attempt are, as the settings say now.
#[derive(Clone, PartialEq)]
struct Sources {
    server_name: String,
    /// The favorite with the password and the tokens, if they were not entered.
    favorite: Option<Favorite>,
    identity: Option<PathBuf>,
}

/// The secrets of an attempt.
struct Secrets {
    password: Option<Zeroizing<String>>,
    /// `None` if they were not entered and cannot be read.
    tokens: Option<AccessTokens>,
    identity: Option<ClientCertificate>,
}

impl Destination {
    /// The server, which for a saved one is as it is saved now.
    fn target(&self, cx: &App) -> Result<ConnectTarget, String> {
        match self {
            Self::Saved(id) => saved_server(Some(id), cx).map(|favorite| ConnectTarget::new(favorite.clone().with_password(None))).ok_or_else(removed),
            Self::Entered(target, _) => Ok(target.clone()),
        }
    }

    fn sources(&self, cx: &App) -> Result<Sources, String> {
        let server = self.target(cx)?.server;
        // Without an identity of its own a server gets the globally active one, never a silent anonymous connection.
        let identity = server.effective_identity_path(cx.global::<SettingsStore>().settings().active_identity_path.as_deref());
        let favorite = match self {
            Self::Saved(id) => saved_server(Some(id), cx).cloned(),
            Self::Entered(..) => None,
        };
        Ok(Sources { server_name: server.name.clone(), favorite, identity: identity.as_deref().map(identity::current_path) })
    }

    /// Starts the connection, now that its secrets are known.
    fn start(self, secrets: Secrets, net: &NetworkBridge, cx: &mut App) -> Result<(), String> {
        let mut target = self.target(cx)?;
        let password = match self {
            Self::Saved(_) => {
                target.unread_tokens = secrets.tokens.is_none();
                target.tokens = secrets.tokens.unwrap_or_default();
                secrets.password
            }
            Self::Entered(_, password) => password,
        };
        let server = &target.server;
        net.connect(ConnectParams {
            host: server.host.clone(),
            port: server.port,
            username: server.username.clone(),
            password: password.filter(|password| !password.is_empty()),
            identity: secrets.identity,
            // WP-R02 part 2: a server remembered as having no working UDP starts its voice on the TCP tunnel.
            udp_known_broken: cx.global::<SettingsStore>().udp_known_broken(&server.host, server.port),
            tokens: target.tokens.clone(),
        });
        connection_status::begin_connecting(target, cx);
        Ok(())
    }
}

impl Sources {
    fn ask_keychain(&self) -> bool {
        self.favorite.as_ref().is_some_and(Favorite::has_keychain_secret) || self.identity.as_deref().is_some_and(identity::is_keychain_backed)
    }

    /// Reads the secrets, which may wait for the Keychain.
    fn read(&self, favorites: &FavoritesStore, identities: Result<&IdentityStore, &IdentityError>) -> Result<Secrets, String> {
        let (password, tokens) = match &self.favorite {
            Some(favorite) => {
                let password = favorites.resolve_password(favorite).map_err(|e| format!("Unable to read the saved password: {e}"))?;
                // Without its tokens the server only keeps some channels closed, and the dialog to replace them needs a connection.
                let tokens = favorites.resolve_tokens(favorite).inspect_err(|e| tracing::warn!("connecting without the saved access tokens, which cannot be read: {e}"));
                (password, tokens.ok())
            }
            None => (None, None),
        };
        let failed = |e: &IdentityError| format!("Unable to load the identity to use for '{}': {e}", self.server_name);
        let identity = match &self.identity {
            Some(path) => Some(identities.map_err(failed)?.load(path).map_err(|e| failed(&e))?.client_certificate()),
            None => None,
        };
        Ok(Secrets { password, tokens, identity })
    }
}

/// Connects to `destination`. `done` receives why the connection could not be started, if it could not: at once, or after
/// waiting for the Keychain. In the second case the status says "Connecting" meanwhile and the attempt is returned; `done`
/// is not called if it ends before, because the user cancelled it or turned to another server.
pub(crate) fn connect(destination: Destination, net: &Rc<NetworkBridge>, cx: &mut App, done: impl FnOnce(Result<(), String>, &mut App) + 'static) -> Option<Preparation> {
    connection_status::stop_preparing(cx);
    let (target, sources) = match destination.target(cx).and_then(|target| Ok((target, destination.sources(cx)?))) {
        Ok(known) => known,
        Err(error) => {
            done(Err(error), cx);
            return None;
        }
    };
    if !sources.ask_keychain() {
        let (favorites, identities) = (keychain::favorites_store(cx), keychain::identity_store(cx));
        let started = sources.read(&favorites, identities.as_deref()).and_then(|secrets| destination.start(secrets, net, cx));
        done(started, cx);
        return None;
    }

    // An attempt that is still on its way ends, as if the new one had started. A connection lasts until then.
    if matches!(connection_status::current(cx).phase, Phase::Connecting | Phase::AwaitingTrust) {
        net.disconnect();
        connection_status::cancel(cx);
    }
    let preparation = connection_status::prepare(target, cx);
    let net = net.clone();
    keychain::take_turn(cx, async move |turn, cx| {
        let mut read: Option<(Sources, Result<Secrets, String>)> = None;
        let result = loop {
            let present = cx.update(|cx| {
                let wanted = connection_status::current(cx).is_preparing(preparation);
                wanted.then(|| destination.sources(cx).map(|sources| (sources, keychain::favorites_store(cx), keychain::identity_store(cx))))
            });
            let (sources, favorites, identities) = match present {
                None => return,
                Some(Ok(present)) => present,
                Some(Err(error)) => break Err(error),
            };
            // What the user chose while the Keychain was answering counts, for instance another identity.
            match read.take() {
                Some((from, secrets)) if from == sources => break secrets,
                _ => {}
            }
            let from = sources.clone();
            read = Some((from, turn.call(move || sources.read(&favorites, identities.as_deref())).await));
        };
        cx.update(|cx| {
            let started = result.and_then(|secrets| destination.start(secrets, &net, cx));
            if let Err(error) = &started {
                connection_status::preparation_failed(error.clone(), cx);
            }
            done(started, cx);
        });
    });
    Some(preparation)
}

/// Gives up the attempt to connect that the status shows.
pub(crate) fn cancel(net: &NetworkBridge, cx: &mut App) {
    if !connection_status::stop_preparing(cx) {
        net.disconnect();
        connection_status::cancel(cx);
    }
}

/// Ends the connection, and an attempt to make another one.
pub(crate) fn disconnect(net: &NetworkBridge, cx: &mut App) {
    connection_status::stop_preparing(cx);
    net.disconnect();
}

/// Tells a change of the saved servers that waits for its turn or for the Keychain that nobody wants it any more. Once the
/// settings have the change it is too late.
#[derive(Clone, Default)]
pub(crate) struct Withdrawal(Rc<Cell<bool>>);

impl Withdrawal {
    pub fn withdraw(&self) {
        self.0.set(true);
    }

    fn is_withdrawn(&self) -> bool {
        self.0.get()
    }
}

/// What to change in the saved servers.
#[derive(Clone)]
pub(crate) enum Change {
    /// This server becomes a new favorite, or the favorite with its id. Without tokens, the access tokens stay.
    Save { server: NewFavorite, password: PasswordChange, tokens: Option<AccessTokens> },
    /// What the server accepted after a refusal.
    Correct(ConnectTarget),
    /// The access tokens of the favorite with this id.
    Tokens(String, AccessTokens),
}

/// A [`Change`] of the favorite as it is now.
struct PresentChange {
    server: NewFavorite,
    current: Option<Favorite>,
    password: PasswordChange,
    tokens: Option<AccessTokens>,
}

impl Change {
    fn at_present(self, cx: &App) -> Result<PresentChange, String> {
        let present = |id: Option<&String>| saved_server(id, cx).cloned().ok_or_else(removed);
        let mut change = match self {
            Self::Save { server, password, tokens } => {
                let current = server.id.as_ref().map(|id| present(Some(id))).transpose()?;
                PresentChange { server, current, password, tokens }
            }
            Self::Correct(target) => {
                let favorite = present(target.server.id.as_ref())?;
                let accepted = &target.server;
                // A password that was not asked again stays as it is saved.
                let password = if accepted.password.is_some() { PasswordChange::Replace } else { PasswordChange::Keep };
                let server = NewFavorite {
                    username: accepted.username.clone(),
                    identity_path: accepted.identity_path.clone(),
                    ..favorite.clone().with_password(accepted.password.clone())
                };
                PresentChange { server, current: Some(favorite), password, tokens: None }
            }
            Self::Tokens(id, tokens) => {
                let favorite = present(Some(&id))?;
                PresentChange { server: favorite.clone().with_password(None), current: Some(favorite), password: PasswordChange::Keep, tokens: Some(tokens) }
            }
        };
        // The form may have been open while the identities moved.
        change.server.identity_path = change.server.identity_path.as_deref().map(identity::current_path);
        Ok(change)
    }
}

impl PresentChange {
    fn asks_keychain(&self, store: &FavoritesStore) -> bool {
        store.stage_asks_keychain(&self.server, self.current.as_ref(), self.password, self.tokens.as_ref())
    }

    fn stage(self, store: &FavoritesStore) -> StagedChange {
        store.stage(self.server, self.current.as_ref(), self.password, self.tokens.as_ref())
    }
}

fn removed() -> String {
    "This server is no longer in the list.".to_string()
}

fn not_saved(e: impl std::fmt::Display) -> String {
    format!("The settings could not be saved: {e}")
}

/// Makes a change of the saved servers. `done` receives the changed favorite, or why it could not be saved: then nothing
/// changed. It is called at once if neither the Keychain nor an earlier turn has to be waited for, and never after a
/// withdrawal that came in time.
pub(crate) fn change_favorite(change: Change, withdrawal: Withdrawal, cx: &mut App, done: impl FnOnce(Result<Favorite, String>, &mut App) + 'static) {
    if keychain::is_idle(cx) {
        let store = keychain::favorites_store(cx);
        let present = match change.clone().at_present(cx) {
            Ok(present) => present,
            Err(error) => return done(Err(error), cx),
        };
        if !present.asks_keychain(&store) {
            let favorite = present.stage(&store).favorite;
            let saved = cx.global_mut::<SettingsStore>().change_and_save(|settings| put_favorite(&mut settings.favorites, &favorite));
            return done(saved.map(|()| favorite).map_err(not_saved), cx);
        }
    }
    keychain::take_turn(cx, async move |turn, cx| {
        let present = cx.update(|cx| (!withdrawal.is_withdrawn()).then(|| (change.at_present(cx), keychain::favorites_store(cx))));
        let Some((present, store)) = present else { return };
        let result = match present {
            Ok(present) => {
                let before = present.current.clone();
                let staging = store.clone();
                let staged = turn.call(move || present.stage(&staging)).await;
                if withdrawal.is_withdrawn() {
                    return turn.call(move || store.undo(staged)).await;
                }
                finish(turn, store, staged, before, cx).await
            }
            Err(error) => Err(error),
        };
        cx.update(|cx| done(result, cx));
    });
}

/// `favorite` was made from `kept`, the server the user was connected to, with its `tokens` of then.
pub(crate) fn now_saved_as(favorite: &Favorite, kept: &Rc<NewFavorite>, tokens: &AccessTokens, cx: &mut App) {
    // The user may be connected to another one by now.
    let Some(target) = connection_status::current(cx).target.filter(|target| Rc::ptr_eq(&target.server, kept)) else { return };
    connection_status::saved_as(favorite, cx);
    if target.tokens != *tokens {
        change_favorite(Change::Tokens(favorite.id.clone(), target.tokens), Withdrawal::default(), cx, |saved, _| {
            if let Err(e) = saved {
                tracing::warn!("the access tokens were not saved: {e}");
            }
        });
    }
}

/// Puts the changed favorite in the saved list, and only then lets go of what the old one, `before`, needed.
async fn finish(turn: &Turn, store: Arc<FavoritesStore>, change: StagedChange, before: Option<Favorite>, cx: &mut AsyncApp) -> Result<Favorite, String> {
    let favorite = &change.favorite;
    let put_back = |settings: &mut Settings| match &before {
        Some(before) => put_favorite(&mut settings.favorites, before),
        None => settings.favorites.retain(|present| present.id != favorite.id),
    };
    let recorded = turn.change_and_save(cx, |settings| put_favorite(&mut settings.favorites, favorite), put_back).await;
    match recorded {
        Ok(()) => Ok(turn.call(move || store.commit(change)).await),
        Err(NotSaved::TakenBack(e)) => {
            turn.call(move || store.undo(change)).await;
            Err(not_saved(e))
        }
        Err(NotSaved::Unclear(e)) => Err(not_saved(e)),
    }
}

/// Puts `favorite` in the place of the one with the same id, or at the end.
fn put_favorite(favorites: &mut Vec<Favorite>, favorite: &Favorite) {
    match favorites.iter_mut().find(|present| present.id == favorite.id) {
        Some(present) => present.clone_from(favorite),
        None => favorites.push(favorite.clone()),
    }
}

/// Removes a favorite with its secrets. `done`, called like that of [`change_favorite`], receives why it could not be
/// removed: then nothing changed.
pub(crate) fn remove_favorite(id: &str, cx: &mut App, done: impl FnOnce(Result<(), String>, &mut App) + 'static) {
    let Some(present) = saved_server(Some(&id.to_string()), cx) else { return done(Ok(()), cx) };
    let failed = |name: &str, e: std::io::Error| format!("Unable to remove {name}. {}", not_saved(e));
    let id = id.to_string();
    if keychain::is_idle(cx) && !present.has_keychain_secret() {
        let name = present.name.clone();
        let saved = cx.global_mut::<SettingsStore>().change_and_save(|settings| settings.favorites.retain(|favorite| favorite.id != id));
        return done(saved.map_err(|e| failed(&name, e)), cx);
    }
    keychain::take_turn(cx, async move |turn, cx| {
        let present = cx.update(|cx| (saved_server(Some(&id), cx).cloned(), keychain::favorites_store(cx)));
        let (Some(favorite), store) = present else { return cx.update(|cx| done(Ok(()), cx)) };
        let remove = |settings: &mut Settings| settings.favorites.retain(|present| present.id != favorite.id);
        let recorded = turn.change_and_save(cx, remove, |settings| put_favorite(&mut settings.favorites, &favorite)).await;
        let result = match recorded {
            Ok(()) => {
                turn.call(move || store.remove(&favorite)).await;
                Ok(())
            }
            Err(NotSaved::TakenBack(e) | NotSaved::Unclear(e)) => Err(failed(&favorite.name, e)),
        };
        cx.update(|cx| done(result, cx));
    });
}

/// The favorite with this id.
pub(crate) fn saved_server<'a>(id: Option<&String>, cx: &'a App) -> Option<&'a Favorite> {
    cx.global::<SettingsStore>().settings().favorites.iter().find(|favorite| Some(&favorite.id) == id)
}

/// The server accepted the connection: saves the correction the user asked to remember, if any.
pub fn remember_accepted(cx: &mut App) {
    let Some(target) = connection_status::take_correction(cx) else { return };
    // Removed meanwhile: nothing to correct.
    if saved_server(target.server.id.as_ref(), cx).is_none() {
        return;
    }
    change_favorite(Change::Correct(target), Withdrawal::default(), cx, |saved, _| {
        if let Err(e) = saved {
            tracing::warn!("the correction was not saved: {e}");
        }
    });
}

/// What to ask again after a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Question {
    ServerPassword,
    /// The name belongs to a registered user: another name, or that user's password or identity.
    Registered,
    Name,
}

impl Question {
    /// `None` when nothing the user could enter would help.
    fn after(kind: RejectKind) -> Option<Self> {
        match kind {
            RejectKind::WrongServerPassword => Some(Self::ServerPassword),
            RejectKind::WrongUserPassword => Some(Self::Registered),
            RejectKind::InvalidUsername | RejectKind::UsernameInUse => Some(Self::Name),
            _ => None,
        }
    }

    fn asks_password(self) -> bool {
        matches!(self, Self::ServerPassword | Self::Registered)
    }

    fn asks_name(self) -> bool {
        matches!(self, Self::Registered | Self::Name)
    }
}

/// The dialog's title and what was refused.
fn texts(kind: RejectKind, server: &str, username: &str, had_password: bool) -> (&'static str, String) {
    match kind {
        RejectKind::WrongServerPassword if had_password => ("Wrong password", format!("{server} did not accept the password.")),
        RejectKind::WrongServerPassword => ("Password needed", format!("{server} asks for a password.")),
        RejectKind::WrongUserPassword => (
            "Wrong certificate or password",
            format!("\"{username}\" is registered on {server}. Use the identity it was registered with, its password, or another username."),
        ),
        RejectKind::UsernameInUse => ("Username in use", format!("\"{username}\" is already connected to {server}.")),
        _ => ("Username not accepted", format!("{server} does not allow the username \"{username}\".")),
    }
}

/// Asks again for what the server refused with `kind`, if that can help. `retry` is the refused attempt. The dialog
/// opens in the Server List window, in front of the main one while the user connects from it, or in the main one. In the
/// background it waits for that.
pub fn ask_again(kind: RejectKind, retry: &ConnectParams, net: Rc<NetworkBridge>, cx: &mut App) {
    let Some(question) = Question::after(kind) else { return };
    // Not if the user has meanwhile turned to another server.
    let refused = |target: &ConnectTarget| (&target.server.host, target.server.port) == (&retry.host, retry.port);
    let status = connection_status::current(cx);
    let Some(target) = status.target.clone().filter(|target| refused(target) && !status.is_preparing_any()) else { return };
    let in_server_list = crate::ui::server_list::window(cx).is_some_and(|window| {
        window.update(cx, |_, window, cx| open_dialog(question, kind, target.clone(), retry, net.clone(), window, cx)).is_ok()
    });
    if !in_server_list {
        let retry = retry.clone();
        let open = move |window: &mut Window, cx: &mut App| {
            // Something else may have been connected to meanwhile.
            if connection_status::current(cx).target.as_ref() == Some(&target) {
                open_dialog(question, kind, target, &retry, net, window, cx);
            }
        };
        background::when_open(open, cx);
    }
}

fn open_dialog(question: Question, kind: RejectKind, target: ConnectTarget, retry: &ConnectParams, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    let (title, explanation) = texts(kind, &target.server.name, &target.server.username, retry.password.is_some());
    let form = cx.new(|cx| AskAgain::new(question, explanation, target, retry.password.clone(), window, cx));
    let first_field = form.read(cx).first_field();
    let id = window.open_alert_dialog(cx, {
        let form = form.clone();
        move |alert, _, cx| {
            let connecting = form.read(cx).is_connecting(cx);
            let (by_key, by_button) = ((form.clone(), net.clone()), (form.clone(), net.clone()));
            let (cancelled, closed) = (form.clone(), form.clone());
            alert
                .title(title)
                .child(form.clone())
                .footer(
                    DialogFooter::new()
                        .child(Button::new("cancel").label("Cancel").on_click(move |_, window, cx| {
                            AskAgain::give_up(&cancelled, cx);
                            window.close_dialog(cx);
                        }))
                        .child(Button::new("connect").primary().label("Connect").loading(connecting).disabled(connecting).on_click(move |_, _, cx| {
                            AskAgain::submit(&by_button.0, &by_button.1, cx);
                        })),
                )
                .on_ok(move |_, _, cx| {
                    AskAgain::submit(&by_key.0, &by_key.1, cx);
                    false
                })
                .on_cancel(move |_, _, cx| {
                    AskAgain::give_up(&closed, cx);
                    true
                })
        }
    });
    form.update(cx, |form, _| form.dialog = Some(OpenDialog { window: window.window_handle(), id }));
    // After the dialog has taken the focus for its first control.
    first_field.update(cx, |input, cx| input.focus(window, cx));
}

/// A dialog that closes when what was asked in it is done.
#[derive(Clone, Copy)]
pub(crate) struct OpenDialog {
    pub window: AnyWindowHandle,
    pub id: DialogId,
}

impl OpenDialog {
    /// Closes it, once whoever is updating its window has finished. Its window may be gone.
    pub fn close(self, cx: &mut App) {
        cx.defer(move |cx| {
            let _ = self.window.update(cx, |_, window, cx| window.close_dialog_by_id(self.id, cx));
        });
    }
}

/// The fields of the dialog that asks again.
struct AskAgain {
    question: Question,
    explanation: String,
    target: ConnectTarget,
    /// The password of the refused attempt, sent again when the question is about something else.
    sent_password: Option<Zeroizing<String>>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    identities: Vec<StoredIdentity>,
    identity_path: Option<PathBuf>,
    /// `None` for a server that is not saved: there is nowhere to remember it.
    remember: Option<bool>,
    error: Option<String>,
    dialog: Option<OpenDialog>,
    /// The attempt that waits for the Keychain, or did.
    preparation: Option<Preparation>,
    _status: Subscription,
}

impl AskAgain {
    fn new(question: Question, explanation: String, target: ConnectTarget, sent_password: Option<Zeroizing<String>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let username = cx.new(|cx| InputState::new(window, cx).default_value(SharedString::from(target.server.username.clone())));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let remember = saved_server(target.server.id.as_ref(), cx).map(|favorite| target.remember.unwrap_or(!matches!(favorite.password, SavedSecret::None)));
        let identities = match question {
            Question::Registered => list_identities(cx),
            Question::ServerPassword | Question::Name => Vec::new(),
        };
        Self {
            question,
            explanation,
            identity_path: target.server.identity_path.clone(),
            target,
            sent_password,
            username,
            password,
            identities,
            remember,
            error: None,
            dialog: None,
            preparation: None,
            _status: connection_status::observe(cx),
        }
    }

    fn is_connecting(&self, cx: &App) -> bool {
        self.preparation.is_some_and(|preparation| connection_status::current(cx).is_preparing(preparation))
    }

    /// Connects with the answer. The dialog closes when the connection starts.
    fn submit(form: &Entity<Self>, net: &Rc<NetworkBridge>, cx: &mut App) {
        if form.read(cx).is_connecting(cx) {
            return;
        }
        let (target, password) = match form.read(cx).answer(cx) {
            Ok(answer) => answer,
            Err(error) => return Self::fail(form, error.to_string(), cx),
        };
        let weak = form.downgrade();
        let preparation = connect(Destination::Entered(target, password), net, cx, move |started, cx| {
            let Some(form) = weak.upgrade() else { return };
            match started {
                Ok(()) => {
                    if let Some(dialog) = form.read(cx).dialog {
                        dialog.close(cx);
                    }
                }
                Err(error) => Self::fail(&form, error, cx),
            }
        });
        if preparation.is_some() {
            form.update(cx, |form, cx| {
                form.preparation = preparation;
                form.error = None;
                cx.notify();
            });
        }
    }

    /// The user closes the dialog: an attempt from it that waits for the Keychain ends.
    fn give_up(form: &Entity<Self>, cx: &mut App) {
        if form.read(cx).is_connecting(cx) {
            connection_status::stop_preparing(cx);
        }
    }

    fn first_field(&self) -> Entity<InputState> {
        if self.question.asks_password() { self.password.clone() } else { self.username.clone() }
    }

    fn fail(form: &Entity<Self>, error: String, cx: &mut App) {
        form.update(cx, |form, cx| {
            form.error = Some(error);
            cx.notify();
        });
    }

    /// The corrected target and the password to connect with.
    fn answer(&self, cx: &App) -> Result<(ConnectTarget, Option<Zeroizing<String>>), &'static str> {
        let mut server = NewFavorite::clone(&self.target.server);
        if self.question.asks_name() {
            let username = self.username.read(cx).value();
            if username.trim().is_empty() {
                return Err("Enter a username.");
            }
            server.username = username.trim().to_string();
        }
        if self.question == Question::Registered {
            server.identity_path.clone_from(&self.identity_path);
        }
        let password = if self.question.asks_password() {
            let entered = Zeroizing::new(self.password.read(cx).value().to_string());
            server.password = Some(entered.clone());
            Some(entered)
        } else {
            self.sent_password.clone()
        };
        Ok((ConnectTarget { server: Rc::new(server), remember: self.remember, tokens: self.target.tokens.clone(), unread_tokens: self.target.unread_tokens }, password))
    }
}

impl Render for AskAgain {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |label: &'static str, input: Input| v_flex().gap_1().child(div().text_sm().child(label)).child(input);
        v_flex()
            .id("ask-again")
            .gap_3()
            .child(div().text_sm().child(self.explanation.clone()))
            .when(self.question.asks_name(), |this| this.child(field("Username", Input::new(&self.username))))
            .when(self.question.asks_password(), |this| this.child(field("Password", Input::new(&self.password).mask_toggle())))
            .when(self.question == Question::Registered, |this| {
                let form = cx.entity();
                let choose = move |path: Option<PathBuf>, cx: &mut App| {
                    form.update(cx, |form, cx| {
                        form.identity_path = path;
                        cx.notify();
                    });
                };
                this.child(identity_picker(&self.identities, self.identity_path.as_ref(), choose, cx))
            })
            .when_some(self.remember, |this, remember| {
                this.child(Checkbox::new("remember").label("Remember for this server").checked(remember).on_click(cx.listener(|form, checked: &bool, _, cx| {
                    form.remember = Some(*checked);
                    cx.notify();
                })))
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(error))
            })
    }
}

/// The identities of this computer; none if they cannot be read.
pub(crate) fn list_identities(cx: &mut App) -> Vec<StoredIdentity> {
    keychain::identity_store(cx).and_then(|store| store.list()).unwrap_or_else(|e| {
        tracing::warn!("the identities cannot be listed: {e}");
        Vec::new()
    })
}

/// The choice of the identity to present: the globally active one (`None`) or one of `identities`. The first option
/// names the identity it stands for, so that nobody has to guess which one is used.
pub(crate) fn identity_picker(
    identities: &[StoredIdentity],
    selected: Option<&PathBuf>,
    choose: impl Fn(Option<PathBuf>, &mut App) + Clone + 'static,
    cx: &App,
) -> impl IntoElement {
    let active = cx.global::<SettingsStore>().settings().active_identity_path.as_ref();
    let global = match identities.iter().find(|identity| Some(&identity.path) == active) {
        Some(identity) => format!("Use global identity ({})", identity.distinct_name()),
        None => "Use global identity (none set, connects anonymously)".to_string(),
    };
    let options = std::iter::once((global, None)).chain(identities.iter().map(|identity| (identity.distinct_name(), Some(identity.path.clone()))));
    let buttons = options.enumerate().map(|(index, (label, path))| {
        let choose = choose.clone();
        Button::new(("identity-option", index)).small().label(label).selected(selected == path.as_ref()).on_click(move |_, _, cx| choose(path.clone(), cx))
    });
    v_flex().gap_1().child(div().text_sm().child("Identity")).child(v_flex().gap_1().children(buttons))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::keychain::HeldCalls;
    use crate::secret_store::{MockSecretStore, Operation, SecretStore};
    use gpui::TestAppContext;
    use std::cell::RefCell;

    #[test]
    fn it_asks_only_for_what_was_refused() {
        assert_eq!(Question::after(RejectKind::WrongServerPassword), Some(Question::ServerPassword));
        assert_eq!(Question::after(RejectKind::WrongUserPassword), Some(Question::Registered));
        assert_eq!(Question::after(RejectKind::InvalidUsername), Some(Question::Name));
        assert_eq!(Question::after(RejectKind::UsernameInUse), Some(Question::Name));
        for kind in [RejectKind::ServerFull, RejectKind::WrongVersion, RejectKind::NoCertificate, RejectKind::None] {
            assert_eq!(Question::after(kind), None, "{kind}");
        }
    }

    #[test]
    fn a_missing_password_is_not_called_wrong() {
        assert_eq!(texts(RejectKind::WrongServerPassword, "Home", "me", false).0, "Password needed");
        assert_eq!(texts(RejectKind::WrongServerPassword, "Home", "me", true).0, "Wrong password");
    }

    /// Settings of the test's own, and a Keychain that answers when the test lets it.
    pub struct Setup {
        dir: PathBuf,
        pub secrets: MockSecretStore,
        pub calls: HeldCalls,
        pub net: Rc<NetworkBridge>,
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Setup {
        pub fn new(cx: &mut TestAppContext) -> Self {
            let dir = std::env::temp_dir().join(format!("rumble-connecting-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("identities")).unwrap();
            let secrets = MockSecretStore::new();
            let calls = cx.update(|cx| {
                cx.set_global(SettingsStore::at(dir.join("settings.toml")));
                cx.global_mut::<SettingsStore>().change_and_save(|settings| settings.use_keychain_for_servers = true).unwrap();
                HeldCalls::install(&secrets, &dir.join("identities"), cx)
            });
            let (net, _events) = NetworkBridge::spawn(None, crate::net::VoiceOptions { aec_enabled: false, ..Default::default() }, None);
            Self { dir, secrets, calls, net: Rc::new(net) }
        }

        /// From now on the settings file cannot be written.
        pub fn block_settings(&self) {
            let path = self.dir.join("settings.toml");
            let _ = std::fs::remove_file(&path);
            std::fs::create_dir_all(path.join("something")).unwrap();
        }

        fn unblock_settings(&self) {
            std::fs::remove_dir_all(self.dir.join("settings.toml")).unwrap();
        }

        /// The settings as another start of the program would read them.
        fn on_disk(&self) -> Settings {
            SettingsStore::at(self.dir.join("settings.toml")).settings().clone()
        }

        fn change(&self, change: Change, withdrawal: &Withdrawal, cx: &mut TestAppContext) -> Answer<Favorite> {
            let (answer, done) = answer();
            cx.update(|cx| change_favorite(change, withdrawal.clone(), cx, done));
            cx.run_until_parked();
            answer
        }

        /// Saves a server with its secrets in the Keychain.
        pub fn saved(&self, name: &str, cx: &mut TestAppContext) -> Favorite {
            let answer = self.change(save(server(None, name, "old")), &Withdrawal::default(), cx);
            self.calls.answer_all(cx);
            answer.take().unwrap().unwrap()
        }

        fn connect(&self, favorite: &Favorite, cx: &mut TestAppContext) -> Answer<()> {
            let (answer, done) = answer();
            cx.update(|cx| connect(Destination::Saved(favorite.id.clone()), &self.net, cx, done));
            cx.run_until_parked();
            answer
        }
    }

    type Answer<T> = Rc<RefCell<Option<Result<T, String>>>>;

    fn answer<T: 'static>() -> (Answer<T>, impl FnOnce(Result<T, String>, &mut App)) {
        let answer = Answer::default();
        (answer.clone(), move |result, _: &mut App| *answer.borrow_mut() = Some(result))
    }

    /// On this computer, where nothing listens.
    fn server(id: Option<String>, name: &str, password: &str) -> NewFavorite {
        NewFavorite {
            id,
            name: name.into(),
            host: "127.0.0.1".into(),
            port: 1,
            username: "me".into(),
            password: Some(Zeroizing::new(password.to_string())),
            url: None,
            identity_path: None,
        }
    }

    fn save(server: NewFavorite) -> Change {
        Change::Save { server, password: PasswordChange::Replace, tokens: None }
    }

    pub fn listed(cx: &mut TestAppContext) -> Vec<Favorite> {
        cx.update(|cx| cx.global::<SettingsStore>().settings().favorites.clone())
    }

    pub fn status(cx: &mut TestAppContext) -> connection_status::ConnectionStatus {
        cx.update(|cx| connection_status::current(cx))
    }

    pub fn password_id(favorite: &Favorite) -> String {
        format!("favorite-{}", favorite.id)
    }

    #[gpui::test]
    fn a_server_and_its_secrets_change_only_together(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let never = Withdrawal::default();
        let change = |change, cx: &mut TestAppContext| {
            let answer = setup.change(change, &never, cx);
            setup.calls.answer_all(cx);
            answer.take().expect("it is over")
        };
        let remove = |id: &str, cx: &mut TestAppContext| {
            let (answer, done) = answer();
            cx.update(|cx| remove_favorite(id, cx, done));
            setup.calls.answer_all(cx);
            answer.take().expect("it is over")
        };

        setup.block_settings();
        assert!(change(save(server(None, "Home", "old")), cx).is_err());
        assert!(listed(cx).is_empty() && setup.secrets.len() == 0);

        setup.unblock_settings();
        let saved = change(save(server(None, "Home", "old")), cx).unwrap();
        assert_eq!(listed(cx), std::slice::from_ref(&saved));
        assert_eq!(setup.on_disk().favorites, std::slice::from_ref(&saved));

        setup.block_settings();
        let edited = NewFavorite { username: "you".into(), ..server(Some(saved.id.clone()), "Home", "new") };
        assert!(change(save(edited), cx).is_err());
        assert!(remove(&saved.id, cx).is_err());
        assert_eq!(listed(cx), std::slice::from_ref(&saved));
        assert_eq!(setup.secrets.peek(&password_id(&saved)).as_deref(), Some(b"old".as_slice()));

        setup.unblock_settings();
        remove(&saved.id, cx).unwrap();
        assert!(listed(cx).is_empty() && setup.secrets.len() == 0);
        assert!(setup.on_disk().favorites.is_empty());
    }

    /// The secret goes only when the list on disk does not need it any more.
    #[gpui::test]
    fn a_removed_server_keeps_its_secret_until_the_list_is_saved(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let (answer, done) = answer();
        cx.update(|cx| remove_favorite(&saved.id, cx, done));
        cx.run_until_parked();
        assert_eq!(setup.on_disk().favorites.len(), 1, "nothing is written on the interface thread");

        setup.calls.answer_next(cx);
        assert!(setup.on_disk().favorites.is_empty() && setup.secrets.len() == 1 && answer.borrow().is_none());
        setup.calls.answer_next(cx);
        assert!(setup.secrets.len() == 0 && answer.take().unwrap().is_ok());
    }

    #[gpui::test]
    fn a_server_without_keychain_secrets_connects_and_is_saved_at_once(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        cx.update(|cx| cx.global_mut::<SettingsStore>().change_and_save(|settings| settings.use_keychain_for_servers = false).unwrap());
        cx.update(|cx| {
            let (saved, done) = answer();
            change_favorite(save(server(None, "Home", "old")), Withdrawal::default(), cx, done);
            let favorite = saved.take().expect("at once").unwrap();
            let (started, done) = answer();
            assert!(connect(Destination::Saved(favorite.id.clone()), &setup.net, cx, done).is_none());
            started.take().expect("at once").unwrap();
            assert!(connection_status::current(cx).is_connecting_to(&favorite.id));

            let (removed, done) = answer();
            remove_favorite(&favorite.id, cx, done);
            removed.take().expect("at once").unwrap();
        });
        assert_eq!((setup.calls.waiting(), setup.secrets.calls()), (0, 0));
    }

    #[gpui::test]
    fn connecting_waits_for_the_keychain_and_can_be_cancelled(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let asked = setup.secrets.calls();

        let started = setup.connect(&saved, cx);
        assert!(status(cx).is_connecting_to(&saved.id));
        assert_eq!(status(cx).status_line(None).as_deref(), Some("Connecting to Home…"));
        assert_eq!(setup.secrets.calls(), asked, "nothing asks on the interface thread");

        cx.update(|cx| cancel(&setup.net, cx));
        assert_eq!(status(cx).status_line(None), None);
        setup.calls.answer_all(cx);
        assert!(status(cx).target.is_none() && started.borrow().is_none(), "a late answer changes nothing");

        // The same one again: the answer to the first attempt does not start it.
        let _first = setup.connect(&saved, cx);
        let second = setup.connect(&saved, cx);
        setup.calls.answer_next(cx);
        assert!(status(cx).target.is_none() && status(cx).is_connecting_to(&saved.id));
        setup.calls.answer_all(cx);
        assert!(second.take().unwrap().is_ok());
        assert_eq!(status(cx).phase, Phase::Connecting);
        assert_eq!(status(cx).target.unwrap().server.id, Some(saved.id));
    }

    /// The connection there is lasts until the other one has all it needs.
    #[gpui::test]
    fn an_attempt_that_waits_leaves_the_connection_alone(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let other = ConnectTarget::test("Other");
        cx.update(|cx| {
            connection_status::begin_connecting(other.clone(), cx);
            connection_status::apply_event(&crate::net::NetEvent::ServerConnected { session: 1 }, cx);
        });
        let started = setup.connect(&saved, cx);
        assert_eq!(status(cx).connected_target(), Some(&other));
        assert_eq!(*status(cx).shown_phase(), Phase::Connecting);

        setup.secrets.fail(Operation::ALL);
        setup.calls.answer_all(cx);
        assert!(started.take().unwrap().is_err());
        assert_eq!((status(cx).shown_phase(), status(cx).connected_target()), (&Phase::Connected, Some(&other)));

        cx.update(connection_status::cancel);
        let started = setup.connect(&saved, cx);
        setup.calls.answer_all(cx);
        assert!(started.take().unwrap().is_err());
        assert!(matches!(status(cx).phase, Phase::ConnectFailed { .. }));
    }

    /// What the user chose while the Keychain was answering counts.
    #[gpui::test]
    fn connecting_uses_the_identity_chosen_last(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let (in_keychain, in_file) = cx.update(|cx| {
            let store = keychain::identity_store(cx).unwrap();
            let in_file = store.generate("file", Default::default()).unwrap().path;
            store.set_use_keychain(true);
            (store.generate("keychain", Default::default()).unwrap().path, in_file)
        });
        cx.update(|cx| cx.global_mut::<SettingsStore>().set_active_identity_path(Some(in_keychain.clone())));
        let target = ConnectTarget::new(server(None, "Home", "old"));
        let (started, done) = answer();
        cx.update(|cx| connect(Destination::Entered(target, None), &setup.net, cx, done));
        cx.run_until_parked();
        cx.update(|cx| cx.global_mut::<SettingsStore>().set_active_identity_path(Some(in_file)));

        setup.calls.answer_next(cx);
        assert!(started.borrow().is_none(), "that was the wrong identity");
        std::fs::remove_file(in_keychain).unwrap();
        setup.calls.answer_next(cx);
        assert!(started.take().unwrap().is_ok());
    }

    #[gpui::test]
    fn requests_are_done_in_the_order_in_which_they_were_made(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let never = Withdrawal::default();
        let edited = setup.change(save(server(Some(saved.id.clone()), "Home", "new")), &never, cx);
        let tokens = AccessTokens::from_lines("word");
        let with_tokens = setup.change(Change::Tokens(saved.id.clone(), tokens.clone()), &never, cx);
        let started = setup.connect(&saved, cx);
        assert_eq!(setup.calls.waiting(), 1, "one call at a time");

        let (removed, done) = answer();
        cx.update(|cx| remove_favorite(&saved.id, cx, done));
        // Asked after the removal, for a server that was still in the list.
        let late = setup.change(save(server(Some(saved.id.clone()), "Home", "late")), &never, cx);
        while started.borrow().is_none() {
            setup.calls.answer_next(cx);
        }
        assert!(edited.take().unwrap().is_ok() && with_tokens.take().unwrap().is_ok());
        assert_eq!(status(cx).target.unwrap().tokens, tokens);

        setup.calls.answer_all(cx);
        assert!(removed.take().unwrap().is_ok());
        assert!(late.take().unwrap().is_err(), "it does not come back");
        assert!(listed(cx).is_empty() && setup.secrets.len() == 0);
    }

    #[gpui::test]
    fn a_change_whose_dialog_was_cancelled_leaves_the_old_password(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let withdrawal = Withdrawal::default();
        let answer = setup.change(save(server(Some(saved.id.clone()), "Other name", "new")), &withdrawal, cx);
        withdrawal.withdraw();
        setup.calls.answer_all(cx);
        assert!(answer.borrow().is_none());
        assert_eq!(listed(cx), std::slice::from_ref(&saved));
        assert_eq!(setup.secrets.peek(&password_id(&saved)).as_deref(), Some(b"old".as_slice()));
    }

    /// Other settings can change while a server is being saved, also if saving it fails.
    #[gpui::test]
    fn settings_changed_meanwhile_stay(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let failed = setup.change(save(server(None, "Home", "old")), &Withdrawal::default(), cx);
        setup.block_settings();
        setup.calls.answer_next(cx);
        assert_eq!(listed(cx).len(), 1);
        cx.update(|cx| cx.global_mut::<SettingsStore>().set_dark_theme(Some("Matrix".into())));
        setup.calls.answer_all(cx);
        assert!(failed.take().unwrap().is_err());
        assert!(listed(cx).is_empty() && setup.secrets.len() == 0);
        cx.update(|cx| assert_eq!(cx.global::<SettingsStore>().settings().dark_theme.as_deref(), Some("Matrix")));
    }

    /// An accepted correction is about the server as it is saved by then.
    #[gpui::test]
    fn a_correction_keeps_what_was_edited_before_it(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let edited = NewFavorite { name: "Renamed".into(), ..server(Some(saved.id.clone()), "", "new") };
        let _edited = setup.change(save(edited), &Withdrawal::default(), cx);
        cx.update(|cx| {
            let accepted = NewFavorite { username: "you".into(), password: None, ..server(Some(saved.id.clone()), "Home", "") };
            connection_status::begin_connecting(ConnectTarget { remember: Some(true), ..ConnectTarget::new(accepted) }, cx);
            remember_accepted(cx);
        });
        setup.calls.answer_all(cx);
        let present = listed(cx).remove(0);
        assert_eq!((present.name.as_str(), present.username.as_str()), ("Renamed", "you"));
        assert_eq!(setup.secrets.peek(&password_id(&saved)).as_deref(), Some(b"new".as_slice()));
    }

    /// Tokens that could not be read when connecting are not lost by saving the ones in use.
    #[gpui::test]
    fn unread_tokens_stay_until_the_user_replaces_them(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let with_tokens = Change::Tokens(saved.id.clone(), AccessTokens::from_lines("word"));
        let _ = setup.change(with_tokens, &Withdrawal::default(), cx);
        setup.calls.answer_all(cx);
        SecretStore::delete_secret(&setup.secrets, &format!("favorite-{}-tokens", saved.id)).unwrap();

        let _ = setup.connect(&saved, cx);
        setup.calls.answer_all(cx);
        cx.update(|cx| connection_status::apply_event(&crate::net::NetEvent::ServerConnected { session: 1 }, cx));
        assert!(status(cx).target.unwrap().unread_tokens);

        let password = crate::net::Token::new("channel").unwrap();
        cx.update(|cx| crate::ui::access_tokens::use_channel_password(None, &password, &setup.net, cx));
        cx.run_until_parked();
        assert_eq!(setup.calls.waiting(), 0, "nothing is saved");
        assert_eq!(status(cx).target.unwrap().tokens, AccessTokens::from_lines("channel"));
    }

    /// The user can change the tokens, or connect to another server, while the one they are connected to is being saved.
    #[gpui::test]
    fn a_kept_server_gets_the_tokens_in_use(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let target = ConnectTarget::new(server(None, "Home", "old"));
        let kept = target.server.clone();
        let favorite = setup.saved("Home", cx);
        let tokens = AccessTokens::from_lines("word");
        cx.update(|cx| {
            connection_status::begin_connecting(target, cx);
            connection_status::set_tokens(tokens.clone(), cx);
            now_saved_as(&favorite, &kept, &AccessTokens::default(), cx);
        });
        setup.calls.answer_all(cx);
        assert_eq!(status(cx).target.unwrap().server.id, Some(favorite.id.clone()));
        assert_eq!(listed(cx)[0].tokens, SavedSecret::Keychain);

        let other = ConnectTarget::test("Other");
        cx.update(|cx| {
            connection_status::begin_connecting(other.clone(), cx);
            now_saved_as(&favorite, &kept, &tokens, cx);
        });
        assert_eq!(status(cx).target, Some(other));
    }
}
