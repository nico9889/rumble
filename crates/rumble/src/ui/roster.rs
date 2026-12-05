//! Custom flattened channel/user tree (PLAN.md STEP 4) — deliberately *not* gpui-component's `Tree`
//! widget. That widget's expand/collapse state lives inside its own `TreeItem`s, which get rebuilt (and
//! their expand state lost) on every `set_items` call — exactly what a roster refreshed from the server
//! on every delta would need, and its selection is a flat list index rather than a stable channel/user
//! id. This component instead flattens `state::Roster::visible_rows` itself into a `gpui::uniform_list`
//! (the same virtualization primitive `Tree` uses internally), keeping collapse/selection state in
//! `RosterView` keyed by channel id / session id, so a roster update never disturbs it.
//!
//! Interaction: a single click selects a row; a double-click on a channel row asks the network bridge to
//! join it (`NetworkBridge::move_to_channel`). There is no drag-and-drop in this STEP.
//!
//! STEP 5.5: double-click detection doesn't trust `ClickEvent`'s platform-reported `click_count` alone
//! anymore (real bug report: it could take several attempts to register). Investigating `gpui`'s Linux
//! backends (`platform/linux/{wayland,x11}/client.rs`) found the platform's own double-click timer
//! measures its ~400ms window with wall-clock time *at the moment gpui processes the event*, using
//! `Instant::now()` — not the input event's own timestamp — while a full window `refresh()` fires on
//! *every* left mouse-down (`elements/div.rs`). Under software rendering (this project's devcontainer)
//! a slow frame between the two clicks can push the measured gap past the threshold and reset the
//! platform's own counter to 1, with no way for this app to tell the difference from a genuine single
//! click. `RosterView` now also tracks its own last channel click (id + `Instant`) and treats a second
//! click on the same channel within [`DOUBLE_CLICK_THRESHOLD`] as a double-click regardless of what
//! `click_count` says — `RosterView::render`'s doc has more on why this is app-level state, not
//! per-row state that would reset on every re-render.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    prelude::FluentBuilder, AnyElement, App, ClickEvent, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    Styled, Window, div, px, uniform_list,
};
use gpui_component::menu::{ContextMenuExt, PopupMenu};
use gpui_component::{avatar::Avatar, ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, Size, button::Button, h_flex, list::ListItem, v_flex};

use crate::net::NetworkBridge;
use crate::sound::{SoundEngine, SoundEvent};
use crate::state::{forget_channels, forget_session, LocalUserPrefs, Roster, RowFilters, RowKind, SettingsStore};
use crate::ui::ChatView;
use crate::ui::roster_actions;

/// How close together two clicks on the same channel row need to land to count as a double-click, for
/// [`RosterView`]'s own app-level detection (STEP 5.5, see this module's doc). Matches the Linux
/// platform backends' own `DOUBLE_CLICK_INTERVAL` (`gpui`'s `platform/linux/platform.rs`) — no reason
/// to feel snappier or laggier than the OS convention this app already inherits when the platform's own
/// counter *does* work.
const DOUBLE_CLICK_THRESHOLD: Duration = Duration::from_millis(400);

