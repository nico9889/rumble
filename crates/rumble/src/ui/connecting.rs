//! Starting a connection from what the user entered or saved, and what follows from the server's answer: asking again
//! for what it refused, and saving a correction once it is accepted (STEP 9.21, `planning/WP-R08-connecting.md`).

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{div, prelude::*, AnyWindowHandle, App, Context, Entity, SharedString, Window};
use gpui_component::button::Button;
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Input, InputState};
use gpui_component::{v_flex, ActiveTheme, Selectable, Sizable, WindowExt};
use mumble_client::handshake::RejectKind;
use zeroize::Zeroizing;

use crate::identity::{self, IdentityStore, StoredIdentity};
use crate::net::{ConnectParams, NetworkBridge};
use crate::servers::{AccessTokens, Favorite, FavoritesStore, NewFavorite, PasswordChange, SavedSecret, StagedChange};
use crate::state::SettingsStore;
use crate::ui::colors;
use crate::ui::connection_status::{self, ConnectTarget};

/// Starts a connection to `target` with `password`, or says why it cannot be started.
pub(crate) fn connect(target: ConnectTarget, password: Option<Zeroizing<String>>, net: &NetworkBridge, cx: &mut App) -> Result<(), String> {
    let server = &target.server;
    let settings = cx.global::<SettingsStore>();
    // Without an identity of its own a server gets the globally active one, never a silent anonymous connection.
    let identity_path = server.effective_identity_path(settings.settings().active_identity_path.as_deref());
    let identity = match identity_path {
        Some(path) => {
            let identity = IdentityStore::open().and_then(|store| store.load(&path));
            Some(identity.map_err(|e| format!("Unable to load the identity to use for '{}': {e}", server.name))?.client_certificate())
        }
        None => None,
    };
    net.connect(ConnectParams {
        host: server.host.clone(),
        port: server.port,
        username: server.username.clone(),
        password: password.filter(|password| !password.is_empty()),
        identity,
        // WP-R02 part 2: a server remembered as having no working UDP starts its voice on the TCP tunnel.
        udp_known_broken: settings.udp_known_broken(&server.host, server.port),
        tokens: target.tokens.clone(),
    });
    connection_status::begin_connecting(target, cx);
    Ok(())
}

/// The favorites' password store in the mode the settings ask for.
pub(crate) fn favorites_store(cx: &App) -> FavoritesStore {
    let store = FavoritesStore::open();
    store.set_use_keychain(cx.global::<SettingsStore>().settings().use_keychain_for_servers);
    store
}

/// Adds a favorite, or replaces the one with the same id, whose access tokens stay. Says why it could not be saved: then
/// nothing changed.
pub(crate) fn save_favorite(new: NewFavorite, password: PasswordChange, cx: &mut App) -> Result<Favorite, String> {
    save_favorite_in(&favorites_store(cx), new, password, cx)
}

fn save_favorite_in(store: &FavoritesStore, mut new: NewFavorite, password: PasswordChange, cx: &mut App) -> Result<Favorite, String> {
    // The form may have been open while the identities moved.
    new.identity_path = new.identity_path.as_deref().map(identity::current_path);
    let current = saved_server(new.id.as_ref(), cx);
    let change = store.stage(new, current, password);
    finish(store, change, cx)
}

/// Saves the access tokens of `favorite`, or says why they could not be saved: then nothing changed.
pub(crate) fn save_tokens(favorite: Favorite, tokens: &AccessTokens, cx: &mut App) -> Result<(), String> {
    let store = favorites_store(cx);
    let change = store.stage_tokens(favorite, tokens);
    finish(&store, change, cx).map(|_| ())
}

