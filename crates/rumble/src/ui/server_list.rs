//! Server List window (PLAN.md STEP 8): saved servers, an add/edit dialog, and the connect/disconnect
//! entry points `net::NetworkBridge::connect`/`disconnect` had been waiting on since STEP 2. Singleton
//! window, same `WindowHandle<Root>`-in-a-`Global` pattern as `ui::settings` (`ServerListWindowState`
//! below) — opened both automatically alongside the main window (`main.rs`, mirroring the original
//! client's own unconditional `mw->on_qaServerConnect_triggered(true)` call in `main.cpp` right after the
//! main window appears, so connecting never costs an extra click) and manually from the "Server" menu's
//! "Connect..." item (`ui::app_menu`). Closes itself once the event loop (`event_loop.rs`) sees
//! `NetEvent::ServerConnected` ([`close_if_open`]), mirroring the original client's own
//! `ConnectDialog::accept()`, which closes the dialog the moment a connection succeeds.
//!
//! While it is open it asks the saved servers for their users and latency (STEP 9.21), unless the Network settings say
//! otherwise.
//!
//! No Bonjour/zeroconf, no public server list — PLAN.md's STEP 8 scope is deliberately just the
//! favorites the original keeps in its `ConnectDialog`'s "Favorite" tree, minus everything else that
//! tree also shows.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, size, AnyElement, AnyWindowHandle, App, Bounds, Context, Entity, IntoElement, Render, SharedString, Styled, Task, WeakEntity, Window, WindowBounds,
    WindowDecorations, WindowOptions,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::DialogFooter;
use gpui_component::input::{Input, InputState};
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Root, Sizable, TitleBar, WindowExt};

use zeroize::Zeroizing;

use crate::identity::StoredIdentity;
use crate::net::{NetworkBridge, ServerAddress, ServerStatus};
use crate::keychain;
use crate::servers::{self, Favorite, NewFavorite, PasswordChange, SavedSecret};
use crate::state::{Settings, SettingsStore};
use crate::ui::connecting::{self, Change, Destination, OpenDialog, Withdrawal};
use crate::ui::connection_status::{self, ConnectTarget, Preparation};
use crate::ui::single_window::SingleWindow;

type ServerListWindowState = SingleWindow<ServerListWindow, Root>;

