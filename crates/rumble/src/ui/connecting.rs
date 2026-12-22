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

use crate::identity::{IdentityStore, StoredIdentity};
use crate::net::{ConnectParams, NetworkBridge};
use crate::servers::{AccessTokens, Favorite, FavoritesStore, NewFavorite, SavedSecret};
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

/// Adds a favorite, or replaces the one with the same id, whose access tokens stay.
pub(crate) fn save_favorite(new: NewFavorite, cx: &mut App) -> Favorite {
    let tokens = saved_server(new.id.as_ref(), cx).map(|favorite| favorite.tokens.clone()).unwrap_or_default();
    let saved = favorites_store(cx).save(new, tokens);
    put_favorite(saved.clone(), cx);
    saved
}

/// Saves the access tokens of `favorite`.
pub(crate) fn save_tokens(favorite: Favorite, tokens: &AccessTokens, cx: &mut App) {
    let saved = favorites_store(cx).save_tokens(favorite, tokens);
    put_favorite(saved, cx);
}

/// The favorite with this id.
pub(crate) fn saved_server<'a>(id: Option<&String>, cx: &'a App) -> Option<&'a Favorite> {
    cx.global::<SettingsStore>().settings().favorites.iter().find(|favorite| Some(&favorite.id) == id)
}

fn put_favorite(saved: Favorite, cx: &mut App) {
    let mut favorites = cx.global::<SettingsStore>().settings().favorites.clone();
    match favorites.iter_mut().find(|favorite| favorite.id == saved.id) {
        Some(favorite) => *favorite = saved,
        None => favorites.push(saved),
    }
    cx.global_mut::<SettingsStore>().set_favorites(favorites);
}

/// The server accepted the connection: saves the correction the user asked to remember, if any.
pub fn remember_accepted(cx: &mut App) {
    let Some(target) = connection_status::take_correction(cx) else { return };
    // Removed meanwhile, or never saved: nothing to correct.
    let Some(favorite) = saved_server(target.server.id.as_ref(), cx).cloned() else { return };
    let password = match &target.server.password {
        Some(password) => Some(password.clone()),
        // Not asked again: the saved one stays. If it cannot be read, saving would lose it.
        None => match favorites_store(cx).resolve_password(&favorite) {
            Ok(password) => password.map(Zeroizing::new),
            Err(e) => {
                tracing::warn!("the correction was not saved, the favorite's password cannot be read: {e}");
                return;
            }
        },
    };
    save_favorite(
        NewFavorite {
            username: target.server.username.clone(),
            password,
            identity_path: target.server.identity_path.clone(),
            ..favorite.with_password(None)
        },
        cx,
    );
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
}