/// Puts the changed favorite in the saved list, and only then lets go of what the old one needed.
fn finish(store: &FavoritesStore, change: StagedChange, cx: &mut App) -> Result<Favorite, String> {
    let saved = change.favorite.clone();
    let listed = cx.global_mut::<SettingsStore>().change_and_save(|settings| {
        match settings.favorites.iter_mut().find(|favorite| favorite.id == saved.id) {
            Some(favorite) => *favorite = saved,
            None => settings.favorites.push(saved),
        }
    });
    match listed {
        Ok(()) => Ok(store.commit(change)),
        Err(e) => {
            store.undo(change);
            Err(format!("The settings could not be saved: {e}"))
        }
    }
}

/// Removes a favorite with its secrets, or says why it could not be removed: then nothing changed.
pub(crate) fn remove_favorite(id: &str, cx: &mut App) -> Result<(), String> {
    remove_favorite_in(&favorites_store(cx), id, cx)
}

fn remove_favorite_in(store: &FavoritesStore, id: &str, cx: &mut App) -> Result<(), String> {
    let Some(removed) = saved_server(Some(&id.to_string()), cx).cloned() else { return Ok(()) };
    let settings = cx.global_mut::<SettingsStore>();
    settings
        .change_and_save(|settings| settings.favorites.retain(|favorite| favorite.id != id))
        .map_err(|e| format!("Unable to remove {}. The settings could not be saved: {e}", removed.name))?;
    store.remove(&removed);
    Ok(())
}

/// The favorite with this id.
pub(crate) fn saved_server<'a>(id: Option<&String>, cx: &'a App) -> Option<&'a Favorite> {
    cx.global::<SettingsStore>().settings().favorites.iter().find(|favorite| Some(&favorite.id) == id)
}