/// Opens the Server List window, or brings it to the front if already open.
pub fn open(net_bridge: Rc<NetworkBridge>, cx: &mut App) {
    if ServerListWindowState::is_opening(cx) || ServerListWindowState::update_open(cx, |_, window, _cx| window.activate_window()) {
        return;
    }

    // 480px tall used to leave the add/edit dialog's own content cut off against the window's bottom
    // edge with no way to reach the rest (see `FavoriteForm`'s own doc for the real fix: the form now
    // scrolls internally regardless of window size) — taller by default so that rarely matters in
    // practice; the window is still resizable (`WindowOptions::is_resizable` defaults `true`, unchanged
    // here) for anyone who wants it bigger still.
    let bounds = Bounds::centered(None, size(px(560.0), px(640.0)), cx);
    ServerListWindowState::open(
        cx,
        WindowOptions {
            app_id: Some(crate::app_identity::identifier()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitleBar::title_bar_options()),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |window, cx| {
            let server_list_window = cx.new(|cx| ServerListWindow::new(net_bridge.clone(), window, cx));
            cx.new(|cx| Root::new(server_list_window, window, cx))
        },
    );
}

/// Closes the Server List window if it's open — `event_loop.rs` calls this on `NetEvent::ServerConnected`
/// (see this module's own doc for why).
pub fn close_if_open(cx: &mut App) {
    ServerListWindowState::close(cx);
}

/// The window, if it is open.
pub(crate) fn window(cx: &mut App) -> Option<gpui::WindowHandle<Root>> {
    ServerListWindowState::handle(cx)
}

struct ServerListWindow {
    net_bridge: Rc<NetworkBridge>,
    last_error: Option<String>,
    /// The favorites that wait for the Keychain to be removed.
    removing: BTreeSet<String>,
    /// The servers being asked, and what they answered last. A server not in `answers` did not have the time yet.
    watched: BTreeSet<ServerAddress>,
    answers: HashMap<ServerAddress, ServerStatus>,
    /// Ends the asking when dropped.
    _watch: Option<Task<()>>,
    /// UX-03 (STEP 9.5): re-renders on connection status changes (Connecting… row, inline failure), and when a
    /// favorite is saved.
    _subscriptions: Vec<gpui::Subscription>,
}

impl ServerListWindow {
    fn new(net_bridge: Rc<NetworkBridge>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings_changed = cx.observe_global::<SettingsStore>(|this, cx| {
            this.watch_servers(cx);
            cx.notify();
        });
        let mut this = Self {
            net_bridge,
            last_error: None,
            removing: BTreeSet::new(),
            watched: BTreeSet::new(),
            answers: HashMap::new(),
            _watch: None,
            _subscriptions: vec![connection_status::observe(cx), settings_changed],
        };
        this.watch_servers(cx);
        this
    }

    /// Asks the servers that the settings say to ask, if they are not the ones being asked already.
    fn watch_servers(&mut self, cx: &mut Context<Self>) {
        let servers = servers_to_ask(cx.global::<SettingsStore>().settings());
        if servers == self.watched {
            return;
        }
        self.answers.retain(|server, _| servers.contains(server));
        self._watch = (!servers.is_empty()).then(|| {
            let answers = self.net_bridge.watch_servers(servers.iter().cloned().collect());
            cx.spawn(async move |this, cx| {
                while let Ok((server, status)) = answers.recv().await {
                    let shown = this.update(cx, |this, cx| {
                        this.answers.insert(server, status);
                        cx.notify();
                    });
                    if shown.is_err() {
                        break;
                    }
                }
            })
        });
        self.watched = servers;
    }
}

/// UX-03: the row then shows "Connecting…" with a Cancel button until the attempt ends; a failure is shown at the
/// top of this window (where Connect was clicked), not only in the main chat log.
fn connect_to(list: &Entity<ServerListWindow>, id: String, cx: &mut App) {
    let net_bridge = list.update(cx, |this, cx| {
        this.last_error = None;
        cx.notify();
        this.net_bridge.clone()
    });
    let list = list.downgrade();
    connecting::connect(Destination::Saved(id), &net_bridge, cx, move |started, cx| {
        // The window may be closed by now; the status tells the main one.
        let _ = list.update(cx, |this, cx| {
            this.last_error = started.err();
            cx.notify();
        });
    });
}

fn remove(list: &Entity<ServerListWindow>, id: String, cx: &mut App) {
    list.update(cx, |this, cx| {
        this.removing.insert(id.clone());
        cx.notify();
    });
    let list = list.downgrade();
    connecting::remove_favorite(&id.clone(), cx, move |removed, cx| {
        if let Err(e) = &removed {
            tracing::warn!("{e}");
        }
        let _ = list.update(cx, |this, cx| {
            this.removing.remove(&id);
            this.last_error = removed.err();
            cx.notify();
        });
    });
}

/// The saved servers, unless the user does not want to show them their address. With Force TCP mode nothing is sent
/// through UDP.
fn servers_to_ask(settings: &Settings) -> BTreeSet<ServerAddress> {
    let favorites = settings.favorites.iter().filter(|_| settings.ping_saved_servers && !settings.force_tcp);
    favorites.map(|favorite| (favorite.host.clone(), favorite.port)).collect()
}

impl Render for ServerListWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let net_bridge = self.net_bridge.clone();

        let mut sorted = cx.global::<SettingsStore>().settings().favorites.clone();
        sorted.sort_by_key(|f| f.name.to_lowercase());
        let status = connection_status::current(cx);

        v_flex()
            .size_full()
            .child(TitleBar::new().child(div().text_sm().child("Server List")))
            .child(
                v_flex()
                    .flex_1()
                    .overflow_hidden()
                    .p_3()
                    .gap_3()
                    .when_some(self.last_error.clone().or_else(|| connect_failure_message(&status)), |this, error| {
                        this.child(inline_error(error, cx))
                    })
                    .child(
                        v_flex()
                            .id("favorites-list")
                            .flex_1()
                            .overflow_y_scroll()
                            .gap_2()
                            .children(sorted.into_iter().map(|favorite| {
                                let connecting = status.is_connecting_to(&favorite.id);
                                let answer = self.answers.get(&(favorite.host.clone(), favorite.port)).copied();
                                let removing = self.removing.contains(&favorite.id);
                                favorite_row(favorite, answer, connecting, removing, entity.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new("add-favorite").label("Add Favorite...").on_click(move |_, window, cx| {
                            open_favorite_dialog(FavoriteDialog::Add, net_bridge.clone(), window, cx);
                        }),
                    ),
            )
    }
}

/// The failure of the last attempt started from this window, as one line for the top of the window (UX-03).
/// A connection that was up and later lost is not shown here: this window is about connecting.
fn connect_failure_message(status: &connection_status::ConnectionStatus) -> Option<String> {
    match status.shown_phase() {
        connection_status::Phase::ConnectFailed { reason } => {
            let server = status.target.as_ref().map_or("the server", |t| t.server.name.as_str());
            Some(format!("Couldn't connect to {server}: {reason}"))
        }
        _ => None,
    }
}

/// An error line with an alert icon, in the normal text colour (the icon carries the colour; review F12).
fn inline_error(message: String, cx: &App) -> impl IntoElement {
    h_flex()
        .id("server-list-error")
        .debug_selector(|| "server-list-error".to_string())
        .gap_2()
        .items_start()
        .text_sm()
        .child(gpui_component::Icon::new(gpui_component::IconName::TriangleAlert).text_color(crate::ui::colors::status_icon(cx.theme().danger, cx)))
        .child(div().flex_1().min_w_0().text_color(cx.theme().foreground).child(message))
}

fn favorite_row(favorite: Favorite, answer: Option<ServerStatus>, connecting: bool, removing: bool, entity: Entity<ServerListWindow>, cx: &App) -> impl IntoElement {
    let id_for_remove = favorite.id.clone();
    let favorite_for_edit = favorite.clone();
    let entity_for_connect = entity.clone();
    let entity_for_remove = entity.clone();
    let name = favorite.name.clone();

    h_flex()
        .gap_2()
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap_0p5()
                .child(div().truncate().child(favorite.name.clone()))
                .child(
                    h_flex()
                        .gap_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        // The icon of the "Servers" page in the settings.
                        .child(h_flex().gap_1().child(Icon::new(IconName::Globe).xsmall()).child(format!("{}:{}", favorite.host, favorite.port)))
                        .children(answer.map(|answer| server_status(&favorite.id, answer))),
                ),
        )
        .child(
            h_flex()
                .flex_none()
                .gap_1()
                .when(connecting, |this| {
                    // UX-03: while this favorite's attempt runs, the row says so and offers only Cancel.
                    let entity_for_cancel = entity.clone();
                    this.child(
                        Button::new(format!("connecting-{}", favorite_for_edit.id))
                            .small()
                            .primary()
                            .loading(true)
                            .label("Connecting…")
                            .disabled(true),
                    )
                    .child(Button::new(format!("cancel-{}", favorite_for_edit.id)).small().label("Cancel").on_click(move |_, _, cx| {
                        let net_bridge = entity_for_cancel.read(cx).net_bridge.clone();
                        connecting::cancel(&net_bridge, cx);
                    }))
                })
                .when(!connecting, |this| {
                    this.child(Button::new(format!("connect-{}", favorite.id)).small().primary().label("Connect").disabled(removing).on_click(move |_, _, cx| {
                        connect_to(&entity_for_connect, favorite.id.clone(), cx);
                    }))
                    .child(Button::new(format!("edit-{}", favorite_for_edit.id)).small().label("Edit").disabled(removing).on_click(move |_, window, cx| {
                        let net_bridge = entity.read(cx).net_bridge.clone();
                        open_favorite_dialog(FavoriteDialog::Edit(favorite_for_edit.clone()), net_bridge, window, cx);
                    }))
                    .child(Button::new(format!("remove-{id_for_remove}")).small().danger().label("Remove").loading(removing).disabled(removing).on_click(move |_, window, cx| {
                        let id_for_remove = id_for_remove.clone();
                        let name = name.clone();
                        let entity_for_remove = entity_for_remove.clone();
                        window.open_alert_dialog(cx, move |alert, _, _| {
                            alert
                                .title("Remove favorite?")
                                .description(format!("This removes '{name}' and its saved password, if any. This cannot be undone."))
                                .show_cancel(true)
                                .on_ok({
                                    let id_for_remove = id_for_remove.clone();
                                    let entity_for_remove = entity_for_remove.clone();
                                    move |_, _, cx| {
                                        remove(&entity_for_remove, id_for_remove.clone(), cx);
                                        true
                                    }
                                })
                        });
                    }))
                }),
        )
}

/// Users and latency. A server that does not answer shows a mark that explains itself.
fn server_status(id: &str, status: ServerStatus) -> AnyElement {
    let item = |name: &str, icon: Icon, text: Option<String>, tooltip: &'static str| {
        h_flex()
            .id(SharedString::from(format!("{name}-{id}")))
            .gap_1()
            .child(icon.xsmall())
            .children(text)
            .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
    };
    let vendored = |name: &str| Icon::empty().path(format!("icons/rumble/{name}.svg"));
    match status {
        ServerStatus::Answered { users, max_users, latency } => h_flex()
            .gap_3()
            .child(item("users", vendored("users"), Some(format!("{users} of {max_users}")), "Users connected"))
            .child(item("latency", vendored("timer"), Some(latency_text(latency)), "Latency"))
            .into_any_element(),
        ServerStatus::Silent => {
            let explanation = "No answer. The server may be offline, or set not to answer.";
            item("silent", vendored("wifi-off"), None, explanation).into_any_element()
        }
    }
}

fn latency_text(latency: Duration) -> String {
    match latency.as_millis() {
        0 => "under 1 ms".to_string(),
        milliseconds => format!("{milliseconds} ms"),
    }
}

const DEFAULT_MUMBLE_PORT: u16 = 64738;

/// What the form knows of the password that is saved.
enum SavedPassword {
    /// `None` if there is none.
    Known(Option<Zeroizing<String>>),
    /// The Keychain has not answered yet.
    Reading,
    /// It exists and could not be read: an empty field does not mean that it should go.
    Unreadable,
}

/// What a submitted form waits for.
enum Work {
    Saving(Withdrawal),
    /// Over when the connection status does not know this attempt any more.
    Connecting(Preparation),
}

/// The add/edit favorite dialog's own state — a proper `Render` entity (not a bare closure) so its
/// `Input` fields and the identity-picker row list can update themselves independently of the dialog's
/// own re-render, same reasoning as `ui::keystroke_capture::KeystrokeCapture`/`ui::vu_meter::VuMeter`.
struct FavoriteForm {
    /// The favorite being edited.
    id: Option<String>,
    identities: Vec<StoredIdentity>,
    selected_identity: Option<PathBuf>,
    url: Option<String>,
    /// A `mumble://` link found on the clipboard when this dialog opened (add only, never for edit) —
    /// mirrors the original client's own `ConnectDialogEdit::updateFromClipboard`. Always starts `None`
    /// — see `open_favorite_dialog`'s own doc for why the actual clipboard read happens *after*
    /// construction, asynchronously, rather than here. `None` again once filled or discarded.
    clipboard_notice: Option<servers::ParsedFavoriteUrl>,
    name_input: Entity<InputState>,
    host_input: Entity<InputState>,
    port_input: Entity<InputState>,
    username_input: Entity<InputState>,
    password_input: Entity<InputState>,
    saved_password: SavedPassword,
    dialog: Option<OpenDialog>,
    work: Option<Work>,
    _status: gpui::Subscription,
    /// STEP 9.5 (review F15): why the last Add/Save was refused, shown under the field it is about.
    error: Option<FormError>,
}

/// The form field a validation message belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormField {
    Host,
    Port,
    /// No field in particular.
    Whole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FormError {
    field: FormField,
    message: SharedString,
}

/// Validates the favorite form's name, host and port (STEP 9.5, review F15). An empty or invalid host used
/// to be saved and a mistyped port silently became 64738, so the user found out only when connecting.
/// Host is required; an empty port means the default; a name left empty falls back to the host.
fn validate_favorite(name: &str, host: &str, port: &str) -> Result<(String, String, u16), FormError> {
    let host = host.trim();
    if host.is_empty() {
        return Err(FormError { field: FormField::Host, message: "Enter the server's address, for example mumble.example.org.".into() });
    }
    if host.contains(char::is_whitespace) {
        return Err(FormError { field: FormField::Host, message: "The address can't contain spaces.".into() });
    }
    let port = match port.trim() {
        "" => DEFAULT_MUMBLE_PORT,
        text => match text.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => return Err(FormError { field: FormField::Port, message: "Enter a port from 1 to 65535 (Mumble's default is 64738).".into() }),
        },
    };
    let name = match name.trim() {
        "" => host.to_string(),
        name => name.to_string(),
    };
    Ok((name, host.to_string(), port))
}