/// Owns the roster plus the UI-only state (collapse/selection/self-mute-deaf toolbar display) that must
/// survive a `Roster` refresh — `main.rs` folds every `NetEvent` into `roster_mut()` and plays whatever
/// sounds come back; this view only ever reads the roster to render, never folds server events itself.
/// The one exception is the mute/deafen toolbar: per the original client, `SelfMute`/`SelfUnmute`/
/// `SelfDeaf`/`SelfUndeaf` are never emitted from the server's `UserState` echo — they fire optimistically
/// from the local button click itself (`toggle_self_mute`/`toggle_self_deaf`), which is why this view
/// needs its own `SoundEngine` handle alongside the `NetworkBridge` one.
pub struct RosterView {
    roster: Roster,
    collapsed: BTreeSet<u32>,
    selected: Option<RowKind>,
    self_mute: bool,
    self_deaf: bool,
    net: Rc<NetworkBridge>,
    sound_engine: Rc<Option<SoundEngine>>,
    /// App-level double-click tracking for channel rows (STEP 5.5) — see this module's doc for why
    /// `ClickEvent`'s platform-reported `click_count` alone isn't trusted anymore.
    last_channel_click: Option<(u32, Instant)>,
    /// STEP 8.1: the chat log, for local echo of a private/arbitrary-channel message sent via a
    /// context-menu action (`ui::roster_actions`) — `None` until `set_chat` wires it in, since
    /// `ChatView` itself is constructed *after* `RosterView` (it takes an `Entity<RosterView>`, see
    /// `main.rs`'s `RumbleWindow::new`) and can't be a constructor parameter here without a cycle.
    chat: Option<Entity<ChatView>>,
    /// STEP 8.1: Local Mute/Ignore/Ignore TTS/Nickname/Volume for a certificate-less (anonymous) user,
    /// who has no `cert_hash` to key `state::Settings::local_user_prefs` under — kept in-memory only for
    /// the current connection (mirrors the original client's `logChangeNotPermanent`), cleared on
    /// `reset()` like every other connection-scoped field here. A user *with* a `cert_hash` never has an
    /// entry here — see `roster_actions::effective_prefs`/`set_prefs`, the only readers/writers of both
    /// this map and the persisted store.
    session_only_prefs: std::collections::BTreeMap<u32, LocalUserPrefs>,
    /// STEP 8.1: channel context menu's "Hide" — channel ids removed from `visible_rows` entirely
    /// (along with their users/sub-channels, same as `collapsed` — see `Roster::visible_rows`'s doc for
    /// why hidden reuses that same recursive skip). Purely a display filter, never sent to the server.
    hidden_channels: BTreeSet<u32>,
    /// STEP 8.1: channel context menu's "Pin" — pinned channels sort before their unpinned siblings,
    /// otherwise keeping the normal name/position order (see `Roster::visible_rows`'s doc).
    pinned_channels: BTreeSet<u32>,
}

impl RosterView {
    /// Bugfix: `self_mute`/`self_deaf` seed the toolbar's initial state from `state::Settings` (the
    /// caller's job to read — this type has no `cx` of its own) so a persisted mute survives a
    /// restart, matching the original client's own `bMute`/`bDeaf`. The *server* doesn't learn about
    /// this until an actual connection sends it (`main.rs`'s `NetEvent::ServerConnected` handler).
    pub fn new(net: Rc<NetworkBridge>, sound_engine: Rc<Option<SoundEngine>>, self_mute: bool, self_deaf: bool) -> Self {
        Self {
            roster: Roster::default(),
            collapsed: BTreeSet::new(),
            selected: None,
            self_mute,
            self_deaf,
            net,
            sound_engine,
            last_channel_click: None,
            chat: None,
            session_only_prefs: std::collections::BTreeMap::new(),
            hidden_channels: BTreeSet::new(),
            pinned_channels: BTreeSet::new(),
        }
    }

    /// STEP 8.1: wires in the `ChatView` entity for outgoing private/arbitrary-channel message local
    /// echo — called once from `main.rs`'s `RumbleWindow::new`, right after `ChatView` is constructed
    /// (see `chat`'s own field doc for why this can't just be a constructor parameter).
    pub fn set_chat(&mut self, chat: Entity<ChatView>) {
        self.chat = Some(chat);
    }

    /// STEP 8.1: read-only access for `ui::roster_actions`'s private/channel message dialogs — `None`
    /// only in the `#[cfg(test)]` construction path that never calls `set_chat` (there's no window to
    /// send a message from in that test), never during real app use (`main.rs` always wires it before
    /// the window can render, let alone a user right-click it).
    pub(crate) fn chat_entity(&self) -> Option<&Entity<ChatView>> {
        self.chat.as_ref()
    }

    /// STEP 8.1: channel context menu's "Hide" toggle — see `hidden_channels`'s own doc.
    pub(crate) fn set_channel_hidden(&mut self, channel_id: u32, hidden: bool) {
        if hidden {
            self.hidden_channels.insert(channel_id);
        } else {
            self.hidden_channels.remove(&channel_id);
        }
    }

    /// STEP 8.1: channel context menu's "Pin" toggle — see `pinned_channels`'s own doc.
    pub(crate) fn set_channel_pinned(&mut self, channel_id: u32, pinned: bool) {
        if pinned {
            self.pinned_channels.insert(channel_id);
        } else {
            self.pinned_channels.remove(&channel_id);
        }
    }

