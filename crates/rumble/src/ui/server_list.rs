//! Server List window (PLAN.md STEP 8): saved servers, an add/edit dialog, and the connect/disconnect
//! entry points `net::NetworkBridge::connect`/`disconnect` had been waiting on since STEP 2. Singleton
//! window, same `WindowHandle<Root>`-in-a-`Global` pattern as `ui::settings` (`ServerListWindowState`
//! below) — opened both automatically alongside the main window (`main.rs`, mirroring the original
//! client's own unconditional `mw->on_qaServerConnect_triggered(true)` call in `main.cpp` right after the
//! main window appears, so connecting never costs an extra click) and manually from the "Server" menu's
//! "Connect..." item (`ui::app_menu`). Closes itself once `main.rs`'s event loop sees
//! `NetEvent::ServerConnected` ([`close_if_open`]), mirroring the original client's own
//! `ConnectDialog::accept()`, which closes the dialog the moment a connection succeeds.
//!
//! No Bonjour/zeroconf, no public server list, no ping — PLAN.md's STEP 8 scope is deliberately just the
//! favorites the original keeps in its `ConnectDialog`'s "Favorite" tree, minus everything else that
//! tree also shows.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, size, App, Bounds, Context, Entity, Global, IntoElement, Render, SharedString, Styled, Window, WindowBounds,
    WindowDecorations, WindowHandle, WindowOptions,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Input, InputState};
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, Root, Selectable, Sizable, TitleBar, WindowExt};

use crate::identity::{IdentityStore, StoredIdentity};
use crate::net::{ConnectParams, NetworkBridge};
use crate::servers::{self, Favorite, FavoritesStore};
use crate::state::SettingsStore;
use crate::ui::connection_status::{self, ConnectTarget};

#[derive(Default)]
struct ServerListWindowState {
    handle: Option<WindowHandle<Root>>,
}

impl Global for ServerListWindowState {}