/// What the empty password field says.
fn password_placeholder(saved: &SavedPassword) -> &'static str {
    if matches!(saved, SavedPassword::Reading) { "Waiting for the system Keychain" } else { "Password (optional)" }
}

impl FavoriteForm {
    /// `initial` fills the fields; `None` for an empty form.
    fn new(identities: Vec<StoredIdentity>, initial: Option<NewFavorite>, saved_password: SavedPassword, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let host_input = cx.new(|cx| InputState::new(window, cx).placeholder("Host"));
        let port_input = cx.new(|cx| InputState::new(window, cx).placeholder("Port"));
        let username_input = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let password_input = cx.new(|cx| InputState::new(window, cx).placeholder(password_placeholder(&saved_password)).masked(true));

        if let Some(initial) = &initial {
            name_input.update(cx, |i, cx| i.set_value(SharedString::from(initial.name.clone()), window, cx));
            host_input.update(cx, |i, cx| i.set_value(SharedString::from(initial.host.clone()), window, cx));
            username_input.update(cx, |i, cx| i.set_value(SharedString::from(initial.username.clone()), window, cx));
            if let Some(password) = &initial.password {
                password_input.update(cx, |i, cx| i.set_value(SharedString::from(password.to_string()), window, cx));
            }
        }
        port_input.update(cx, |i, cx| {
            i.set_value(SharedString::from(initial.as_ref().map(|f| f.port).unwrap_or(DEFAULT_MUMBLE_PORT).to_string()), window, cx)
        });
        Self {
            identities,
            id: initial.as_ref().and_then(|f| f.id.clone()),
            selected_identity: initial.as_ref().and_then(|f| f.identity_path.clone()),
            url: initial.and_then(|f| f.url),
            clipboard_notice: None,
            name_input,
            host_input,
            port_input,
            username_input,
            password_input,
            saved_password,
            dialog: None,
            work: None,
            _status: connection_status::observe(cx),
            error: None,
        }
    }