    /// STEP 8.1: the current local prefs for `session` — from the persisted per-certificate store
    /// (`state::Settings::local_user_prefs`) when `cert_hash` is `Some`, otherwise from this
    /// connection's in-memory `session_only_prefs` (an anonymous user has no stable identity to persist
    /// under — see that field's doc).
    pub(crate) fn effective_local_prefs(&self, cx: &App, session: u32, cert_hash: Option<&str>) -> LocalUserPrefs {
        match cert_hash {
            Some(hash) => cx.global::<SettingsStore>().local_user_prefs(hash),
            None => self.session_only_prefs.get(&session).cloned().unwrap_or_default(),
        }
    }

    /// Persists (or, for an anonymous user, remembers in-session) `prefs` for `session`, and applies
    /// the two prefs with a real-time audio effect (Local Mute/Volume) via the network bridge. Every
    /// write path in `ui::roster_actions` (toggle Local Mute/Ignore, set a nickname, adjust volume)
    /// funnels through here so those two stay in sync with storage rather than each caller remembering
    /// to send both `ConnectionCommand`s itself.
    pub(crate) fn set_local_prefs(&mut self, cx: &mut App, session: u32, cert_hash: Option<&str>, prefs: LocalUserPrefs) {
        match cert_hash {
            Some(hash) => cx.global_mut::<SettingsStore>().set_local_user_prefs(hash, prefs.clone()),
            None if prefs == LocalUserPrefs::default() => {
                self.session_only_prefs.remove(&session);
            }
            None => {
                self.session_only_prefs.insert(session, prefs.clone());
            }
        }
        self.net.set_local_mute(session, prefs.local_mute);
        self.net.set_local_volume(session, prefs.local_volume);
    }

    /// STEP 8.1: re-applies this user's persisted Local Mute/Volume to the network thread's per-session
    /// state. Needed because `drive_connection` resets both on every reconnect (a session id is only
    /// valid for the connection it was assigned in) while `state::Settings::local_user_prefs` (keyed by
    /// certificate hash) persists across them — called from `main.rs`'s event loop whenever a
    /// `UserState` carrying a `hash` is folded. A cheap no-op if nothing's actually changed (both
    /// `ConnectionCommand`s just overwrite/no-op the same already-correct value in `drive_connection`).
    pub fn reapply_local_prefs(&self, cx: &App, session: u32) {
        let Some(cert_hash) = self.roster.users.get(&session).and_then(|u| u.cert_hash.as_deref()) else { return };
        let prefs = self.effective_local_prefs(cx, session, Some(cert_hash));
        self.net.set_local_mute(session, prefs.local_mute);
        self.net.set_local_volume(session, prefs.local_volume);
    }

    /// Forgets this view's per-session state for a departed user (upstream Mumble PR #7402: the server
    /// recycles session ids) — called from `main.rs`'s `NetEvent::UserRemove` handler.
    pub fn forget_session(&mut self, session: u32) {
        forget_session(session, &mut self.session_only_prefs, &mut self.selected);
    }

    /// Forgets this view's per-channel state for a removed channel subtree (the ids returned by
    /// `Roster::apply_channel_remove`) — temporary channel ids are reused by the server, see
    /// `state::roster::forget_channels`.
    pub fn forget_channels(&mut self, removed: &BTreeSet<u32>) {
        forget_channels(
            removed,
            &mut [&mut self.collapsed, &mut self.hidden_channels, &mut self.pinned_channels],
            &mut self.selected,
        );
    }

    pub fn roster_mut(&mut self) -> &mut Roster {
        &mut self.roster
    }

    /// Read-only access — `ui::chat`'s compose box reads `my_channel_id()` from this to target sends.
    pub fn roster(&self) -> &Roster {
        &self.roster
    }

    /// Bugfix: read access for `main.rs`'s `NetEvent::ServerConnected` handler, which re-sends the
    /// toolbar's current mute/deafen state to a freshly connected server — see `Settings::self_mute`'s
    /// doc for why this needs re-sending at all (the server has no memory of a previous session).
    pub fn self_mute(&self) -> bool {
        self.self_mute
    }

    pub fn self_deaf(&self) -> bool {
        self.self_deaf
    }