/// Opens the Server List window, or brings it to the front if already open.
pub fn open(net_bridge: Rc<NetworkBridge>, cx: &mut App) {
    if let Some(handle) = cx.default_global::<ServerListWindowState>().handle {
        if handle.update(cx, |_, window, _cx| window.activate_window()).is_ok() {
            return;
        }
        cx.default_global::<ServerListWindowState>().handle = None;
    }

    // 480px tall used to leave the add/edit dialog's own content cut off against the window's bottom
    // edge with no way to reach the rest (see `FavoriteForm`'s own doc for the real fix: the form now
    // scrolls internally regardless of window size) — taller by default so that rarely matters in
    // practice; the window is still resizable (`WindowOptions::is_resizable` defaults `true`, unchanged
    // here) for anyone who wants it bigger still.
    let bounds = Bounds::centered(None, size(px(560.0), px(640.0)), cx);
    let result = cx.open_window(
        WindowOptions {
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

    if let Ok(handle) = result {
        cx.default_global::<ServerListWindowState>().handle = Some(handle);
    }
}

/// Closes the Server List window if it's open — `main.rs` calls this on `NetEvent::ServerConnected`
/// (see this module's own doc for why).
pub fn close_if_open(cx: &mut App) {
    if let Some(handle) = cx.default_global::<ServerListWindowState>().handle.take() {
        let _ = handle.update(cx, |_, window, _cx| window.remove_window());
    }
}

struct ServerListWindow {
    net_bridge: Rc<NetworkBridge>,
    favorites_store: FavoritesStore,
    favorites: Vec<Favorite>,
    identity_store: Option<IdentityStore>,
    last_error: Option<String>,
    /// UX-03 (STEP 9.5): re-renders on connection status changes (Connecting… row, inline failure).
    _subscriptions: Vec<gpui::Subscription>,
}

impl ServerListWindow {
    fn new(net_bridge: Rc<NetworkBridge>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        // STEP 8 fix: the Keychain toggle (and the migration it drives) now lives on `ui::settings`'s
        // "Servers" page, next to every other storage-location toggle — this window just needs to know
        // the currently-persisted mode to save/resolve passwords correctly, not to migrate anything
        // itself (see that page's own doc).
        let favorites_store = FavoritesStore::open();
        let use_keychain = cx.global::<SettingsStore>().settings().use_keychain_for_servers;
        favorites_store.set_use_keychain(use_keychain);
        let favorites = cx.global::<SettingsStore>().settings().favorites.clone();

        let identity_store = IdentityStore::open().ok();

        let status_subscription = connection_status::observe(cx);
        Self { net_bridge, favorites_store, favorites, identity_store, last_error: None, _subscriptions: vec![status_subscription] }
    }

    fn connect_to(&mut self, favorite: &Favorite, cx: &mut App) {
        let password = match self.favorites_store.resolve_password(favorite) {
            Ok(password) => password,
            Err(e) => {
                self.last_error = Some(format!("Unable to read the saved password: {e}"));
                return;
            }
        };

        // Fix: falls back to the globally active identity instead of connecting anonymously when this
        // favorite has no identity of its own explicitly assigned — see `Favorite::effective_identity_path`'s
        // own doc for why (the original client has no per-server identity concept at all, only one global
        // certificate). Easy to trip over otherwise (an identity created after the favorite, or just never
        // getting around to the extra picker step), silently downgrading a certificate-authenticated
        // account to anonymous instead of erroring — exactly the "Wrong certificate or password" surprise
        // this fixes.
        let active_identity_path = cx.global::<SettingsStore>().settings().active_identity_path.clone();
        let effective_identity_path = favorite.effective_identity_path(active_identity_path.as_deref());
        let identity = match &effective_identity_path {
            Some(path) => match self.identity_store.as_ref() {
                Some(store) => match store.load(path) {
                    Ok(identity) => Some(identity.client_certificate()),
                    Err(e) => {
                        self.last_error = Some(format!("Unable to load the identity to use for '{}': {e}", favorite.name));
                        return;
                    }
                },
                None => {
                    self.last_error = Some("Unable to open the identity store.".to_string());
                    return;
                }
            },
            None => None,
        };

        // WP-R02 part 2: a server remembered as having no working UDP starts its voice on the TCP tunnel.
        let udp_known_broken = cx.global::<SettingsStore>().udp_known_broken(&favorite.host, favorite.port);
        self.net_bridge.connect(ConnectParams {
            host: favorite.host.clone(),
            port: favorite.port,
            username: favorite.username.clone(),
            password: password.map(zeroize::Zeroizing::new),
            identity,
            udp_known_broken,
        });
        // UX-03: the row shows "Connecting…" with a Cancel button until the attempt ends; a failure is
        // shown at the top of this window (where Connect was clicked), not only in the main chat log.
        connection_status::begin_connecting(ConnectTarget { label: favorite.name.clone(), favorite_id: Some(favorite.id.clone()) }, cx);
        self.last_error = None;
    }

    fn remove(&mut self, id: &str, cx: &mut App) {
        if let Some(pos) = self.favorites.iter().position(|f| f.id == id) {
            let removed = self.favorites.remove(pos);
            self.favorites_store.remove(&removed);
            cx.global_mut::<SettingsStore>().set_favorites(self.favorites.clone());
        }
    }
}

impl Render for ServerListWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();

        let mut sorted = self.favorites.clone();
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
                                favorite_row(favorite, connecting, entity.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new("add-favorite").label("Add Favorite...").on_click(move |_, window, cx| {
                            open_favorite_dialog(entity.clone(), None, window, cx);
                        }),
                    ),
            )
    }
}