    fn values(&self, cx: &App) -> Result<NewFavorite, FormError> {
        let (name, host, port) = validate_favorite(
            &self.name_input.read(cx).value(),
            &self.host_input.read(cx).value(),
            &self.port_input.read(cx).value(),
        )?;
        let password = Zeroizing::new(self.password_input.read(cx).value().to_string());
        Ok(NewFavorite {
            id: self.id.clone(),
            name,
            host,
            port,
            username: self.username_input.read(cx).value().to_string(),
            password: (!password.is_empty()).then_some(password),
            url: self.url.clone(),
            identity_path: self.selected_identity.clone(),
        })
    }

    /// What saving `server`, from this form, does with the saved password. One that the user did not touch stays: it may have
    /// changed meanwhile, and there is no need to ask the Keychain.
    fn password_change(&self, server: &NewFavorite) -> PasswordChange {
        let untouched = match &self.saved_password {
            SavedPassword::Known(password) => server.id.is_some() && *password == server.password,
            SavedPassword::Reading => true,
            SavedPassword::Unreadable => server.password.is_none(),
        };
        if untouched { PasswordChange::Keep } else { PasswordChange::Replace }
    }

    /// The Keychain answered.
    fn password_read(&mut self, saved: SavedPassword, window: &mut Window, cx: &mut Context<Self>) {
        self.password_input.update(cx, |input, cx| {
            input.set_placeholder(password_placeholder(&saved), window, cx);
            if let SavedPassword::Known(Some(password)) = &saved {
                input.set_value(SharedString::from(password.to_string()), window, cx);
            }
        });
        self.saved_password = saved;
        cx.notify();
    }