    /// Selects a row in the tree (STEP 5.5) — `ui::chat` calls this when a user clicks a sender's name
    /// or a channel badge in a message header, mirroring the original's `clientid:`/`channelid:` log
    /// links (`MainWindow::handleSpecialContextMenu`, `mumble/src/mumble/MainWindow.cpp`), which move
    /// the tree's current index to the linked user/channel. Does *not* scroll the tree to reveal the
    /// row — `visible_rows`/`uniform_list` have no such scroll-into-view hook yet, same limitation the
    /// tree's own row clicks already have.
    pub fn select(&mut self, kind: RowKind) {
        self.selected = Some(kind);
    }

    /// Clears everything a fresh connection should start from scratch with (a stale roster from a
    /// previous session, a selection pointing at a channel/user that no longer exists). Deliberately
    /// leaves `self_mute`/`self_deaf` alone — those are a standing local preference, not connection state
    /// (the original re-applies the same mute/deafen state to every new connection too).
    pub fn reset(&mut self) {
        self.roster = Roster::default();
        self.collapsed.clear();
        self.selected = None;
        self.last_channel_click = None;
        self.session_only_prefs.clear();
        self.hidden_channels.clear();
        self.pinned_channels.clear();
    }

    fn play(&self, event: SoundEvent) {
        if let Some(engine) = self.sound_engine.as_ref() {
            engine.play(event);
        }
    }

    /// Mirrors `MainWindow::on_qaAudioMute_triggered` (`mumble/src/mumble/MainWindow.cpp:2789-2806`):
    /// unmuting while deafened clears *both* flags and plays `SelfUndeaf` (not `SelfUnmute`); unmuting
    /// otherwise just clears mute; muting never touches the deafen flag.
    ///
    /// `pub(crate)` (STEP 9): also called from `main.rs`'s `ShortcutAction::MuteSelf` dispatch, not just
    /// the toolbar button below.
    pub(crate) fn toggle_self_mute(&mut self, cx: &mut App) {
        if self.self_mute {
            self.self_mute = false;
            self.net.set_self_mute(false);
            if self.self_deaf {
                self.self_deaf = false;
                self.net.set_self_deaf(false);
                cx.global_mut::<SettingsStore>().set_self_deaf(false);
                self.play(SoundEvent::SelfUndeaf);
            } else {
                self.play(SoundEvent::SelfUnmute);
            }
        } else {
            self.self_mute = true;
            self.net.set_self_mute(true);
            self.play(SoundEvent::SelfMute);
        }
        // Bugfix: persists so a restart remembers this — see `Settings::self_mute`'s doc.
        cx.global_mut::<SettingsStore>().set_self_mute(self.self_mute);
    }

    /// Mirrors `MainWindow::on_qaAudioDeaf_triggered` (`mumble/src/mumble/MainWindow.cpp:2814-2850`):
    /// deafening also force-mutes (you can't hear yourself either way), always playing `SelfDeaf`;
    /// undeafening only clears the deafen flag — the original does *not* auto-unmute, so a still-muted
    /// user stays muted after undeafening and needs a separate mute-button click to unmute.
    ///
    /// `pub(crate)` (STEP 9): also called from `main.rs`'s `ShortcutAction::DeafenSelf` dispatch, not
    /// just the toolbar button below.
    pub(crate) fn toggle_self_deaf(&mut self, cx: &mut App) {
        if self.self_deaf {
            self.self_deaf = false;
            self.net.set_self_deaf(false);
            self.play(SoundEvent::SelfUndeaf);
        } else {
            self.self_deaf = true;
            self.self_mute = true;
            self.net.set_self_deaf(true);
            self.net.set_self_mute(true);
            self.play(SoundEvent::SelfDeaf);
        }
        // Bugfix: persists both — deafening also force-mutes, see this method's own doc above.
        cx.global_mut::<SettingsStore>().set_self_deaf(self.self_deaf);
        cx.global_mut::<SettingsStore>().set_self_mute(self.self_mute);
    }
}