/// The failure of the last attempt started from this window, as one line for the top of the window (UX-03).
/// A connection that was up and later lost is not shown here: this window is about connecting.
fn connect_failure_message(status: &connection_status::ConnectionStatus) -> Option<String> {
    match &status.phase {
        connection_status::Phase::ConnectFailed { reason } => {
            let server = status.target.as_ref().map_or("the server", |t| t.label.as_str());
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

fn favorite_row(favorite: Favorite, connecting: bool, entity: Entity<ServerListWindow>, cx: &App) -> impl IntoElement {
    let id_for_connect = favorite.id.clone();
    let id_for_remove = favorite.id.clone();
    let favorite_for_edit = favorite.clone();
    let entity_for_connect = entity.clone();
    let entity_for_edit = entity.clone();
    let entity_for_remove = entity.clone();
    let name = favorite.name.clone();

    h_flex()
        .gap_2()
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .gap_0p5()
                .child(div().child(favorite.name.clone()))
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(format!("{}:{}", favorite.host, favorite.port))),
        )
        .child(
            h_flex()
                .gap_1()
                .when(connecting, |this| {
                    // UX-03: while this favorite's attempt runs, the row says so and offers Cancel instead of
                    // a second Connect.
                    let entity_for_cancel = entity.clone();
                    this.child(
                        Button::new(format!("connecting-{id_for_connect}"))
                            .small()
                            .primary()
                            .loading(true)
                            .label("Connecting…")
                            .disabled(true),
                    )
                    .child(Button::new(format!("cancel-{id_for_connect}")).small().label("Cancel").on_click(move |_, _, cx| {
                        entity_for_cancel.update(cx, |this, cx| {
                            this.net_bridge.disconnect();
                            connection_status::cancel(cx);
                            cx.notify();
                        });
                    }))
                })
                .when(!connecting, |this| {
                    this.child(Button::new(format!("connect-{id_for_connect}")).small().primary().label("Connect").on_click(move |_, _, cx| {
                        entity_for_connect.update(cx, |this, cx| {
                            let target = this.favorites.iter().find(|f| f.id == id_for_connect).cloned().unwrap_or_else(|| favorite.clone());
                            this.connect_to(&target, cx);
                            cx.notify();
                        });
                    }))
                })
                .child(Button::new(format!("edit-{}", favorite_for_edit.id)).small().label("Edit").on_click(move |_, window, cx| {
                    open_favorite_dialog(entity_for_edit.clone(), Some(favorite_for_edit.clone()), window, cx);
                }))
                .child(Button::new(format!("remove-{id_for_remove}")).small().danger().label("Remove").on_click(move |_, window, cx| {
                    let entity_for_remove = entity_for_remove.clone();
                    let id_for_remove = id_for_remove.clone();
                    let name = name.clone();
                    window.open_alert_dialog(cx, move |alert, _, _| {
                        alert
                            .title("Remove favorite?")
                            .description(format!("This removes '{name}' and its saved password, if any. This cannot be undone."))
                            .show_cancel(true)
                            .on_ok({
                                let entity_for_remove = entity_for_remove.clone();
                                let id_for_remove = id_for_remove.clone();
                                move |_, _, cx| {
                                    entity_for_remove.update(cx, |this, cx| {
                                        this.remove(&id_for_remove, cx);
                                        cx.notify();
                                    });
                                    true
                                }
                            })
                    });
                })),
        )
}

const DEFAULT_MUMBLE_PORT: u16 = 64738;

/// The add/edit favorite dialog's own state — a proper `Render` entity (not a bare closure) so its
/// `Input` fields and the identity-picker row list can update themselves independently of the dialog's
/// own re-render, same reasoning as `ui::keystroke_capture::KeystrokeCapture`/`ui::vu_meter::VuMeter`.
struct FavoriteForm {
    identities: Vec<StoredIdentity>,
    selected_identity: Option<PathBuf>,
    /// A label for whichever identity `selected_identity: None` actually falls back to at connect time
    /// (`Settings::active_identity_path`, resolved against `identities` by the caller) — `None` if no
    /// global identity is currently set. Exists purely so the fallback option in the picker below can say
    /// *which* identity it resolves to instead of leaving that opaque (see `ServerListWindow::connect_to`'s
    /// own doc for why the fallback exists at all — this is the "make it visible" half the user
    /// explicitly asked for alongside it).
    global_identity_label: Option<String>,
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
    /// STEP 9.5 (review F15): why the last Add/Save was refused, shown under the field it is about.
    error: Option<FormError>,
}

/// The form field a validation message belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormField {
    Host,
    Port,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FormError {
    field: FormField,
    message: &'static str,
}

/// Validates the favorite form's name, host and port (STEP 9.5, review F15). An empty or invalid host used
/// to be saved and a mistyped port silently became 64738, so the user found out only when connecting.
/// Host is required; an empty port means the default; a name left empty falls back to the host.
fn validate_favorite(name: &str, host: &str, port: &str) -> Result<(String, String, u16), FormError> {
    let host = host.trim();
    if host.is_empty() {
        return Err(FormError { field: FormField::Host, message: "Enter the server's address, for example mumble.example.org." });
    }
    if host.contains(char::is_whitespace) {
        return Err(FormError { field: FormField::Host, message: "The address can't contain spaces." });
    }
    let port = match port.trim() {
        "" => DEFAULT_MUMBLE_PORT,
        text => match text.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => return Err(FormError { field: FormField::Port, message: "Enter a port from 1 to 65535 (Mumble's default is 64738)." }),
        },
    };
    let name = match name.trim() {
        "" => host.to_string(),
        name => name.to_string(),
    };
    Ok((name, host.to_string(), port))
}