    fn is_saving(&self) -> bool {
        matches!(self.work, Some(Work::Saving(_)))
    }

    fn is_connecting(&self, cx: &App) -> bool {
        matches!(self.work, Some(Work::Connecting(preparation)) if connection_status::current(cx).is_preparing(preparation))
    }

    /// The server in the form, if it is valid and nothing is being done with it already. An invalid form says what to fix
    /// (STEP 9.5, F15).
    fn submitted(form: &Entity<Self>, cx: &mut App) -> Option<NewFavorite> {
        if form.read(cx).is_saving() || form.read(cx).is_connecting(cx) {
            return None;
        }
        let server = form.read(cx).values(cx);
        form.update(cx, |form, cx| {
            cx.notify();
            match server {
                Ok(server) => {
                    form.error = None;
                    Some(server)
                }
                Err(error) => {
                    form.error = Some(error);
                    None
                }
            }
        })
    }

    /// What was asked in the form is done, and it closes, or it says why not.
    fn finished(form: &WeakEntity<Self>, result: Result<(), String>, cx: &mut App) {
        let Some(form) = form.upgrade() else {
            if let Err(e) = result {
                tracing::warn!("after the dialog of a server was closed: {e}");
            }
            return;
        };
        form.update(cx, |form, cx| {
            form.work = None;
            match (result, form.dialog) {
                (Ok(()), Some(dialog)) => dialog.close(cx),
                (Ok(()), None) => {}
                (Err(message), _) => form.error = Some(FormError { field: FormField::Whole, message: message.into() }),
            }
            cx.notify();
        });
    }

    /// Saves the server. `kept` is the server the user is connected to, if it is about that one.
    fn save(form: &Entity<Self>, kept: Option<Rc<NewFavorite>>, cx: &mut App) {
        let Some(server) = Self::submitted(form, cx) else { return };
        let password = form.read(cx).password_change(&server);
        let tokens = kept.as_ref().and_then(|_| connection_status::current(cx).target).map(|target| target.tokens).filter(|tokens| !tokens.is_empty());
        let withdrawal = Withdrawal::default();
        form.update(cx, |form, _| form.work = Some(Work::Saving(withdrawal.clone())));
        let weak = form.downgrade();
        let change = Change::Save { server, password, tokens: tokens.clone() };
        connecting::change_favorite(change, withdrawal, cx, move |saved, cx| {
            if let (Ok(favorite), Some(kept)) = (&saved, kept) {
                connecting::now_saved_as(favorite, &kept, &tokens.unwrap_or_default(), cx);
            }
            Self::finished(&weak, saved.map(|_| ()), cx);
        });
    }

    /// Connects without saving the server.
    fn connect(form: &Entity<Self>, net_bridge: &Rc<NetworkBridge>, cx: &mut App) {
        let Some(server) = Self::submitted(form, cx) else { return };
        let password = server.password.clone();
        let weak = form.downgrade();
        let destination = Destination::Entered(ConnectTarget::new(server), password);
        let preparation = connecting::connect(destination, net_bridge, cx, move |started, cx| Self::finished(&weak, started, cx));
        if let Some(preparation) = preparation {
            form.update(cx, |form, _| form.work = Some(Work::Connecting(preparation)));
        }
    }

    /// The user closes the dialog: what it waits for is not wanted any more.
    fn give_up(form: &Entity<Self>, cx: &mut App) {
        if form.read(cx).is_connecting(cx) {
            connection_status::stop_preparing(cx);
        }
        if let Some(Work::Saving(withdrawal)) = &form.read(cx).work {
            withdrawal.withdraw();
        }
    }

    /// The validation message for `field`, if the last Add/Save was refused because of it.
    fn field_error(&self, field: FormField, cx: &App) -> Option<impl IntoElement> {
        let error = self.error.as_ref().filter(|e| e.field == field)?;
        Some(
            div()
                .id(match field {
                    FormField::Host => "favorite-host-error",
                    FormField::Port => "favorite-port-error",
                    FormField::Whole => "favorite-error",
                })
                .text_sm()
                .text_color(crate::ui::colors::status_text(cx.theme().danger, cx))
                .child(error.message.clone()),
        )
    }
}