/// The server accepted the connection: saves the correction the user asked to remember, if any.
pub fn remember_accepted(cx: &mut App) {
    let Some(target) = connection_status::take_correction(cx) else { return };
    // Removed meanwhile, or never saved: nothing to correct.
    let Some(favorite) = saved_server(target.server.id.as_ref(), cx).cloned() else { return };
    // A password that was not asked again stays as it is saved.
    let password = if target.server.password.is_some() { PasswordChange::Replace } else { PasswordChange::Keep };
    let corrected = NewFavorite {
        username: target.server.username.clone(),
        identity_path: target.server.identity_path.clone(),
        ..favorite.with_password(target.server.password.clone())
    };
    if let Err(e) = save_favorite(corrected, password, cx) {
        tracing::warn!("the correction was not saved: {e}");
    }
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
/// opens in the Server List window, in front of the main one while the user connects from it, or in `main_window`.
pub fn ask_again(kind: RejectKind, retry: &ConnectParams, net: Rc<NetworkBridge>, main_window: AnyWindowHandle, cx: &mut App) {
    let Some(question) = Question::after(kind) else { return };
    // Not if the user has meanwhile turned to another server.
    let refused = |target: &ConnectTarget| (&target.server.host, target.server.port) == (&retry.host, retry.port);
    let Some(target) = connection_status::current(cx).target.filter(refused) else { return };
    let in_server_list = crate::ui::server_list::window(cx).is_some_and(|window| {
        window.update(cx, |_, window, cx| open_dialog(question, kind, target.clone(), retry, net.clone(), window, cx)).is_ok()
    });
    if !in_server_list {
        let shown = main_window.update(cx, |_, window, cx| open_dialog(question, kind, target, retry, net, window, cx));
        if let Err(e) = shown {
            tracing::warn!("no window to ask again in: {e}");
        }
    }
}

fn open_dialog(question: Question, kind: RejectKind, target: ConnectTarget, retry: &ConnectParams, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    let (title, explanation) = texts(kind, &target.server.name, &target.server.username, retry.password.is_some());
    let form = cx.new(|cx| AskAgain::new(question, explanation, target, retry.password.clone(), window, cx));
    let first_field = form.read(cx).first_field();
    window.open_alert_dialog(cx, {
        let form = form.clone();
        move |alert, _, _| {
            let (form, net) = (form.clone(), net.clone());
            alert
                .title(title)
                .child(form.clone())
                .button_props(DialogButtonProps::default().ok_text("Connect").show_cancel(true))
                .on_ok(move |_, _, cx| match form.read(cx).answer(cx) {
                    Ok((target, password)) => match connect(target, password, &net, cx) {
                        Ok(()) => true,
                        Err(error) => AskAgain::fail(&form, error, cx),
                    },
                    Err(error) => AskAgain::fail(&form, error.to_string(), cx),
                })
        }
    });
    // After the dialog has taken the focus for its first control.
    first_field.update(cx, |input, cx| input.focus(window, cx));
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
}

impl AskAgain {
    fn new(question: Question, explanation: String, target: ConnectTarget, sent_password: Option<Zeroizing<String>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let username = cx.new(|cx| InputState::new(window, cx).default_value(SharedString::from(target.server.username.clone())));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let remember = saved_server(target.server.id.as_ref(), cx).map(|favorite| target.remember.unwrap_or(!matches!(favorite.password, SavedSecret::None)));
        let identities = match question {
            Question::Registered => list_identities(),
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
        }
    }

    fn first_field(&self) -> Entity<InputState> {
        if self.question.asks_password() { self.password.clone() } else { self.username.clone() }
    }

    fn fail(form: &Entity<Self>, error: String, cx: &mut App) -> bool {
        form.update(cx, |form, cx| {
            form.error = Some(error);
            cx.notify();
        });
        false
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
        Ok((ConnectTarget { server: Rc::new(server), remember: self.remember, tokens: self.target.tokens.clone() }, password))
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
pub(crate) fn list_identities() -> Vec<StoredIdentity> {
    IdentityStore::open().and_then(|store| store.list()).unwrap_or_else(|e| {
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
mod tests {
    use super::*;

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

    /// Settings whose file cannot be written while `path`, a folder with something in it, is in its place.
    fn unwritable_settings(cx: &mut gpui::TestAppContext) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("rumble-connecting-test-{}", uuid::Uuid::new_v4())).join("settings.toml");
        cx.update(|cx| cx.set_global(SettingsStore::at(path.clone())));
        std::fs::create_dir_all(path.join("something")).unwrap();
        path
    }

    #[gpui::test]
    fn a_server_and_its_secrets_change_only_together(cx: &mut gpui::TestAppContext) {
        let path = unwritable_settings(cx);
        let secrets = crate::secret_store::MockSecretStore::new();
        let store = FavoritesStore::at_with_secrets(secrets.clone());
        store.set_use_keychain(true);
        let home = |id: Option<String>, password: &str| NewFavorite {
            id,
            name: "Home".into(),
            host: "h.example".into(),
            port: 64738,
            username: "me".into(),
            password: Some(Zeroizing::new(password.to_string())),
            url: None,
            identity_path: None,
        };
        let listed = |cx: &App| cx.global::<SettingsStore>().settings().favorites.clone();

        cx.update(|cx| {
            assert!(save_favorite_in(&store, home(None, "old"), PasswordChange::Replace, cx).is_err());
            assert!(listed(cx).is_empty() && secrets.len() == 0);

            std::fs::remove_dir_all(&path).unwrap();
            let saved = save_favorite_in(&store, home(None, "old"), PasswordChange::Replace, cx).unwrap();
            assert_eq!(listed(cx), std::slice::from_ref(&saved));

            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir_all(path.join("something")).unwrap();
            let edited = NewFavorite { username: "you".into(), ..home(Some(saved.id.clone()), "new") };
            assert!(save_favorite_in(&store, edited, PasswordChange::Replace, cx).is_err());
            assert!(remove_favorite_in(&store, &saved.id, cx).is_err());
            assert_eq!(listed(cx), std::slice::from_ref(&saved));
            assert_eq!(store.resolve_password(&saved).unwrap().unwrap().as_str(), "old");

            std::fs::remove_dir_all(&path).unwrap();
            remove_favorite_in(&store, &saved.id, cx).unwrap();
            assert!(listed(cx).is_empty() && secrets.len() == 0);
        });
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