impl FavoriteForm {
    fn new(
        identities: Vec<StoredIdentity>,
        global_identity_label: Option<String>,
        existing: Option<Favorite>,
        initial_password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let host_input = cx.new(|cx| InputState::new(window, cx).placeholder("Host"));
        let port_input = cx.new(|cx| InputState::new(window, cx).placeholder("Port"));
        let username_input = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let password_input = cx.new(|cx| InputState::new(window, cx).placeholder("Password (optional)").masked(true));

        if let Some(existing) = &existing {
            name_input.update(cx, |i, cx| i.set_value(SharedString::from(existing.name.clone()), window, cx));
            host_input.update(cx, |i, cx| i.set_value(SharedString::from(existing.host.clone()), window, cx));
            username_input.update(cx, |i, cx| i.set_value(SharedString::from(existing.username.clone()), window, cx));
        }
        port_input.update(cx, |i, cx| {
            i.set_value(SharedString::from(existing.as_ref().map(|f| f.port).unwrap_or(DEFAULT_MUMBLE_PORT).to_string()), window, cx)
        });
        if let Some(password) = &initial_password {
            password_input.update(cx, |i, cx| i.set_value(SharedString::from(password.clone()), window, cx));
        }

        Self {
            identities,
            selected_identity: existing.as_ref().and_then(|f| f.identity_path.clone()),
            global_identity_label,
            url: existing.and_then(|f| f.url),
            clipboard_notice: None,
            name_input,
            host_input,
            port_input,
            username_input,
            password_input,
            error: None,
        }
    }

    #[allow(clippy::type_complexity)]
    fn values(&self, cx: &App) -> Result<(String, String, u16, String, Option<String>, Option<String>, Option<PathBuf>), FormError> {
        let (name, host, port) = validate_favorite(
            &self.name_input.read(cx).value(),
            &self.host_input.read(cx).value(),
            &self.port_input.read(cx).value(),
        )?;
        let username = self.username_input.read(cx).value().to_string();
        let password_text = self.password_input.read(cx).value().to_string();
        let password = (!password_text.is_empty()).then_some(password_text);
        Ok((name, host, port, username, password, self.url.clone(), self.selected_identity.clone()))
    }