impl Render for FavoriteForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();

        // Fix (found live-testing right after the dialog-layer fix): `gpui_component::dialog::Dialog`
        // sizes its card to its content's own intrinsic height — it never clamps against the window's
        // viewport (confirmed reading `Dialog::render`'s vendored source: no `.max_h`/height cap exists
        // on `Dialog` itself, only `.w`/`.max_w`), so with enough fields (Name/Host/Port/Username/
        // Password/Identity picker) the card simply grows past the bottom of a modest-sized window with
        // no way to reach what's cut off — the window itself isn't part of this element's layout, so
        // resizing/scrolling the window doesn't move the dialog's own overlay. Capped and made
        // scrollable here instead, independent of window size: `.max_h` bounds the form's own box, so
        // `Dialog`'s own child wrapper (which *does* have `.overflow_y_scrollbar()` already, but never
        // engaged before because nothing above it was ever actually shorter than its content) now has
        // real overflow to scroll.
        let mut form = v_flex().id("favorite-form").max_h(px(360.0)).overflow_y_scroll().gap_3();

        if let Some(parsed) = self.clipboard_notice.clone() {
            let entity_for_fill = entity.clone();
            let entity_for_discard = entity.clone();
            form = form.child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(div().text_sm().child(format!("You have a Mumble link on your clipboard for {}:{}.", parsed.host, parsed.port)))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("fill-from-clipboard").small().primary().label("Fill").on_click({
                                let parsed = parsed.clone();
                                move |_, window, cx| {
                                    let parsed = parsed.clone();
                                    entity_for_fill.update(cx, |this, cx| {
                                        this.host_input.update(cx, |i, cx| i.set_value(SharedString::from(parsed.host.clone()), window, cx));
                                        this.port_input.update(cx, |i, cx| i.set_value(SharedString::from(parsed.port.to_string()), window, cx));
                                        if let Some(username) = &parsed.username {
                                            this.username_input.update(cx, |i, cx| i.set_value(SharedString::from(username.clone()), window, cx));
                                        }
                                        if let Some(password) = &parsed.password {
                                            this.password_input.update(cx, |i, cx| i.set_value(SharedString::from(password.to_string()), window, cx));
                                        }
                                        if let Some(name) = &parsed.name {
                                            this.name_input.update(cx, |i, cx| i.set_value(SharedString::from(name.clone()), window, cx));
                                        }
                                        this.url = parsed.url.clone();
                                        this.clipboard_notice = None;
                                        cx.notify();
                                    });
                                }
                            }))
                            .child(Button::new("discard-clipboard").small().label("Discard").on_click(move |_, _, cx| {
                                entity_for_discard.update(cx, |this, cx| {
                                    this.clipboard_notice = None;
                                    cx.notify();
                                });
                            })),
                    ),
            );
        }

        let reading = matches!(self.saved_password, SavedPassword::Reading);
        form = form
            .child(v_flex().gap_1().child(div().text_sm().child("Name")).child(Input::new(&self.name_input)))
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().child("Host"))
                    .child(Input::new(&self.host_input))
                    .children(self.field_error(FormField::Host, cx)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().child("Port"))
                    .child(Input::new(&self.port_input))
                    .children(self.field_error(FormField::Port, cx)),
            )
            .child(v_flex().gap_1().child(div().text_sm().child("Username")).child(Input::new(&self.username_input)))
            // UX-05 (STEP 9.5): GPUI Kit's own eye toggle, named "Show password"/"Hide password".
            .child(v_flex().gap_1().child(div().text_sm().child("Password")).child(Input::new(&self.password_input).mask_toggle().disabled(reading)).map(
                |this| match self.saved_password {
                    SavedPassword::Known(_) | SavedPassword::Reading => this,
                    SavedPassword::Unreadable => {
                        let warning = "The saved password cannot be read from the system Keychain. It stays saved unless you enter another one.";
                        this.child(div().text_sm().text_color(crate::ui::colors::status_text(cx.theme().danger, cx)).child(warning))
                    }
                },
            ));

        let choose = move |path: Option<PathBuf>, cx: &mut App| {
            entity.update(cx, |form, cx| {
                form.selected_identity = path;
                cx.notify();
            });
        };
        form.child(connecting::identity_picker(&self.identities, self.selected_identity.as_ref(), choose, cx)).children(self.field_error(FormField::Whole, cx))
    }
}

/// What the favorite dialog is opened for.
pub(crate) enum FavoriteDialog {
    Add,
    Edit(Favorite),
    /// Saves the server the user is connected to.
    Keep(Rc<NewFavorite>),
}

pub(crate) fn open_favorite_dialog(purpose: FavoriteDialog, net_bridge: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    open_favorite_form(purpose, net_bridge, window, cx);
}