impl Render for RosterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.roster.visible_rows(RowFilters { collapsed: &self.collapsed, hidden: &self.hidden_channels, pinned: &self.pinned_channels });
        let roster = self.roster.clone();
        let selected = self.selected;
        let hidden_channels = self.hidden_channels.clone();
        let pinned_channels = self.pinned_channels.clone();
        let view = cx.entity();

        v_flex()
            .size_full()
            // Sidebar tint + right border (STEP 5.1): visually separates the roster from the chat pane —
            // both used to sit on the same flat window background with nothing marking the boundary
            // besides the resize handle.
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                h_flex()
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(mute_button(self.self_mute, view.clone()))
                    .child(deafen_button(self.self_deaf, view.clone()))
                    // Separates the mute/deafen pair — a standing local preference, unaffected by
                    // connection state — from the STEP 8 disconnect button just after it, which only
                    // does anything while actually connected.
                    .child(crate::ui::toolbar_divider(cx))
                    .child(disconnect_button(self.roster.my_session.is_some(), self.net.clone())),
            )
            .child({
                let net = self.net.clone();
                uniform_list("roster-rows", rows.len(), move |range, _window, cx| {
                    range
                        .map(|ix| {
                            render_row(rows[ix], &roster, &selected, &hidden_channels, &pinned_channels, view.clone(), net.clone(), cx)
                        })
                        .collect::<Vec<_>>()
                })
                .flex_1()
                .size_full()
                // STEP 6b: deliberately no horizontal padding here (reverses STEP 5.5's `.px_2()`,
                // added to keep a hovered/selected row's `.bg(...)` from touching the sidebar edges) —
                // rows now span edge-to-edge for visual consistency with the rest of the chrome, per
                // explicit request. `ListItem`'s own `.px_3()` (`list_item.rs`) still pads its
                // *content* away from those edges, so text/icons aren't flush themselves. On its own
                // this wasn't enough, though: `uniform_list` lays each item out via `layout_as_root`
                // (`gpui`'s own `elements/uniform_list.rs`) rather than as a normal flex child, so a
                // `ListItem` with no explicit width just sizes to its own content instead of
                // stretching to the row's available width — confirmed live (a channel row's always-on
                // `.bg(secondary)` background, STEP 5.2, visibly stopped short of both edges). Fixed at
                // the source in `render_row` (`.w_full()` on each `ListItem`), not by padding here.
            })
    }
}

/// Icon paths recycled from the original client's toolbar (STEP 5.1): `gpui-component`'s bundled
/// `IconName` set has no mic/volume icon at all (checked the full enum), so these ride
/// `ui::assets::Assets`'s custom entries instead — see that module's doc.
fn mute_button(self_mute: bool, view: Entity<RosterView>) -> Button {
    let icon_path = if self_mute { "icons/rumble/mic-off.svg" } else { "icons/rumble/mic.svg" };
    Button::new("self-mute-toggle")
        .icon(Icon::empty().path(icon_path))
        .tooltip(if self_mute { "Unmute" } else { "Mute" })
        .selected(self_mute)
        .on_click(move |_, _, cx| {
            view.update(cx, |view, cx| {
                view.toggle_self_mute(cx);
                cx.notify();
            });
        })
}

fn deafen_button(self_deaf: bool, view: Entity<RosterView>) -> Button {
    let icon_path = if self_deaf { "icons/rumble/volume-x.svg" } else { "icons/rumble/volume-2.svg" };
    Button::new("self-deaf-toggle")
        .icon(Icon::empty().path(icon_path))
        .tooltip(if self_deaf { "Undeafen" } else { "Deafen" })
        .selected(self_deaf)
        .on_click(move |_, _, cx| {
            view.update(cx, |view, cx| {
                view.toggle_self_deaf(cx);
                cx.notify();
            });
        })
}

/// STEP 8: mirrors the original client's own "Server" menu Disconnect action, plus a toolbar shortcut
/// for it (see this project's `/grill-me` transcript — the user asked for it placed here specifically,
/// alongside the mute/deafen toggle buttons, separated by a vertical divider since it's a different kind
/// of action). Always visible, `disabled` while not connected (`self.roster.my_session.is_none()`) —
/// same "always show a control, don't hide it" precedent this codebase already uses for the loopback
/// impairment sliders in `ui::settings`'s Voice page.
fn disconnect_button(connected: bool, net: Rc<NetworkBridge>) -> Button {
    Button::new("disconnect")
        .icon(Icon::empty().path("icons/rumble/log-out.svg"))
        .tooltip("Disconnect")
        .disabled(!connected)
        .on_click(move |_, _, _cx| net.disconnect())
}