    /// The validation message for `field`, if the last Add/Save was refused because of it.
    fn field_error(&self, field: FormField, cx: &App) -> Option<impl IntoElement> {
        let error = self.error.as_ref().filter(|e| e.field == field)?;
        Some(
            div()
                .id(match field {
                    FormField::Host => "favorite-host-error",
                    FormField::Port => "favorite-port-error",
                })
                .text_sm()
                .text_color(crate::ui::colors::status_text(cx.theme().danger, cx))
                .child(error.message),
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
                                            this.password_input.update(cx, |i, cx| i.set_value(SharedString::from(password.clone()), window, cx));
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
            .child(v_flex().gap_1().child(div().text_sm().child("Password")).child(Input::new(&self.password_input).mask_toggle()));

        let mut identity_rows = v_flex().gap_1();
        let entity_for_none = entity.clone();
        // Fix: used to read "None (anonymous)" — but `None` here actually falls back to the globally
        // active identity at connect time now (`ServerListWindow::connect_to`'s own doc), not always
        // anonymous. Label made explicit about what it actually resolves to, so which certificate (if
        // any) gets used is never left for the user to guess.
        let none_label = match &self.global_identity_label {
            Some(label) => format!("Use global identity ({label})"),
            None => "Use global identity (none set, connects anonymously)".to_string(),
        };
        identity_rows = identity_rows.child(
            Button::new("identity-none")
                .small()
                .label(none_label)
                .selected(self.selected_identity.is_none())
                .on_click(move |_, _, cx| {
                    entity_for_none.update(cx, |this, cx| {
                        this.selected_identity = None;
                        cx.notify();
                    });
                }),
        );
        for (index, stored) in self.identities.clone().into_iter().enumerate() {
            let is_selected = self.selected_identity.as_deref() == Some(stored.path.as_path());
            let entity_for_row = entity.clone();
            let path = stored.path.clone();
            identity_rows = identity_rows.child(
                Button::new(("identity-option", index as u64))
                    .small()
                    .label(stored.distinct_name())
                    .selected(is_selected)
                    .on_click(move |_, _, cx| {
                        entity_for_row.update(cx, |this, cx| {
                            this.selected_identity = Some(path.clone());
                            cx.notify();
                        });
                    }),
            );
        }

        form.child(v_flex().gap_1().child(div().text_sm().child("Identity")).child(identity_rows))
    }
}

fn open_favorite_dialog(entity: Entity<ServerListWindow>, existing: Option<Favorite>, window: &mut Window, cx: &mut App) {
    // Fix: used to read `entity.read(cx).identities` — a snapshot taken once when `ServerListWindow`
    // was constructed, never refreshed afterward. Since this window now also opens automatically at
    // startup (see this module's own doc), that snapshot can be minutes or hours stale — an identity
    // created *after* startup (via Settings) simply never appeared here, so it could never actually be
    // selected no matter how the identity picker looked. Re-listed fresh every time this dialog opens
    // instead, straight from the identity store, so it always reflects the current state.
    let identities = entity.read(cx).identity_store.as_ref().and_then(|s| s.list().ok()).unwrap_or_default();
    let global_identity_label = cx
        .global::<SettingsStore>()
        .settings()
        .active_identity_path
        .as_ref()
        .and_then(|active| identities.iter().find(|stored| stored.path == *active))
        .map(StoredIdentity::distinct_name);
    let initial_password = existing
        .as_ref()
        .and_then(|f| entity.read(cx).favorites_store.resolve_password(f).unwrap_or_else(|e| {
            tracing::warn!("failed to resolve saved password while opening the edit dialog: {e}");
            None
        }));
    let check_clipboard = existing.is_none();
    let existing_id = existing.as_ref().map(|f| f.id.clone());
    let title = if existing.is_some() { "Edit favorite" } else { "Add favorite" };
    let save_label = if existing.is_some() { "Save" } else { "Add" };

    let form = cx.new(|cx| FavoriteForm::new(identities, global_identity_label, existing, initial_password, window, cx));

    // STEP 8 fix: the clipboard check used to run synchronously inside `FavoriteForm::new`, i.e. before
    // "Add Favorite..." could open the dialog at all. `gpui_linux`'s Wayland clipboard read
    // (`gpui_linux::linux::wayland::clipboard::Clipboard::read`) blocks on a raw pipe read with up to a
    // 4-second timeout (`PIPE_READ_TIMEOUT`) whenever there's an active clipboard offer — the common
    // case on a real desktop, not an edge case. That made the whole single-threaded UI freeze for up to
    // 4 seconds with nothing on screen yet every time this button was clicked, indistinguishable from
    // the button simply not working. Deferred here instead: the dialog opens and paints immediately,
    // and the clipboard notice (if any) appears a moment later once the read actually completes.
    if check_clipboard {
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

    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let form = form.clone();
        let entity_for_ok = entity.clone();
        let existing_id = existing_id.clone();
        // Fix (found live-testing right after the previous two): `Dialog`'s own `.on_ok(...)`/
        // `.button_props(...)` only wire the Enter/Escape keyboard shortcuts — a plain `Dialog` renders no
        // visible button at all unless `.footer(...)` is also set explicitly. `AlertDialog` (this dialog
        // used to be a plain `Dialog`) builds that footer for us from `.button_props(...)`/`.show_cancel`,
        // and accepts arbitrary child content the same as `Dialog` (`ParentElement`) — so it's a strict
        // upgrade here, not just for actual alerts.
        alert
            .title(title)
            .close_button(true)
            .child(form.clone())
            .button_props(DialogButtonProps::default().ok_text(save_label).show_cancel(true))
            .on_ok(move |_, _window, cx| {
                // STEP 9.5 (F15): an invalid form keeps the dialog open and says what to fix.
                let values = form.read(cx).values(cx);
                let (name, host, port, username, password, url, identity_path) = match values {
                    Ok(values) => values,
                    Err(error) => {
                        form.update(cx, |form, cx| {
                            form.error = Some(error);
                            cx.notify();
                        });
                        return false;
                    }
                };
                entity_for_ok.update(cx, |this, cx| {
                    let saved = this.favorites_store.save(servers::NewFavorite {
                        id: existing_id.clone(),
                        name,
                        host,
                        port,
                        username,
                        password,
                        url,
                        identity_path,
                    });
                    match this.favorites.iter().position(|f| Some(&f.id) == existing_id.as_ref()) {
                        Some(pos) => this.favorites[pos] = saved,
                        None => this.favorites.push(saved),
                    }
                    cx.global_mut::<SettingsStore>().set_favorites(this.favorites.clone());
                    this.last_error = None;
                    cx.notify();
                });
                true
            })
    });
}

#[cfg(test)]
mod tests {
    use super::{validate_favorite, FormField, DEFAULT_MUMBLE_PORT};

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
}