fn open_favorite_form(purpose: FavoriteDialog, net_bridge: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) -> Entity<FavoriteForm> {
    // Listed fresh every time: an identity may have been created since the window opened.
    let identities = connecting::list_identities(cx);
    let (title, save_label) = match &purpose {
        FavoriteDialog::Edit(_) => ("Edit favorite", "Save"),
        FavoriteDialog::Add | FavoriteDialog::Keep(_) => ("Add favorite", "Add"),
    };
    // An empty form can also connect without saving, and looks for a link on the clipboard.
    let is_new = matches!(purpose, FavoriteDialog::Add);
    let mut kept = None;
    let mut saved_password = SavedPassword::Known(None);
    let mut to_read = None;
    let initial = match purpose {
        FavoriteDialog::Add => None,
        FavoriteDialog::Edit(favorite) => {
            let password = match &favorite.password {
                SavedSecret::None => None,
                SavedSecret::Plaintext(password) => Some(Zeroizing::new(password.clone())),
                SavedSecret::Keychain => {
                    to_read = Some(favorite.id.clone());
                    None
                }
            };
            saved_password = if to_read.is_some() { SavedPassword::Reading } else { SavedPassword::Known(password.clone()) };
            Some(favorite.with_password(password))
        }
        FavoriteDialog::Keep(server) => {
            kept = Some(server.clone());
            Some(NewFavorite::clone(&server))
        }
    };
    let form = cx.new(|cx| FavoriteForm::new(identities, initial, saved_password, window, cx));
    if let Some(id) = to_read {
        read_password(id, form.downgrade(), window.window_handle(), cx);
    }

    // STEP 8 fix: the clipboard check used to run synchronously inside `FavoriteForm::new`, i.e. before
    // "Add Favorite..." could open the dialog at all. `gpui_linux`'s Wayland clipboard read
    // (`gpui_linux::linux::wayland::clipboard::Clipboard::read`) blocks on a raw pipe read with up to a
    // 4-second timeout (`PIPE_READ_TIMEOUT`) whenever there's an active clipboard offer — the common
    // case on a real desktop, not an edge case. That made the whole single-threaded UI freeze for up to
    // 4 seconds with nothing on screen yet every time this button was clicked, indistinguishable from
    // the button simply not working. Deferred here instead: the dialog opens and paints immediately,
    // and the clipboard notice (if any) appears a moment later once the read actually completes.
    if is_new {
        let form_for_clipboard = form.clone();
        cx.spawn(async move |cx| {
            // The `timer` await guarantees this task doesn't touch the clipboard on its first poll (which
            // can run inline before this function even returns) — only on a later tick, once the dialog
            // has already had a chance to render.
            cx.background_executor().timer(std::time::Duration::from_millis(0)).await;
            let parsed = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()).and_then(|text| servers::parse_mumble_url(&text)));
            let Some(parsed) = parsed else { return };
            form_for_clipboard.update(cx, |this, cx| {
                this.clipboard_notice = Some(parsed);
                cx.notify();
            });
        })
        .detach();
    }

    // An `AlertDialog` with buttons of its own, which show what the form waits for.
    let id = window.open_alert_dialog(cx, {
        let form = form.clone();
        move |alert, _window, cx| {
            let (saving, connecting) = (form.read(cx).is_saving(), form.read(cx).is_connecting(cx));
            let busy = saving || connecting;
            let (cancelled, closed) = (form.clone(), form.clone());
            let save = {
                let (form, kept) = (form.clone(), kept.clone());
                move |cx: &mut App| FavoriteForm::save(&form, kept.clone(), cx)
            };
            let save_by_key = save.clone();
            let connect = is_new.then(|| {
                let (form, net_bridge) = (form.clone(), net_bridge.clone());
                Button::new("connect-once")
                    .label("Connect")
                    .tooltip("Connects without saving the server")
                    .loading(connecting)
                    .disabled(busy)
                    .on_click(move |_, _, cx| FavoriteForm::connect(&form, &net_bridge, cx))
            });
            alert
                .title(title)
                .close_button(true)
                .child(form.clone())
                .footer(
                    DialogFooter::new()
                        .child(Button::new("cancel").label("Cancel").on_click(move |_, window, cx| {
                            FavoriteForm::give_up(&cancelled, cx);
                            window.close_dialog(cx);
                        }))
                        .children(connect)
                        .child(Button::new("save").primary().label(save_label).loading(saving).disabled(busy).on_click(move |_, _, cx| save(cx))),
                )
                .on_ok(move |_, _window, cx| {
                    save_by_key(cx);
                    false
                })
                .on_cancel(move |_, _window, cx| {
                    FavoriteForm::give_up(&closed, cx);
                    true
                })
        }
    });
    form.update(cx, |form, _| form.dialog = Some(OpenDialog { window: window.window_handle(), id }));
    form
}