#[allow(clippy::too_many_arguments)]
fn render_row(
    row: crate::state::Row,
    roster: &Roster,
    selected: &Option<RowKind>,
    hidden_channels: &BTreeSet<u32>,
    pinned_channels: &BTreeSet<u32>,
    view: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    cx: &mut App,
) -> AnyElement {
    let is_selected = selected.as_ref() == Some(&row.kind);
    let indent = px(16.0 * row.depth as f32);
    let row_kind = row.kind;

    match row_kind {
        RowKind::Channel(channel_id) => {
            let name = roster.channel_display_name(channel_id).unwrap_or_default().to_string();
            // STEP 8.1: whether the *local user* is currently listening to this channel — the channel
            // context menu's "Listen" checkmark.
            let listening = roster
                .my_session
                .and_then(|session| roster.users.get(&session))
                .is_some_and(|user| user.listening_channels.contains(&channel_id));
            let hidden = hidden_channels.contains(&channel_id);
            let pinned = pinned_channels.contains(&channel_id);
            let list_item = ListItem::new(("roster-channel", channel_id as u64))
                .w_full()
                .selected(is_selected)
                .pl(indent)
                // Secondary background (STEP 5.2) on top of the bold name + icon (STEP 5.1) so channels
                // read as distinct group headers rather than just slightly-bolder user rows.
                .bg(cx.theme().secondary)
                .on_click({
                    let view = view.clone();
                    let net = net.clone();
                    move |event: &ClickEvent, _window, cx| {
                        // STEP 5.5: `click_count` alone used to miss real double-clicks (see this module's
                        // doc) — an app-level fallback tracks the previous click on *this* channel and its
                        // own age against `DOUBLE_CLICK_THRESHOLD`, independent of the platform's counter.
                        let platform_double_click = matches!(event, ClickEvent::Mouse(mouse) if mouse.up.click_count >= 2);
                        view.update(cx, |view, cx| {
                            view.select(row_kind);
                            let now = Instant::now();
                            let app_double_click = view
                                .last_channel_click
                                .is_some_and(|(id, at)| id == channel_id && now.duration_since(at) < DOUBLE_CLICK_THRESHOLD);
                            let is_double_click = platform_double_click || app_double_click;
                            tracing::debug!(channel_id, platform_double_click, app_double_click, "roster channel row clicked");
                            if is_double_click {
                                view.last_channel_click = None;
                                net.move_to_channel(channel_id);
                            } else {
                                view.last_channel_click = Some((channel_id, now));
                            }
                            cx.notify();
                        });
                    }
                })
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        // STEP 5.5: a folder icon reads as a filesystem directory ("Cartella di utenti"),
                        // not a chat channel — a people/group icon carries the right meaning. Vendored
                        // (see `ui::assets`'s doc) since `gpui-component`'s `IconName` has no such icon.
                        .child(Icon::empty().path("icons/rumble/users.svg").text_color(cx.theme().secondary_foreground))
                        .child(div().font_weight(FontWeight::BOLD).text_color(cx.theme().secondary_foreground).child(name.clone())),
                );
            // STEP 8.1: right-click context menu. `ListItem` doesn't implement `InteractiveElement` (the
            // git-pinned `gpui-component` revision's `ContextMenuExt` requires it, unlike the crates.io
            // release — confirmed reading the vendored source directly), so the menu is attached to a
            // wrapping `div()` instead, with the `ListItem` as its only child — see `ui::roster_actions::
            // channel_menu`'s doc for the menu content itself.
            // Bugfix (efficiency): re-reads the channel name from `view` at menu-open time instead of
            // cloning it into this closure at row-render time — the closure is rebuilt (and would
            // otherwise re-clone) on every render of every visible row, for a name only ever read back
            // if this specific row gets right-clicked.
            wrap_with_context_menu(("roster-channel-menu", channel_id as u64), list_item, {
                let view = view.clone();
                let net = net.clone();
                move |menu, window, cx| {
                    let name = view.read(cx).roster().channel_display_name(channel_id).unwrap_or_default().to_string();
                    roster_actions::channel_menu(
                        menu,
                        window,
                        cx,
                        view.clone(),
                        net.clone(),
                        roster_actions::ChannelMenuContext { channel_id, name, listening, hidden, pinned },
                    )
                }
            })
        }
        RowKind::User(session) => {
            let user = roster.users.get(&session);
            let name = user.map(|u| u.name.clone()).unwrap_or_default();
            let talking = user.is_some_and(|u| u.talking);
            let status_icon = user.and_then(super::user_status_icon_path);
            let avatar = user.and_then(|u| u.texture.as_deref()).and_then(super::decode_avatar);
            // STEP 8.1: everything the user context menu needs about this row (`cert_hash` is read
            // fresh from `view` at menu-open time instead, see the menu closure's own note below).
            let is_self = roster.my_session == Some(session);
            let priority_speaker = user.is_some_and(|u| u.priority_speaker);
            let user_channel_id = user.map(|u| u.channel_id).unwrap_or(0);
            let my_channel_id = roster.my_channel_id();
            let list_item = ListItem::new(("roster-user", session as u64))
                .w_full()
                .selected(is_selected)
                .pl(indent)
                .on_click({
                    let view = view.clone();
                    move |_event, _window, cx| {
                        view.update(cx, |view, cx| {
                            view.select(row_kind);
                            cx.notify();
                        });
                    }
                })
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            // A real photo/avatar (STEP 5.2, `UserState.texture`) takes over from the
                            // generic person icon placeholder when the server actually sent one.
                            // STEP 6b: the round container's own border lights up in the theme's
                            // `success` token while transmitting voice (`User::talking`) — verified
                            // against the original client first (`UserModel.cpp`): it swaps the row's
                            // leading icon entirely (never shows a persistent avatar picture there at
                            // all — only in the tooltip), which isn't reusable here since `rumble`
                            // always shows the avatar/placeholder in that slot (STEP 5.2). A colored
                            // ring is the equivalent feedback for that design: `Avatar` already draws
                            // a 1px border (`avatar.rs`'s own `.border_1().border_color(background)`)
                            // that this override simply replaces when talking, no layout hack needed.
                            Avatar::new()
                                .placeholder(Icon::new(IconName::CircleUser).text_color(cx.theme().muted_foreground))
                                .when_some(avatar, |avatar, image| avatar.src(image))
                                .with_size(Size::Small)
                                .when(talking, |el| el.border_2().border_color(cx.theme().success)),
                        )
                        .child(name.clone())
                        // Mute/deafen status as an icon (STEP 5.2) instead of a text label — reuses the
                        // same vendored mic/volume icons as the self mute/deafen toolbar buttons.
                        .children(status_icon.map(|path| Icon::empty().path(path).text_color(cx.theme().muted_foreground))),
                );
            // STEP 8.1: right-click context menu — see the channel branch's own comment just above for
            // why this wraps in a `div()` rather than chaining `.context_menu(...)` on the `ListItem`
            // itself, and `ui::roster_actions::user_menu`'s doc for the menu content.
            //
            // Bugfix (efficiency): re-reads name/cert_hash from `view` at menu-open time instead of
            // cloning them into this closure at row-render time — see the channel branch's own note
            // just above for why.
            wrap_with_context_menu(("roster-user-menu", session as u64), list_item, {
                let view = view.clone();
                let net = net.clone();
                move |menu, window, cx| {
                    let roster = view.read(cx).roster();
                    let user = roster.users.get(&session);
                    let name = user.map(|u| u.name.clone()).unwrap_or_default();
                    let cert_hash = user.and_then(|u| u.cert_hash.clone());
                    roster_actions::user_menu(
                        menu,
                        window,
                        cx,
                        view.clone(),
                        net.clone(),
                        my_channel_id,
                        roster_actions::UserMenuContext { session, name, channel_id: user_channel_id, cert_hash, is_self, priority_speaker },
                    )
                }
            })
        }
    }
}

/// The `div().id(...).w_full().context_menu(menu_fn).child(list_item)` shell both branches of
/// `render_row` need — `ListItem` doesn't implement `InteractiveElement` (see either branch's own
/// comment for why), so the menu has to attach to a wrapping `div()` instead of chaining
/// `.context_menu(...)` directly on the `ListItem`.
fn wrap_with_context_menu(
    id: impl Into<gpui::ElementId>,
    list_item: ListItem,
    menu_fn: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> AnyElement {
    div().id(id).w_full().context_menu(menu_fn).child(list_item).into_any_element()
}