/// Asks the Keychain for the saved password of the favorite `id`, for a form that is open.
fn read_password(id: String, form: WeakEntity<FavoriteForm>, window: AnyWindowHandle, cx: &mut App) {
    keychain::take_turn(cx, async move |turn, cx| {
        let wanted = cx.update(|cx| {
            form.upgrade()?;
            let favorite = connecting::saved_server(Some(&id), cx).cloned()?;
            Some((favorite, keychain::favorites_store(cx)))
        });
        let Some((favorite, store)) = wanted else { return };
        let saved = match turn.call(move || store.resolve_password(&favorite)).await {
            Ok(password) => SavedPassword::Known(password),
            Err(e) => {
                tracing::warn!("failed to resolve saved password while opening the edit dialog: {e}");
                SavedPassword::Unreadable
            }
        };
        // The dialog or its window may be closed by now.
        let _ = window.update(cx, |_, window, cx| form.update(cx, |form, cx| form.password_read(saved, window, cx)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::connecting::tests::{listed, password_id, Setup};
    use gpui::{TestAppContext, WindowHandle};

    #[test]
    fn only_saved_servers_are_asked_and_only_if_wanted() {
        let favorite = |id: &str| Favorite {
            id: id.into(),
            name: id.into(),
            host: "h.example".into(),
            port: 64738,
            username: "me".into(),
            password: SavedSecret::None,
            url: None,
            identity_path: None,
            tokens: SavedSecret::None,
        };
        let settings = Settings { favorites: vec![favorite("a"), favorite("b")], ..Default::default() };
        assert_eq!(servers_to_ask(&settings).len(), 1, "one server, asked once");
        assert!(servers_to_ask(&Settings { force_tcp: true, ..settings.clone() }).is_empty());
        assert!(servers_to_ask(&Settings { ping_saved_servers: false, ..settings }).is_empty());
    }

    #[test]
    fn a_favorite_needs_a_host_and_a_valid_port() {
        assert_eq!(validate_favorite("Home", "  ", "64738").unwrap_err().field, FormField::Host);
        assert_eq!(validate_favorite("Home", "my host", "64738").unwrap_err().field, FormField::Host);
        for port in ["abc", "0", "70000", "-1"] {
            assert_eq!(validate_favorite("Home", "example.org", port).unwrap_err().field, FormField::Port, "{port}");
        }
    }

    #[test]
    fn an_empty_port_means_the_default_and_an_empty_name_falls_back_to_the_host() {
        assert_eq!(
            validate_favorite("", " example.org ", "").unwrap(),
            ("example.org".to_string(), "example.org".to_string(), DEFAULT_MUMBLE_PORT)
        );
        assert_eq!(validate_favorite("Home", "example.org", " 1234 ").unwrap(), ("Home".to_string(), "example.org".to_string(), 1234));
    }

    /// The dialog to edit `favorite`, in a window of its own.
    fn edit(favorite: &Favorite, setup: &Setup, cx: &mut TestAppContext) -> (Entity<FavoriteForm>, WindowHandle<Root>) {
        cx.update(gpui_component::init);
        let window = cx.add_window(|window, cx| {
            let content = cx.new(|_| gpui::Empty);
            Root::new(content, window, cx)
        });
        let purpose = FavoriteDialog::Edit(favorite.clone());
        // Not through the handle, which would keep `Root`, that opens the dialog, from being used.
        let form = AnyWindowHandle::from(window).update(cx, |_, window, cx| open_favorite_form(purpose, setup.net.clone(), window, cx)).unwrap();
        cx.run_until_parked();
        (form, window)
    }

    fn is_open(window: WindowHandle<Root>, cx: &mut TestAppContext) -> bool {
        AnyWindowHandle::from(window).update(cx, |_, window, cx| window.has_active_dialog(cx)).unwrap()
    }

    fn password(form: &Entity<FavoriteForm>, cx: &mut TestAppContext) -> String {
        cx.update(|cx| form.read(cx).password_input.read(cx).value().to_string())
    }

    fn rename(form: &Entity<FavoriteForm>, window: WindowHandle<Root>, cx: &mut TestAppContext) {
        let name = cx.update(|cx| form.read(cx).name_input.clone());
        AnyWindowHandle::from(window).update(cx, |_, window, cx| name.update(cx, |name, cx| name.set_value("Renamed", window, cx))).unwrap();
        cx.update(|cx| FavoriteForm::save(form, None, cx));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_edit_dialog_opens_before_the_keychain_answers(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let (form, window) = edit(&saved, &setup, cx);
        assert!(is_open(window, cx) && password(&form, cx).is_empty());
        cx.update(|cx| assert!(matches!(form.read(cx).saved_password, SavedPassword::Reading)));

        // Saved before the answer: the password stays, and the dialog waits.
        rename(&form, window, cx);
        assert!(is_open(window, cx) && cx.update(|cx| form.read(cx).is_saving()));
        setup.calls.answer_all(cx);
        assert!(!is_open(window, cx));
        assert_eq!(listed(cx)[0].name, "Renamed");
        assert_eq!(setup.secrets.peek(&password_id(&saved)).as_deref(), Some(b"old".as_slice()));

        let (form, _) = edit(&saved, &setup, cx);
        setup.calls.answer_all(cx);
        assert_eq!(password(&form, cx), "old");
    }

    #[gpui::test]
    fn a_form_that_could_not_be_saved_stays_open_and_says_why(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let (form, window) = edit(&saved, &setup, cx);
        setup.block_settings();
        rename(&form, window, cx);
        setup.calls.answer_all(cx);
        assert!(is_open(window, cx));
        cx.update(|cx| assert!(form.read(cx).error.is_some() && !form.read(cx).is_saving()));
        assert_eq!(listed(cx), [saved]);
    }

    /// Closing the window while the server is being saved does not stop it; Cancel does.
    #[gpui::test]
    fn a_server_is_saved_without_its_window_unless_cancelled(cx: &mut TestAppContext) {
        let setup = Setup::new(cx);
        let saved = setup.saved("Home", cx);
        let (form, window) = edit(&saved, &setup, cx);
        rename(&form, window, cx);
        cx.update(|cx| FavoriteForm::give_up(&form, cx));
        setup.calls.answer_all(cx);
        assert_eq!(listed(cx)[0].name, "Home");

        let (form, window) = edit(&saved, &setup, cx);
        rename(&form, window, cx);
        AnyWindowHandle::from(window).update(cx, |_, window, _| window.remove_window()).unwrap();
        drop(form);
        setup.calls.answer_all(cx);
        assert_eq!(listed(cx)[0].name, "Renamed");
    }
}
