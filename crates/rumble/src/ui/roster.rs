//! Custom flattened channel/user tree (PLAN.md STEP 4) — deliberately *not* gpui-component's `Tree`
//! widget. That widget's expand/collapse state lives inside its own `TreeItem`s, which get rebuilt (and
//! their expand state lost) on every `set_items` call — exactly what a roster refreshed from the server
//! on every delta would need, and its selection is a flat list index rather than a stable channel/user
//! id. This component instead flattens `state::Roster::visible_rows` itself into a `gpui::uniform_list`
//! (the same virtualization primitive `Tree` uses internally), keeping collapse/selection state in
//! `RosterView` keyed by channel id / session id, so a roster update never disturbs it.
//!
//! Interaction: a single click selects a row; a double-click on a channel row asks the network bridge to
//! join it (`NetworkBridge::move_to_channel`); users and channels can be dragged (`dragging`).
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

mod dragging;
mod finder;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    actions, prelude::FluentBuilder, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    KeyBinding, ParentElement, Render, SharedString, ScrollStrategy, StatefulInteractiveElement, Styled, Subscription, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use gpui_component::menu::{ContextMenuExt, PopupMenu};
use gpui_component::{avatar::Avatar, ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, Size, button::Button, h_flex, list::ListItem, v_flex};

use mumble_client::mumble_proto::tcp::ChannelState;
use mumble_client::permissions::Permissions;

use crate::net::{Audience, Ban, ContentRequest, FallbackReason, NetworkBridge, RegisteredUser, RulesAnswer, TransmitMode, TransportTransition, UserStats, VoiceTransportState};
use crate::audio::levels::valid_volume;
use crate::global_shortcuts::{talk_key, TalkKey};
use crate::sound::{SoundEngine, SoundEvent};
use crate::state::{in_words, Reach, SpeechTarget};
use crate::state::{
    forget_channels, forget_session, Channel, EmptyChannels, LocalUserPrefs, NoticeKind, OtherName, Roster, RowFilters, RowKind, SettingsStore, User,
};
use crate::ui::colors::TransportIconTone;
use crate::ui::{connection_status, positional_audio, ChatView};
use crate::ui::message_dialog::{open_message_dialog, Recipient};
use crate::ui::roster_actions;
use crate::ui::roster_menu::ROOT_CHANNEL;

/// How close together two clicks on the same channel row need to land to count as a double-click, for
/// [`RosterView`]'s own app-level detection (STEP 5.5, see this module's doc). Matches the Linux
/// platform backends' own `DOUBLE_CLICK_INTERVAL` (`gpui`'s `platform/linux/platform.rs`) — no reason
/// to feel snappier or laggier than the OS convention this app already inherits when the platform's own
/// counter *does* work.
const DOUBLE_CLICK_THRESHOLD: Duration = Duration::from_millis(400);

actions!(rumble_roster, [SelectPrevRow, SelectNextRow, SelectFirstRow, SelectLastRow, CollapseOrParent, ExpandOrChild, ActivateRow]);

/// Key context of the roster list (F06, STEP 9.5): arrow keys, Home/End and Enter only act while focus is in
/// the roster. Shift+F10 (GPUI Kit's `ShowContextMenu`) opens the focused row's menu with no binding of ours.
const ROSTER_CONTEXT: &str = "RosterList";

/// Opens the search.
const FIND_KEY: &str = if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" };

/// Registers the roster's keyboard bindings (F06). Called from `ui::init`.
pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectPrevRow, Some(ROSTER_CONTEXT)),
        KeyBinding::new("down", SelectNextRow, Some(ROSTER_CONTEXT)),
        KeyBinding::new("home", SelectFirstRow, Some(ROSTER_CONTEXT)),
        KeyBinding::new("end", SelectLastRow, Some(ROSTER_CONTEXT)),
        KeyBinding::new("left", CollapseOrParent, Some(ROSTER_CONTEXT)),
        KeyBinding::new("right", ExpandOrChild, Some(ROSTER_CONTEXT)),
        KeyBinding::new("enter", ActivateRow, Some(ROSTER_CONTEXT)),
        // Only the main window, which has the tree, answers. The fields have a search of their own on this key, which is only
        // for editors.
        KeyBinding::new(FIND_KEY, crate::ui::app_menu::FindInTree, None),
        KeyBinding::new(FIND_KEY, crate::ui::app_menu::FindInTree, Some("Input")),
    ]);
}

/// A roster key press, for [`roster_nav`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RosterKey {
    Up,
    Down,
    Home,
    End,
    Left,
    Right,
}

/// What a roster key press does (F06/F26) — the usual tree-view keys: Up/Down/Home/End move the
/// selection; Left collapses an expanded channel or moves to the parent; Right expands a collapsed channel
/// or moves to its first child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NavOutcome {
    Select(RowKind),
    Collapse(u32),
    Expand(u32),
    Nothing,
}

/// The pure part of the roster's keyboard handling. `rows` is what is on screen (`Roster::visible_rows`),
/// `has_children` says whether a channel has users or sub-channels, `parent_of` gives the channel a row
/// sits in (a user's channel, a channel's parent).
pub(crate) fn roster_nav(
    rows: &[crate::state::Row],
    selected: Option<RowKind>,
    key: RosterKey,
    collapsed: &BTreeSet<u32>,
    has_children: impl Fn(u32) -> bool,
    parent_of: impl Fn(RowKind) -> Option<u32>,
) -> NavOutcome {
    let Some(first) = rows.first() else { return NavOutcome::Nothing };
    let last = rows[rows.len() - 1];
    let position = selected.and_then(|kind| rows.iter().position(|row| row.kind == kind));
    let Some(position) = position else {
        // Nothing (visible) selected yet: any movement key starts at the top, End at the bottom.
        return NavOutcome::Select(if key == RosterKey::End { last.kind } else { first.kind });
    };
    let current = rows[position].kind;
    match key {
        RosterKey::Up => NavOutcome::Select(rows[position.saturating_sub(1)].kind),
        RosterKey::Down => NavOutcome::Select(rows[(position + 1).min(rows.len() - 1)].kind),
        RosterKey::Home => NavOutcome::Select(first.kind),
        RosterKey::End => NavOutcome::Select(last.kind),
        RosterKey::Left => match current {
            RowKind::Channel(id) if has_children(id) && !collapsed.contains(&id) => NavOutcome::Collapse(id),
            _ => parent_of(current).map_or(NavOutcome::Nothing, |parent| NavOutcome::Select(RowKind::Channel(parent))),
        },
        RosterKey::Right => match current {
            RowKind::Channel(id) if collapsed.contains(&id) && has_children(id) => NavOutcome::Expand(id),
            // An expanded channel's first child is the next visible row (`visible_rows` lists a channel's
            // users and sub-channels right after it).
            RowKind::Channel(id) if has_children(id) => {
                rows.get(position + 1).map_or(NavOutcome::Nothing, |next| NavOutcome::Select(next.kind))
            }
            _ => NavOutcome::Nothing,
        },
    }
}

/// Owns the roster plus the UI-only state (collapse/selection/self-mute-deaf toolbar display) that must
/// survive a `Roster` refresh — `event_loop.rs` folds every `NetEvent` into `roster_mut()` and plays whatever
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
    /// The push-to-mute key is held.
    push_to_mute: bool,
    /// Whom the whisper and shout keys held now are for.
    speaking_to: Vec<SpeechTarget>,
    /// Whom they reach. `None` while no such key is held.
    reach: Option<Reach>,
    /// What the network thread was told last about it. `None` when the connection has changed since.
    told_audience: Option<Option<Audience>>,
    /// The part of a volume step that the wheel turned so far.
    wheel: f32,
    /// App-level double-click tracking for channel rows (STEP 5.5) — see this module's doc for why
    /// `ClickEvent`'s platform-reported `click_count` alone isn't trusted anymore.
    last_channel_click: Option<(u32, Instant)>,
    /// STEP 8.1: the chat log, for local echo of a private/arbitrary-channel message sent via a
    /// context-menu action (`ui::roster_actions`) — `None` until `set_chat` wires it in, since
    /// `ChatView` itself is constructed *after* `RosterView` (it takes an `Entity<RosterView>`, see
    /// `ui/main_window.rs`'s `RumbleWindow::new`) and can't be a constructor parameter here without a cycle.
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
    /// "Show hidden channels" in the Server menu: they are listed, dimmed, so that "Hide" can be undone. Kept across
    /// connections, because the menu shows its state.
    show_hidden_channels: bool,
    /// "Hide empty channels" in the Server menu.
    hide_empty_channels: bool,
    /// The search, while its field is open.
    finder: Option<finder::Finder>,
    /// STEP 8.1: channel context menu's "Pin" — pinned channels sort before their unpinned siblings,
    /// otherwise keeping the normal name/position order (see `Roster::visible_rows`'s doc).
    pinned_channels: BTreeSet<u32>,
    /// F06 (STEP 9.5): focus of the list itself — a Tab stop while no row is selected, so the keyboard can
    /// enter the roster.
    list_focus: FocusHandle,
    /// F06: focus of the selected row, so Shift+F10 opens that row's context menu and screen readers
    /// follow the selection. Tracked by whichever row is selected on each render.
    row_focus: FocusHandle,
    /// F06: keeps the keyboard-selected row scrolled into view.
    scroll_handle: UniformListScrollHandle,
    /// Where what is being dragged goes. May be out of date when nothing is.
    drop_target: Option<dragging::DropTarget>,
    /// Scrolls the list while something is dragged to its edge.
    drag_scroll: Option<dragging::DragScroll>,
    /// Sends the rest of the changes that move a channel.
    later_edits: Option<gpui::Task<()>>,
    /// The users whose rows were last drawn.
    visible_users: BTreeSet<u32>,
    /// Every avatar gpui may hold in decoded form, by address, so that it is told when one is no longer used.
    drawn_avatars: BTreeMap<usize, Arc<gpui::Image>>,
    /// F34 (STEP 9.8): re-renders the empty state when the connection status changes.
    _status_subscription: Subscription,
    _audience_subscription: Subscription,
    _game_subscription: Subscription,
}

/// What the server lets the local user do has changed: an open context menu checks its entries again.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PermissionsChanged;

impl EventEmitter<PermissionsChanged> for RosterView {}

/// The user asked for the details of the row that is now selected.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ShowDetails;

impl EventEmitter<ShowDetails> for RosterView {}

/// What the server says that can answer a change of a channel.
#[derive(Debug, Clone)]
pub(crate) enum ChannelNews {
    Changed(Box<ChannelState>),
    /// Something was refused. The server does not say what.
    Refused(SharedString),
}

impl EventEmitter<ChannelNews> for RosterView {}

/// The server told about the connection of a user.
#[derive(Debug, Clone)]
pub(crate) struct StatsArrived {
    pub session: u32,
    pub stats: UserStats,
}

impl EventEmitter<StatsArrived> for RosterView {}

/// The server sent its list of bans.
#[derive(Debug, Clone)]
pub(crate) struct BansArrived(pub Vec<Ban>);

impl EventEmitter<BansArrived> for RosterView {}

/// The server answered about the access rules of a channel.
#[derive(Debug, Clone)]
pub(crate) struct AccessRulesArrived(pub RulesAnswer);

impl EventEmitter<AccessRulesArrived> for RosterView {}

/// The server gave the names of registered users, by number.
#[derive(Debug, Clone)]
pub(crate) struct RegisteredNamesArrived(pub Vec<(u32, String)>);

impl EventEmitter<RegisteredNamesArrived> for RosterView {}

/// The server sent the list of its registered users.
#[derive(Debug, Clone)]
pub(crate) struct RegisteredUsersArrived(pub Vec<RegisteredUser>);

impl EventEmitter<RegisteredUsersArrived> for RosterView {}

/// How much memory decoded avatars may take before those out of sight are dropped. They are asked for again when their
/// row comes back.
const AVATAR_MEMORY: usize = 64 * 1024 * 1024;

impl RosterView {
    /// Bugfix: `self_mute`/`self_deaf` seed the toolbar's initial state from `state::Settings` (the
    /// caller's job to read — this type has no `cx` of its own) so a persisted mute survives a
    /// restart, matching the original client's own `bMute`/`bDeaf`. The *server* doesn't learn about
    /// this until an actual connection sends it (`event_loop.rs`'s `NetEvent::ServerConnected` handler).
    pub fn new(net: Rc<NetworkBridge>, sound_engine: Rc<Option<SoundEngine>>, self_mute: bool, self_deaf: bool, cx: &mut Context<Self>) -> Self {
        Self {
            roster: Roster::default(),
            collapsed: BTreeSet::new(),
            selected: None,
            self_mute,
            self_deaf,
            net,
            sound_engine,
            push_to_mute: false,
            speaking_to: Vec::new(),
            reach: None,
            told_audience: Some(None),
            wheel: 0.0,
            last_channel_click: None,
            chat: None,
            session_only_prefs: std::collections::BTreeMap::new(),
            hidden_channels: BTreeSet::new(),
            show_hidden_channels: false,
            // Some tests have no settings.
            hide_empty_channels: cx.try_global::<SettingsStore>().is_some_and(|store| store.settings().hide_empty_channels),
            finder: None,
            pinned_channels: BTreeSet::new(),
            list_focus: cx.focus_handle(),
            row_focus: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            drop_target: None,
            drag_scroll: None,
            later_edits: None,
            visible_users: BTreeSet::new(),
            drawn_avatars: BTreeMap::new(),
            _status_subscription: crate::ui::connection_status::observe(cx),
            _audience_subscription: cx.observe_self(Self::follow_audience),
            _game_subscription: positional_audio::observe(cx, |_, cx| cx.notify()),
        }
    }

    /// F26 (STEP 9.5): expands or collapses `channel_id`'s users and sub-channels (the `collapsed` set
    /// `Roster::visible_rows` already honoured was never written before).
    pub(crate) fn set_collapsed(&mut self, channel_id: u32, collapsed: bool) {
        if collapsed {
            self.collapsed.insert(channel_id);
        } else {
            self.collapsed.remove(&channel_id);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_collapsed(&self, channel_id: u32) -> bool {
        self.collapsed.contains(&channel_id)
    }

    pub(crate) fn selected(&self) -> Option<RowKind> {
        self.selected
    }

    fn visible_rows(&self) -> Vec<crate::state::Row> {
        let none = BTreeSet::new();
        let hidden = if self.show_hidden_channels { &none } else { &self.hidden_channels };
        let selected_channel = match self.selected {
            Some(RowKind::Channel(id)) => Some(id),
            Some(RowKind::User(_) | RowKind::Listener { .. }) | None => None,
        };
        let empty = if self.hide_empty_channels { EmptyChannels::Hidden { except: selected_channel } } else { EmptyChannels::Shown };
        self.roster.visible_rows(RowFilters { collapsed: &self.collapsed, hidden, pinned: &self.pinned_channels, empty, matches: self.matches() })
    }

    /// F06: applies one navigation key — see [`roster_nav`].
    fn navigate(&mut self, key: RosterKey, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.visible_rows();
        let outcome = roster_nav(
            &rows,
            self.selected,
            key,
            &self.collapsed,
            |id| self.roster.channels_with_contents().contains(&id),
            |kind| match kind {
                RowKind::Channel(id) => self.roster.channels.get(&id).and_then(|c| c.parent),
                RowKind::User(session) => self.roster.users.get(&session).map(|u| u.channel_id),
                RowKind::Listener { channel_id, .. } => Some(channel_id),
            },
        );
        match outcome {
            NavOutcome::Select(kind) => {
                self.select(kind);
                if let Some(ix) = rows.iter().position(|row| row.kind == kind) {
                    self.scroll_handle.scroll_to_item(ix, ScrollStrategy::Nearest);
                }
                self.row_focus.focus(window, cx);
            }
            NavOutcome::Collapse(id) => self.set_collapsed(id, true),
            NavOutcome::Expand(id) => self.set_collapsed(id, false),
            NavOutcome::Nothing => {}
        }
        cx.notify();
    }

    /// F06: Enter on a channel joins it (the double-click action); on another user it opens a private
    /// message to them (the context menu's "Send Message...").
    fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected {
            Some(RowKind::Channel(channel_id)) => self.net.move_to_channel(channel_id),
            Some(RowKind::User(session) | RowKind::Listener { session, .. }) if self.roster.my_session != Some(session) => {
                let (view, net) = (cx.entity(), self.net.clone());
                window.defer(cx, move |window, cx| open_message_dialog(window, cx, Recipient::User(session), view, net));
            }
            _ => {}
        }
    }

    /// STEP 8.1: wires in the `ChatView` entity for outgoing private/arbitrary-channel message local
    /// echo — called once from `ui/main_window.rs`'s `RumbleWindow::new`, right after `ChatView` is constructed
    /// (see `chat`'s own field doc for why this can't just be a constructor parameter).
    pub fn set_chat(&mut self, chat: Entity<ChatView>) {
        self.chat = Some(chat);
    }

    /// STEP 8.1: read-only access for `ui::roster_actions`'s private/channel message dialogs — `None`
    /// only in the `#[cfg(test)]` construction path that never calls `set_chat` (there's no window to
    /// send a message from in that test), never during real app use (`ui/main_window.rs` always wires it before
    /// the window can render, let alone a user right-click it).
    pub(crate) fn chat_entity(&self) -> Option<&Entity<ChatView>> {
        self.chat.as_ref()
    }

    pub(crate) fn is_channel_pinned(&self, channel_id: u32) -> bool {
        self.pinned_channels.contains(&channel_id)
    }

    pub(crate) fn is_channel_hidden(&self, channel_id: u32) -> bool {
        self.hidden_channels.contains(&channel_id)
    }

    pub(crate) fn shows_hidden_channels(&self) -> bool {
        self.show_hidden_channels
    }

    pub(crate) fn toggle_hidden_channels(&mut self, cx: &mut Context<Self>) {
        self.show_hidden_channels = !self.show_hidden_channels;
        cx.notify();
    }

    pub(crate) fn hides_empty_channels(&self) -> bool {
        self.hide_empty_channels
    }

    pub(crate) fn toggle_empty_channels(&mut self, cx: &mut Context<Self>) {
        self.hide_empty_channels = !self.hide_empty_channels;
        cx.global_mut::<SettingsStore>().set_hide_empty_channels(self.hide_empty_channels);
        cx.notify();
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

    /// The local preferences for `session`.
    pub fn local_prefs(&self, cx: &App, session: u32) -> LocalUserPrefs {
        let cert_hash = self.roster.users.get(&session).and_then(|user| user.cert_hash.as_deref());
        self.effective_local_prefs(cx, session, cert_hash)
    }

    /// Whether the local user chose "Ignore messages" for `session`.
    pub fn ignores_messages_from(&self, cx: &App, session: u32) -> bool {
        self.local_prefs(cx, session).local_ignore
    }

    /// Persists (or, for an anonymous user, remembers in-session) `prefs` for `session`, and applies
    /// the two prefs with a real-time audio effect (Local Mute/Volume) via the network bridge. Every
    /// write path in `ui::roster_actions` (toggle Local Mute/Ignore, set a nickname, adjust volume)
    /// funnels through here so those two stay in sync with storage rather than each caller remembering
    /// to send both `ConnectionCommand`s itself.
    pub(crate) fn set_local_prefs(&mut self, cx: &mut Context<Self>, session: u32, cert_hash: Option<&str>, prefs: LocalUserPrefs) {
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
        self.net.set_friend(session, prefs.is_friend());
        cx.notify();
    }

    /// Shows that the push-to-mute key is held, or let go of.
    pub(crate) fn set_push_to_mute(&mut self, held: bool, cx: &mut Context<Self>) {
        self.push_to_mute = held;
        cx.notify();
    }

    /// Sends the voice to `targets` from now on, which are those of all the keys held, or to the own channel again if there
    /// are none.
    pub(crate) fn speak_to(&mut self, targets: Vec<SpeechTarget>, cx: &mut Context<Self>) {
        self.speaking_to = targets;
        self.follow_audience(cx);
    }

    #[cfg(test)]
    pub(crate) fn reach(&self) -> Option<&Reach> {
        self.reach.as_ref()
    }

    /// Finds again whom the held keys reach. Runs after every change of this view, because people come, go and move, and
    /// the selection changes, while a key is held.
    fn follow_audience(&mut self, cx: &mut Context<Self>) {
        let reach = (!self.speaking_to.is_empty()).then(|| {
            let server = connection_status::connected_server_key(cx).unwrap_or_default();
            Reach::of(&self.speaking_to, &self.roster, self.selected, &server)
        });
        for channel_id in reach.iter().flat_map(|reach| &reach.unknown) {
            self.request_permissions(*channel_id);
        }
        let audience = reach.as_ref().map(|reach| reach.audience.clone());
        if self.told_audience.as_ref() != Some(&audience) {
            self.net.set_audience(audience.clone());
            self.told_audience = Some(audience);
        }
        if self.reach != reach {
            self.reach = reach;
            cx.notify();
        }
    }

    /// The wheel turned over `session` with Ctrl held (Command on macOS): changes that user's volume.
    fn turn_local_volume(&mut self, session: u32, delta: &gpui::ScrollDelta, cx: &mut Context<Self>) {
        let steps = wheel_steps(&mut self.wheel, delta);
        if steps == 0.0 {
            return;
        }
        let cert_hash = self.roster.users.get(&session).and_then(|user| user.cert_hash.clone());
        let mut prefs = self.effective_local_prefs(cx, session, cert_hash.as_deref());
        prefs.local_volume = valid_volume((prefs.local_volume / WHEEL_VOLUME_STEP).round() * WHEEL_VOLUME_STEP + steps * WHEEL_VOLUME_STEP);
        self.set_local_prefs(cx, session, cert_hash.as_deref(), prefs);
    }

    /// STEP 8.1: re-applies this user's persisted Local Mute/Volume to the network thread's per-session
    /// state. Needed because `drive_connection` resets both on every reconnect (a session id is only
    /// valid for the connection it was assigned in) while `state::Settings::local_user_prefs` (keyed by
    /// certificate hash) persists across them — called from the event loop (`event_loop.rs`) whenever a
    /// `UserState` carrying a `hash` is folded. A cheap no-op if nothing's actually changed (both
    /// `ConnectionCommand`s just overwrite/no-op the same already-correct value in `drive_connection`).
    pub fn reapply_local_prefs(&self, cx: &App, session: u32) {
        let Some(cert_hash) = self.roster.users.get(&session).and_then(|u| u.cert_hash.as_deref()) else { return };
        let prefs = self.effective_local_prefs(cx, session, Some(cert_hash));
        self.net.set_local_mute(session, prefs.local_mute);
        self.net.set_local_volume(session, prefs.local_volume);
        self.net.set_friend(session, prefs.is_friend());
    }

    /// Forgets this view's per-session state for a departed user (upstream Mumble PR #7402: the server
    /// recycles session ids) — called from `event_loop.rs`'s `NetEvent::UserRemove` handler.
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

    /// Bugfix: read access for `event_loop.rs`'s `NetEvent::ServerConnected` handler, which re-sends the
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
    /// the tree's current index to the linked user/channel. Does *not* scroll the tree to the row, which
    /// [`Self::reveal`] does.
    pub fn select(&mut self, kind: RowKind) {
        self.selected = Some(kind);
        // Asked now, so the row's context menu usually has its answer when it opens.
        let channel_id = match kind {
            RowKind::Channel(id) => Some(id),
            RowKind::User(session) => self.roster.users.get(&session).map(|user| user.channel_id),
            RowKind::Listener { channel_id, .. } => Some(channel_id),
        };
        if let Some(channel_id) = channel_id {
            self.request_permissions(channel_id);
        }
    }

    /// Moves the selection from the row of somebody who has stopped listening to the channel, so that the tree keeps a row
    /// the keyboard can reach.
    fn leave_ended_listening(&mut self) {
        if let Some(RowKind::Listener { session, channel_id }) = self.selected {
            if !self.roster.is_listener(session, channel_id) {
                self.selected = Some(RowKind::Channel(channel_id));
            }
        }
    }

    /// Selects a row and shows its details in the panel at the right.
    pub(crate) fn show_details(&mut self, kind: RowKind, cx: &mut Context<Self>) {
        self.select(kind);
        cx.emit(ShowDetails);
        cx.notify();
    }

    /// Asks for the avatars of `sessions` that the server only announced.
    pub(crate) fn request_avatars(&mut self, sessions: impl IntoIterator<Item = u32>) {
        let users = &mut self.roster.users;
        let wanted: Vec<u32> =
            sessions.into_iter().filter(|session| users.get_mut(session).is_some_and(|user| user.avatar.start_request())).collect();
        if !wanted.is_empty() {
            self.net.request_content(ContentRequest::Avatars(wanted));
        }
    }

    /// Asks for the avatar and the comment of `session`, where the server only announced them.
    pub(crate) fn request_user_content(&mut self, session: u32) {
        self.request_avatars([session]);
        if self.roster.users.get_mut(&session).is_some_and(|user| user.comment.start_request()) {
            self.net.request_content(ContentRequest::Comment(session));
        }
    }

    /// Asks for the description of `channel_id`, where the server only announced it.
    pub(crate) fn request_channel_description(&mut self, channel_id: u32) {
        if self.roster.channels.get_mut(&channel_id).is_some_and(|channel| channel.description.start_request()) {
            self.net.request_content(ContentRequest::Description(channel_id));
        }
    }

    /// Notes which users' rows are on screen and asks for their avatars.
    fn show_users(&mut self, sessions: BTreeSet<u32>) {
        self.request_avatars(sessions.iter().copied());
        self.visible_users = sessions;
    }

    /// Drops the avatars out of sight when all together take more than `limit`, and tells gpui to forget the decoded
    /// form of every avatar nobody holds any more.
    fn trim_avatars(&mut self, limit: usize, cx: &mut App) {
        let loaded = |users: &BTreeMap<u32, User>| users.values().filter_map(|user| user.avatar.value()).map(crate::state::Avatar::decoded_size).sum::<usize>();
        if loaded(&self.roster.users) > limit {
            for (session, user) in &mut self.roster.users {
                let in_use = self.visible_users.contains(session) || user.talking.is_some() || self.selected.and_then(RowKind::session) == Some(*session);
                if !in_use {
                    user.avatar.unload();
                }
            }
        }
        for avatar in self.roster.users.values().filter_map(|user| user.avatar.value()) {
            self.drawn_avatars.entry(Arc::as_ptr(avatar.image()) as usize).or_insert_with(|| avatar.image().clone());
        }
        self.drawn_avatars.retain(|_, image| {
            let used = Arc::strong_count(image) > 1;
            if !used {
                image.clone().remove_asset(cx);
            }
            used
        });
    }

    /// Asks the server what the local user may do in `channel_id`, unless that is known or already asked.
    pub(crate) fn request_permissions(&mut self, channel_id: u32) {
        if self.roster.start_permission_request(channel_id) {
            self.net.query_permissions(channel_id);
        }
    }

    /// Keeps the permissions of the local user's own channel known.
    pub fn request_own_channel_permissions(&mut self) {
        if let Some(channel_id) = self.roster.my_channel_id() {
            self.request_permissions(channel_id);
        }
    }

    /// Folds what the server says about a channel.
    pub fn apply_channel_state(&mut self, state: ChannelState, cx: &mut Context<Self>) {
        self.roster.apply_channel_state(&state);
        cx.emit(ChannelNews::Changed(Box::new(state)));
        cx.notify();
    }

    /// Folds the server's answer about `channel_id`.
    pub fn apply_permissions(&mut self, channel_id: u32, permissions: Permissions, cx: &mut Context<Self>) {
        self.roster.apply_permissions(channel_id, permissions);
        self.follow_audience(cx);
        cx.emit(PermissionsChanged);
    }

    /// The server's permissions changed: forgets them all and asks again for what is on screen.
    pub fn drop_permissions(&mut self, cx: &mut Context<Self>) {
        self.roster.permissions.clear();
        self.request_permissions(ROOT_CHANNEL);
        self.request_own_channel_permissions();
        cx.emit(PermissionsChanged);
    }

    /// Clears everything a fresh connection should start from scratch with (a stale roster from a
    /// previous session, a selection pointing at a channel/user that no longer exists). Deliberately
    /// leaves `self_mute`/`self_deaf` alone — those are a standing local preference, not connection state
    /// (the original re-applies the same mute/deafen state to every new connection too).
    pub fn reset(&mut self) {
        self.reset_for_reconnection();
        self.finder = None;
        self.collapsed.clear();
        self.hidden_channels.clear();
        self.pinned_channels.clear();
    }

    /// Lets go of what belongs to a window, before it closes.
    pub(crate) fn leave_window(&mut self) {
        self.finder = None;
    }

    /// Clears what belongs to a dropped connection that is being made again: the server sends its channels and users
    /// anew, and every user has a new session. Which channels are collapsed, hidden or pinned stays (STEP 9.21).
    pub fn reset_for_reconnection(&mut self) {
        self.roster = Roster::default();
        self.told_audience = None;
        self.selected = None;
        if let Some(finder) = &mut self.finder {
            finder.forget_selection();
        }
        self.last_channel_click = None;
        self.later_edits = None;
        self.session_only_prefs.clear();
    }

    /// The sound of the user's own mute and deafen.
    fn play(&self, event: SoundEvent, cx: &App) {
        let notices = &cx.global::<SettingsStore>().settings().notices;
        if let Some(engine) = self.sound_engine.as_ref().as_ref().filter(|_| notices.ways(NoticeKind::OwnMute).sound) {
            engine.play(event, notices.volume);
        }
    }

    /// Mirrors `MainWindow::on_qaAudioMute_triggered` (`mumble/src/mumble/MainWindow.cpp:2789-2806`):
    /// unmuting while deafened clears *both* flags and plays `SelfUndeaf` (not `SelfUnmute`); unmuting
    /// otherwise just clears mute; muting never touches the deafen flag.
    ///
    /// `pub(crate)` (STEP 9): also called from `ui/main_window.rs`'s `ShortcutAction::MuteSelf` dispatch, not just
    /// the toolbar button below.
    pub(crate) fn toggle_self_mute(&mut self, cx: &mut App) {
        if self.self_mute {
            self.self_mute = false;
            self.net.set_self_mute(false);
            if self.self_deaf {
                self.self_deaf = false;
                self.net.set_self_deaf(false);
                cx.global_mut::<SettingsStore>().set_self_deaf(false);
                self.play(SoundEvent::SelfUndeaf, cx);
            } else {
                self.play(SoundEvent::SelfUnmute, cx);
            }
        } else {
            self.self_mute = true;
            self.net.set_self_mute(true);
            self.play(SoundEvent::SelfMute, cx);
        }
        // Bugfix: persists so a restart remembers this — see `Settings::self_mute`'s doc.
        cx.global_mut::<SettingsStore>().set_self_mute(self.self_mute);
    }

    /// Mirrors `MainWindow::on_qaAudioDeaf_triggered` (`mumble/src/mumble/MainWindow.cpp:2814-2850`):
    /// deafening also force-mutes (you can't hear yourself either way), always playing `SelfDeaf`;
    /// undeafening only clears the deafen flag — the original does *not* auto-unmute, so a still-muted
    /// user stays muted after undeafening and needs a separate mute-button click to unmute.
    ///
    /// `pub(crate)` (STEP 9): also called from `ui/main_window.rs`'s `ShortcutAction::DeafenSelf` dispatch, not
    /// just the toolbar button below.
    pub(crate) fn toggle_self_deaf(&mut self, cx: &mut App) {
        if self.self_deaf {
            self.self_deaf = false;
            self.net.set_self_deaf(false);
            self.play(SoundEvent::SelfUndeaf, cx);
        } else {
            self.self_deaf = true;
            self.self_mute = true;
            self.net.set_self_deaf(true);
            self.net.set_self_mute(true);
            self.play(SoundEvent::SelfDeaf, cx);
        }
        // Bugfix: persists both — deafening also force-mutes, see this method's own doc above.
        cx.global_mut::<SettingsStore>().set_self_deaf(self.self_deaf);
        cx.global_mut::<SettingsStore>().set_self_mute(self.self_mute);
    }
}

/// What a notch of the wheel changes a user's volume by, as the slider of the volume dialog does.
const WHEEL_VOLUME_STEP: f32 = 0.05;

/// The whole volume steps in `delta`; the rest of a slow or smooth movement waits in `rest`.
fn wheel_steps(rest: &mut f32, delta: &gpui::ScrollDelta) -> f32 {
    /// What a touchpad moves for one step.
    const PIXELS: f32 = 40.0;
    /// What most systems count for a notch. Some let the user choose, so a whole line is a notch too.
    const LINES: f32 = 3.0;
    *rest += match delta {
        gpui::ScrollDelta::Lines(lines) if lines.y.abs() >= 1.0 => {
            *rest = 0.0;
            lines.y.signum()
        }
        gpui::ScrollDelta::Lines(lines) => lines.y / LINES,
        gpui::ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / PIXELS,
    };
    let steps = rest.trunc();
    *rest -= steps;
    steps
}

impl Render for RosterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.trim_avatars(AVATAR_MEMORY, cx);
        self.leave_ended_listening();
        self.search(cx);
        let rows = self.visible_rows();
        let finder = self.finder_element(&rows, cx);
        let tree = TreeFacts {
            with_contents: self.roster.channels_with_contents(),
            linked: self.roster.my_channel_id().map(|mine| self.roster.linked_with(mine)).unwrap_or_default(),
        };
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
            .child(transmit_indicator_row(self, cx))
            // F34 (STEP 9.8): no channel yet (not connected, connecting, or joining) shows what is going on
            // instead of a blank sidebar.
            .when(self.roster.channels.is_empty(), |el| el.child(empty_state_element(&crate::ui::connection_status::current(cx), &self.net, cx)))
            .children(finder)
            .when(!self.roster.channels.is_empty(), |el| el.child({
                let net = self.net.clone();
                // F06 (STEP 9.5): the list is keyboard-operable — see `init`'s bindings and `roster_nav`.
                div()
                    .id("roster-list")
                    .debug_selector(|| "roster-list".to_string())
                    .key_context(ROSTER_CONTEXT)
                    .track_focus(&self.list_focus)
                    // A Tab stop only while no row holds the focus itself (the selected row is one then).
                    .tab_stop(self.selected.is_none())
                    .role(gpui::accesskit::Role::Tree)
                    .aria_label("Channels and users")
                    .flex_1()
                    .size_full()
                    .on_drag_move(cx.listener(|this, event, _window, cx| this.scroll_while_dragging(event, cx)))
                    .on_action(cx.listener(|this, _: &SelectPrevRow, window, cx| this.navigate(RosterKey::Up, window, cx)))
                    .on_action(cx.listener(|this, _: &SelectNextRow, window, cx| this.navigate(RosterKey::Down, window, cx)))
                    .on_action(cx.listener(|this, _: &SelectFirstRow, window, cx| this.navigate(RosterKey::Home, window, cx)))
                    .on_action(cx.listener(|this, _: &SelectLastRow, window, cx| this.navigate(RosterKey::End, window, cx)))
                    .on_action(cx.listener(|this, _: &CollapseOrParent, window, cx| this.navigate(RosterKey::Left, window, cx)))
                    .on_action(cx.listener(|this, _: &ExpandOrChild, window, cx| this.navigate(RosterKey::Right, window, cx)))
                    .on_action(cx.listener(|this, _: &ActivateRow, window, cx| this.activate_selected(window, cx)))
                    .child(
                uniform_list("roster-rows", rows.len(), move |range, _window, cx| {
                    let users = rows[range.clone()].iter().filter_map(|row| match row.kind {
                        RowKind::User(session) => Some(session),
                        // A listener's row has no avatar.
                        RowKind::Channel(_) | RowKind::Listener { .. } => None,
                    });
                    let users = users.collect();
                    view.update(cx, |view, _| view.show_users(users));
                    range
                        .map(|ix| {
                            let row = rows[ix];
                            let is_open = rows.get(ix + 1).is_some_and(|next| next.depth > row.depth);
                            let element = render_row(row, &tree, view.clone(), net.clone(), cx);
                            dragging::drop_place(row.kind, is_open, px(16.0 * row.depth as f32), element, view.clone(), cx)
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.scroll_handle)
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
                    )
            }))
    }
}

/// What the roster says while it has no channel to show (F34, STEP 9.8, review: "When disconnected the
/// sidebar is blank").
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RosterEmptyState {
    pub title: String,
    pub detail: &'static str,
    pub offer: EmptyOffer,
}

/// The buttons below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmptyOffer {
    Nothing,
    /// Opens the server list.
    Connect,
    /// Gives up the first attempt.
    Cancel,
    /// Try at once, or give up. Trying is greyed while an attempt runs: without its button, "Cancel" would come below the pointer.
    Reconnect { is_waiting: bool },
}

pub(crate) fn roster_empty_state(status: &crate::ui::connection_status::ConnectionStatus) -> RosterEmptyState {
    use crate::ui::connection_status::Phase;
    let line = || status.status_line(None).unwrap_or_default();
    let (title, detail, offer) = match status.shown_phase() {
        // A failure keeps its reason in the title bar; here it is simply "not connected".
        Phase::Idle | Phase::ConnectFailed { .. } | Phase::ConnectionLost { .. } => {
            ("Not connected".to_string(), "Connect to a server to see its channels and users.", EmptyOffer::Connect)
        }
        Phase::Connecting => (line(), "Channels and users appear here once you're connected.", EmptyOffer::Cancel),
        // The question about the certificate can be answered with no.
        Phase::AwaitingTrust => (line(), "Channels and users appear here once you're connected.", EmptyOffer::Nothing),
        Phase::Reconnecting { next_attempt, .. } => {
            (line(), "Channels and users come back once you're connected again.", EmptyOffer::Reconnect { is_waiting: next_attempt.is_some() })
        }
        // `ServerConnected` comes before the channel list.
        Phase::Connected => ("Joining the server…".to_string(), "Channels and users appear here in a moment.", EmptyOffer::Nothing),
    };
    RosterEmptyState { title, detail, offer }
}

fn empty_state_element(status: &crate::ui::connection_status::ConnectionStatus, net: &Rc<NetworkBridge>, cx: &App) -> impl IntoElement {
    let state = roster_empty_state(status);
    let muted = crate::ui::colors::status_text_on(cx.theme().muted_foreground, cx.theme().sidebar, cx);
    let button = |id: &'static str, label| Button::new(id).debug_selector(move || id.to_string()).small().label(label);
    let buttons = match state.offer {
        EmptyOffer::Nothing => Vec::new(),
        EmptyOffer::Connect => vec![button("roster-empty-connect", "Connect…").on_click(|_, window, cx| {
            window.dispatch_action(Box::new(crate::ui::app_menu::OpenServerList), cx);
        })],
        EmptyOffer::Cancel => {
            let net = net.clone();
            vec![button("roster-empty-cancel", "Cancel").on_click(move |_, _, cx| crate::ui::connecting::cancel(&net, cx))]
        }
        EmptyOffer::Reconnect { is_waiting } => {
            let (net, net_to_leave) = (net.clone(), net.clone());
            vec![
                button("roster-empty-reconnect", "Reconnect now").w_full().disabled(!is_waiting).on_click(move |_, _, _| net.reconnect_now()),
                // A reconnection ends with the event that this causes; `connecting::cancel` would make that event sound like a
                // second disconnection.
                button("roster-empty-cancel", "Cancel").w_full().on_click(move |_, _, _| net_to_leave.disconnect()),
            ]
        }
    };
    v_flex()
        .id("roster-empty")
        .debug_selector(|| "roster-empty".to_string())
        // Plain strings are not in GPUI's accessibility tree: the group carries the same words.
        .role(gpui::Role::Group)
        .aria_label(state.title.clone())
        .aria_description(state.detail)
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .p_4()
        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(cx.theme().foreground).text_center().child(state.title))
        .child(div().text_sm().text_color(muted).text_center().child(state.detail))
        .children(status.reconnection_line(Instant::now()).map(|line| div().text_sm().text_color(muted).text_center().child(line)))
        .when(!buttons.is_empty(), |el| el.child(v_flex().mt_1().gap_2().children(buttons)))
}

/// What the transmit indicator under the roster toolbar says (UX-04, STEP 9.5, review F04): push-to-talk is
/// the default mode, and nothing on screen used to show the mode, the key, or that you are being heard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TransmitIndicator {
    pub label: String,
    /// The local user is sending voice right now (the roster's own `talking` flag for the local session,
    /// which `net::voice` reports from what is actually transmitted, not from the raw key state).
    pub transmitting: bool,
}

/// Why the local user's microphone is silent, if it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Silence {
    No,
    Muted,
    /// By the push-to-mute key.
    KeyHeld,
}

pub(crate) fn transmit_indicator(mode: TransmitMode, ptt: TalkKey<'_>, silence: Silence, reach: Option<&Reach>, transmitting: bool) -> TransmitIndicator {
    let label = if silence == Silence::Muted {
        "Muted".to_string()
    } else if silence == Silence::KeyHeld {
        "Muted while you hold the key".to_string()
    } else if let Some(reach) = reach {
        reach_text(reach)
    } else if transmitting {
        "Talking".to_string()
    } else {
        match mode {
            TransmitMode::Ptt => match ptt {
                TalkKey::Own(combo) => format!("Hold {} to talk", crate::ui::keystroke_capture::format_combo(combo)),
                // Its text may be a whole sentence, in the language of the desktop.
                TalkKey::Desktop(key) => format!("Push-to-talk: {key}"),
                TalkKey::None => "Push-to-talk: no key set".to_string(),
            },
            TransmitMode::Voice => "Voice activation".to_string(),
            TransmitMode::Continuous => "Continuous transmission".to_string(),
        }
    };
    TransmitIndicator { label, transmitting: transmitting && silence == Silence::No }
}

/// Whom the whisper and shout keys held now reach, in words.
fn reach_text(reach: &Reach) -> String {
    /// More names than this do not fit.
    const MOST_NAMES: usize = 3;
    let names = |names: &[String]| {
        let rest = names.len().saturating_sub(MOST_NAMES - 1);
        if names.len() <= MOST_NAMES {
            in_words(names.iter().map(String::as_str))
        } else {
            in_words(names[..MOST_NAMES - 1].iter().map(String::as_str).chain([format!("{rest} others").as_str()]))
        }
    };
    match (reach.users.is_empty(), reach.channels.is_empty()) {
        (true, true) if reach.refused => "Not allowed to whisper".to_string(),
        (true, true) => "This key reaches nobody".to_string(),
        (false, true) => format!("Whispering to {}", names(&reach.users)),
        (true, false) => format!("Shouting to {}", names(&reach.channels)),
        (false, false) => format!("Speaking to {}", names(&[reach.users.as_slice(), reach.channels.as_slice()].concat())),
    }
}

/// The transmit indicator row: a mic icon and [`transmit_indicator`]'s text. While transmitting the text
/// says "Talking" in bold and the row gets the selected-row background — the state never depends on
/// colour alone.
fn transmit_indicator_row(view: &RosterView, cx: &App) -> impl IntoElement {
    // `try_global`: some window-level tests render the roster without a `SettingsStore`.
    let mode = cx.try_global::<SettingsStore>().map_or(TransmitMode::Ptt, |store| store.settings().voice_options.transmit_mode);
    let transmitting = view.roster.my_session.and_then(|session| view.roster.users.get(&session)).is_some_and(|user| user.talking.is_some());
    let silence = match (view.self_mute, view.push_to_mute) {
        (true, _) => Silence::Muted,
        (false, true) => Silence::KeyHeld,
        (false, false) => Silence::No,
    };
    let indicator = transmit_indicator(mode, talk_key(cx), silence, view.reach.as_ref(), transmitting);
    let icon_path = match (silence, &view.reach) {
        (Silence::Muted | Silence::KeyHeld, _) => "icons/rumble/mic-off.svg",
        (Silence::No, Some(reach)) if reach.audience.is_empty() => "icons/rumble/mic-off.svg",
        (Silence::No, Some(reach)) if reach.channels.is_empty() => crate::ui::WHISPER_ICON,
        (Silence::No, Some(_)) => crate::ui::SHOUT_ICON,
        (Silence::No, None) => "icons/rumble/mic.svg",
    };
    h_flex()
        .id("transmit-indicator")
        .debug_selector(|| "transmit-indicator".to_string())
        .gap_1p5()
        .px_3()
        .py_1()
        .items_center()
        .text_sm()
        .border_b_1()
        .border_color(cx.theme().sidebar_border)
        .text_color(cx.theme().sidebar_foreground)
        .when(indicator.transmitting, |this| this.bg(cx.theme().sidebar_accent).text_color(cx.theme().sidebar_accent_foreground).font_weight(FontWeight::BOLD))
        .child(Icon::empty().path(icon_path))
        .child(div().min_w_0().text_ellipsis().child(indicator.label.clone()))
        // Names can be longer than the row.
        .when(view.reach.is_some(), |row| row.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(indicator.label.clone()).build(window, cx)))
}

/// Icon paths recycled from the original client's toolbar (STEP 5.1): `gpui-component`'s bundled
/// `IconName` set has no mic/volume icon at all (checked the full enum), so these ride
/// `ui::assets::Assets`'s custom entries instead — see that module's doc.
fn mute_button(self_mute: bool, view: Entity<RosterView>) -> Button {
    let icon_path = if self_mute { "icons/rumble/mic-off.svg" } else { "icons/rumble/mic.svg" };
    Button::new("self-mute-toggle")
        .icon(Icon::empty().path(icon_path))
        .tooltip(if self_mute { "Unmute" } else { "Mute" })
        // F05 (STEP 9.5): an icon-only button has no accessible name unless given one (GPUI Kit's `Button`
        // names itself from `.label()` only; the tooltip becomes its description). A toggle keeps one name
        // and exposes its state as pressed/not pressed instead of `aria_selected`.
        .accessibility_label("Mute")
        .toggled(self_mute)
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
        .accessibility_label("Deafen")
        .toggled(self_deaf)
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
        .accessibility_label("Disconnect")
        .disabled(!connected)
        .on_click(move |_, _, cx| crate::ui::connecting::disconnect(&net, cx))
}

/// What the rows need to know about the whole tree, found once for all of them.
struct TreeFacts {
    /// See [`Roster::channels_with_contents`].
    with_contents: HashSet<u32>,
    /// The channels linked with the local user's own.
    linked: BTreeSet<u32>,
}

/// The accessible name of a channel row, with the states it shows.
fn channel_row_label(name: &str, marks: ChannelMarks) -> String {
    let marks = [(marks.collapsed, "collapsed"), (marks.locked, "can't enter"), (marks.linked, "linked with your channel"), (marks.has_description, "has a description"), (marks.hidden, "hidden")];
    marks.iter().filter(|(shown, _)| *shown).fold(format!("{name}, channel"), |label, (_, mark)| format!("{label}, {mark}"))
}

/// What a channel row shows beside the name.
#[derive(Debug, Clone, Copy, Default)]
struct ChannelMarks {
    collapsed: bool,
    hidden: bool,
    locked: bool,
    /// Linked with the local user's channel, directly or through others.
    linked: bool,
    has_description: bool,
}

/// The accessible name of a user row (F06/F08): the name plus the states the row shows as icons or a
/// ring, so a screen reader hears them too. The own row also says when voice goes through TCP, as its
/// transport icon shows (WP-R02 part 2; since STEP 9.8 nothing is said over UDP, where no icon is shown
/// either); other rows never do.
pub(crate) fn user_row_label(user: &crate::state::User, is_self: bool, prefs: &LocalUserPrefs, transport: Option<VoiceTransportState>) -> String {
    let mut label = user.name.clone();
    match prefs.other_name(&user.name) {
        Some(OtherName::Nickname(name)) => label.push_str(&format!(", nickname {name}")),
        Some(OtherName::AddedAs(name)) => label.push_str(&format!(", added as {name}")),
        None => {}
    }
    if is_self {
        label.push_str(" (you)");
    }
    match (super::voice_icon(user.talking, is_self), user.talking) {
        (Some(icon), _) => label.push_str(&format!(", {}", icon.label.to_lowercase())),
        (None, Some(_)) => label.push_str(", talking"),
        (None, None) => {}
    }
    if user.deaf || user.self_deaf {
        label.push_str(", deafened");
    } else if user.mute || user.self_mute {
        label.push_str(", muted");
    }
    if user.recording {
        label.push_str(", recording");
    }
    if user.comment.exists() {
        label.push_str(", has a comment");
    }
    for icon in super::local_pref_icons(prefs) {
        label.push_str(", ");
        label.push_str(&icon.label.to_lowercase());
    }
    if prefs.changes_volume() {
        label.push_str(&format!(", volume {}", super::percent_text(prefs.local_volume)));
    }
    if let Some(spoken) = transport.filter(|_| is_self).and_then(transport_spoken) {
        label.push_str(", ");
        label.push_str(spoken);
    }
    label
}

/// The voice transport icon on the own user row (WP-R02 part 2, R-D1; R-D2 as amended by the owner on
/// 2026-12-06): `cable`, shown only while voice goes through TCP. Over UDP, the normal case, there is no
/// icon. A pre-1.5 server never reports a transport at all (`net::bridge`), so it shows none either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TransportIcon {
    pub path: &'static str,
    pub tone: TransportIconTone,
    pub tooltip: &'static str,
}

/// The icon for `state`, or `None` while voice goes over UDP.
pub(crate) fn transport_icon(state: VoiceTransportState) -> Option<TransportIcon> {
    let tone = match state {
        VoiceTransportState::Udp { .. } => return None,
        VoiceTransportState::Fallback(_) => TransportIconTone::Warning,
        VoiceTransportState::Forced => TransportIconTone::Normal,
    };
    Some(TransportIcon { path: "icons/rumble/cable.svg", tone, tooltip: transport_tooltip(state)? })
}

/// The icon's tooltip: why voice goes through TCP. `None` over UDP (no icon).
pub(crate) fn transport_tooltip(state: VoiceTransportState) -> Option<&'static str> {
    Some(match state {
        VoiceTransportState::Udp { .. } => return None,
        VoiceTransportState::Fallback(FallbackReason::RememberedBroken) => {
            "Voice through TCP: UDP did not work with this server last time. Checking UDP again in the background."
        }
        VoiceTransportState::Fallback(FallbackReason::CannotSend) => {
            "Voice through TCP: UDP packets cannot be sent to the server. Checking UDP again in the background."
        }
        VoiceTransportState::Fallback(FallbackReason::CannotReceive) => {
            "Voice through TCP: UDP packets cannot be received from the server. Checking UDP again in the background."
        }
        VoiceTransportState::Fallback(FallbackReason::CannotSendOrReceive) => {
            "Voice through TCP: UDP packets cannot be sent to or received from the server. Checking UDP again in the background."
        }
        VoiceTransportState::Fallback(FallbackReason::Other) => {
            "Voice through TCP: UDP does not work with this server. Checking UDP again in the background."
        }
        VoiceTransportState::Forced => "Voice through TCP: Force TCP mode is on in the Network settings.",
    })
}

/// The chat line for an automatic transport transition (WP-R02 part 2, R-D6), upstream's sentences
/// (`ServerHandler.cpp`, shown there as a message box). `None` for anything that is not an automatic
/// fallback or return: the start of a connection (also on the tunnel for a remembered server) and every
/// Force TCP change pass without a line.
pub(crate) fn transport_chat_line(state: VoiceTransportState, transition: Option<TransportTransition>) -> Option<&'static str> {
    match (transition?, state) {
        (TransportTransition::Recovered, _) => {
            Some("UDP packets can be sent to and received from the server. Switching back to UDP mode.")
        }
        (TransportTransition::FellBack { .. }, VoiceTransportState::Fallback(reason)) => Some(match reason {
            FallbackReason::CannotSend => "UDP packets cannot be sent to the server. Switching to TCP mode.",
            FallbackReason::CannotReceive => "UDP packets cannot be received from the server. Switching to TCP mode.",
            FallbackReason::CannotSendOrReceive => {
                "UDP packets cannot be sent to or received from the server. Switching to TCP mode."
            }
            FallbackReason::RememberedBroken | FallbackReason::Other => "UDP does not work with the server. Switching to TCP mode.",
        }),
        (TransportTransition::FellBack { .. }, VoiceTransportState::Udp { .. } | VoiceTransportState::Forced) => None,
    }
}

/// The transport in the own row's accessible name: shorter than the tooltip, read on every focus. `None`
/// over UDP, matching the icon, which is not shown then.
fn transport_spoken(state: VoiceTransportState) -> Option<&'static str> {
    match state {
        VoiceTransportState::Udp { .. } => None,
        VoiceTransportState::Fallback(_) => Some("voice over TCP (fallback)"),
        VoiceTransportState::Forced => Some("voice over TCP (Force TCP)"),
    }
}

fn render_row(row: crate::state::Row, tree: &TreeFacts, view: Entity<RosterView>, net: Rc<NetworkBridge>, cx: &App) -> AnyElement {
    let this = view.read(cx);
    let roster = &this.roster;
    let is_selected = this.selected == Some(row.kind);
    let indent = px(16.0 * row.depth as f32);
    let row_kind = row.kind;
    let row_focus = is_selected.then(|| this.row_focus.clone());

    match row_kind {
        RowKind::Listener { session, channel_id } => render_listener((session, channel_id), indent, view, net, cx),
        RowKind::Channel(channel_id) => {
            let name = roster.channel_display_name(channel_id).unwrap_or_default().to_string();
            let has_children = tree.with_contents.contains(&channel_id);
            // A search looks into collapsed channels.
            let collapsed = this.matches().is_none() && this.collapsed.contains(&channel_id);
            // Only listed while "Show hidden channels" is on.
            let hidden = this.is_channel_hidden(channel_id);
            let channel = roster.channels.get(&channel_id);
            let locked = channel.is_some_and(Channel::is_locked);
            let linked = tree.linked.contains(&channel_id);
            let has_description = channel.is_some_and(|channel| channel.description.exists());
            let foreground = if hidden { cx.theme().muted_foreground } else { cx.theme().secondary_foreground };
            let list_item = ListItem::new(("roster-channel", channel_id as u64))
                .w_full()
                .selected(is_selected)
                .pl(indent)
                .accessibility_label(channel_row_label(&name, ChannelMarks { collapsed: has_children && collapsed, hidden, locked, linked, has_description }))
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
                        // F26 (STEP 9.5): expand/collapse chevron for a channel with users or sub-channels; an
                        // empty slot of the same width otherwise, so names stay aligned. Its own click must not
                        // also select or (as a double-click) join the row.
                        .child(collapse_toggle(channel_id, has_children, collapsed, view.clone(), cx))
                        // STEP 5.5: a folder icon reads as a filesystem directory ("Cartella di utenti"),
                        // not a chat channel — a people/group icon carries the right meaning. Vendored
                        // (see `ui::assets`'s doc) since `gpui-component`'s `IconName` has no such icon.
                        .child(Icon::empty().path("icons/rumble/users.svg").flex_none().text_color(foreground))
                        // The name takes the room, so that the icons after it are at the right edge in every row.
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::BOLD)
                                .text_color(foreground)
                                .child(name.clone()),
                        )
                        .children(hidden.then(|| {
                            div()
                                .id("hidden-channel")
                                .flex_none()
                                .child(Icon::new(IconName::EyeOff).text_color(foreground))
                                .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Hidden").build(window, cx))
                        }))
                        .children(linked.then(|| {
                            div()
                                .id("linked-channel")
                                .flex_none()
                                .child(Icon::empty().path("icons/rumble/link.svg").text_color(foreground))
                                .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Linked with your channel").build(window, cx))
                        }))
                        .children(locked.then(|| {
                            div()
                                .id("locked-channel")
                                .flex_none()
                                .child(Icon::empty().path("icons/rumble/lock.svg").text_color(foreground))
                                .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("You can't enter this channel").build(window, cx))
                        }))
                        .child(details_column(has_description.then(|| details_icon(row_kind, "Description", foreground, view.clone())))),
                );
            // The root stays where it is.
            let list_item = if channel_id == ROOT_CHANNEL {
                list_item
            } else {
                dragging::draggable(list_item, dragging::Dragged { kind: row_kind, name: name.into() }, view.clone())
            };
            // STEP 8.1: right-click context menu — see `ui::roster_actions::channel_menu`'s doc for its content.
            wrap_with_context_menu(("roster-channel-menu", channel_id as u64), list_item, row_focus, {
                let view = view.clone();
                let net = net.clone();
                move |menu, window, cx| roster_actions::channel_menu(menu, window, cx, view.clone(), net.clone(), channel_id)
            })
        }
        RowKind::User(session) => {
            let user = roster.users.get(&session);
            let name = user.map(|u| u.name.clone()).unwrap_or_default();
            let talking = user.is_some_and(|u| u.talking.is_some());
            let voice_icon = user.and_then(|u| super::voice_icon(u.talking, roster.my_session == Some(session)));
            let status_icon = user.and_then(super::user_status_icon_path);
            let prefs = this.effective_local_prefs(cx, session, user.and_then(|u| u.cert_hash.as_deref()));
            let row_label = user.map(|u| user_row_label(u, roster.my_session == Some(session), &prefs, roster.voice_transport)).unwrap_or_default();
            let position = positional_audio::mark(cx).filter(|_| roster.my_session == Some(session));
            let row_label = position.iter().fold(row_label, |label, mark| format!("{label}, {}", mark.spoken));
            let avatar = user.and_then(|u| u.avatar.value()).map(|avatar| avatar.image().clone());
            let is_self = roster.my_session == Some(session);
            let transport = roster.voice_transport.filter(|_| is_self).and_then(transport_icon);
            let list_item = ListItem::new(("roster-user", session as u64))
                .w_full()
                .selected(is_selected)
                .pl(indent)
                .accessibility_label(row_label)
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
                                .flex_none()
                                .placeholder(Icon::new(IconName::CircleUser).text_color(cx.theme().muted_foreground))
                                .when_some(avatar, |avatar, image| avatar.src(image))
                                .with_size(Size::Small)
                                .when(talking, |el| el.border_2().border_color(crate::ui::colors::talking_ring(cx))),
                        )
                        // STEP 9.5 (F08): a talking user's name is also bold, so the state isn't carried by
                        // the ring's colour alone (the row's accessible name says "talking" too).
                        // The names take the room, so that the icons after them are at the right edge, as in the
                        // rows of the channels.
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1p5()
                                .child(div().min_w_0().truncate().when(talking, |el| el.font_weight(FontWeight::BOLD)).child(name.clone()))
                                .children(prefs.other_name(&name).map(|other| {
                                    div().min_w_0().truncate().text_color(cx.theme().muted_foreground).child(other.text().to_string())
                                })),
                        )
                        .children(user.is_some_and(|user| user.recording).then(|| super::recording_mark(("roster-recording", u64::from(session)).into(), cx)))
                        .children(voice_icon.map(|icon| {
                            div()
                                .id(icon.path)
                                .flex_none()
                                .child(Icon::empty().path(icon.path).text_color(cx.theme().sidebar_foreground))
                                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(icon.label).build(window, cx))
                        }))
                        // What the local user set on this user (STEP 9.17); nobody else sees it.
                        .children(super::local_pref_icons(&prefs).map(|icon| {
                            div()
                                .id(icon.path)
                                .flex_none()
                                .child(Icon::empty().path(icon.path).text_color(cx.theme().muted_foreground))
                                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(icon.label).build(window, cx))
                        }))
                        .children(super::local_volume_tag(&prefs, cx))
                        // WP-R02 part 2 (R-D1, R-D2 as amended in STEP 9.8): voice through TCP, on the own
                        // row only, before the mute/deafen icon; the tooltip says why. Nothing
                        // over UDP.
                        .when_some(transport, |row, icon| {
                            row.child(
                                div()
                                    .id("roster-voice-transport")
                                    .flex_none()
                                    .child(Icon::empty().path(icon.path).text_color(crate::ui::colors::transport_icon(icon.tone, cx)))
                                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(icon.tooltip).build(window, cx)),
                            )
                        })
                        .children(position.map(|mark| {
                            div()
                                .id("roster-position")
                                .flex_none()
                                .child(Icon::empty().path(mark.icon).text_color(cx.theme().muted_foreground))
                                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(mark.tooltip.clone()).build(window, cx))
                        }))
                        // Mute/deafen status as an icon (STEP 5.2) instead of a text label — reuses the
                        // same vendored mic/volume icons as the self mute/deafen toolbar buttons.
                        .children(status_icon.map(|path| {
                            div()
                                .debug_selector(move || format!("status-{session}"))
                                .flex_none()
                                .child(Icon::empty().path(path).text_color(cx.theme().muted_foreground))
                        }))
                        .child(details_column(
                            user.is_some_and(|user| user.comment.exists())
                                .then(|| details_icon(row_kind, "Comment", cx.theme().muted_foreground, view.clone())),
                        )),
                );
            let list_item = dragging::draggable(list_item, dragging::Dragged { kind: row_kind, name: name.into() }, view.clone());
            // STEP 8.1: right-click context menu — see `ui::roster_actions::user_menu`'s doc for its content.
            let row = wrap_with_context_menu(("roster-user-menu", session as u64), list_item, row_focus, {
                let view = view.clone();
                let net = net.clone();
                move |menu, window, cx| roster_actions::user_menu(menu, window, cx, view.clone(), net.clone(), session)
            });
            let view = view.clone();
            div()
                .w_full()
                .when(!is_self, |el| {
                    el.on_scroll(move |event, _, cx| {
                        if event.modifiers.secondary(cx) {
                            // The list must not scroll as well.
                            cx.stop_propagation();
                            view.update(cx, |view, cx| view.turn_local_volume(session, &event.delta, cx));
                        }
                    })
                })
                .child(row)
                .into_any_element()
        }
    }
}

/// The row of `session` under `channel_id`, which they listen to without being there. It looks unlike the row of a user
/// who is there, because the same user has one of those too.
fn render_listener(
    (session, channel_id): (u32, u32),
    indent: gpui::Pixels,
    view: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    cx: &App,
) -> AnyElement {
    let this = view.read(cx);
    let roster = &this.roster;
    let kind = RowKind::Listener { session, channel_id };
    let is_selected = this.selected == Some(kind);
    let is_self = roster.my_session == Some(session);
    let name = roster.user_display_name(session).unwrap_or_default().to_string();
    let channel = roster.channel_display_name(channel_id).unwrap_or_default();
    // The server tells the volume of one's own listening only.
    let volume = roster.my_listening_volume(channel_id).filter(|volume| is_self && *volume != 1.0);
    let foreground = cx.theme().muted_foreground;
    let id = gpui::ElementId::Name(format!("roster-listener-{channel_id}-{session}").into());
    let list_item = ListItem::new(id.clone())
        .w_full()
        .selected(is_selected)
        .pl(indent)
        .accessibility_label(listener_row_label(&name, is_self, channel, volume))
        .on_click({
            let view = view.clone();
            move |_event, _window, cx| {
                view.update(cx, |view, cx| {
                    view.select(kind);
                    cx.notify();
                });
            }
        })
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .text_color(foreground)
                .child(
                    // As wide as the avatar of a user's row, so that the names are aligned.
                    h_flex()
                        .id("listening")
                        .size_6()
                        .flex_none()
                        .justify_center()
                        .child(Icon::empty().path("icons/rumble/headphones.svg").text_color(foreground))
                        .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Listens to this channel").build(window, cx)),
                )
                .child(div().flex_1().min_w_0().truncate().italic().child(name))
                .children(volume.map(|volume| super::volume_tag(volume, "Volume of this channel for me", cx)))
                .child(details_column(None::<gpui::Empty>)),
        );
    let row_focus = is_selected.then(|| this.row_focus.clone());
    wrap_with_context_menu((id, "menu"), list_item, row_focus, move |menu, window, cx| {
        if is_self {
            roster_actions::listener_menu(menu, view.read(cx), &net, channel_id)
        } else {
            roster_actions::user_menu(menu, window, cx, view.clone(), net.clone(), session)
        }
    })
}

/// The accessible name of a listener's row.
fn listener_row_label(name: &str, is_self: bool, channel: &str, volume: Option<f32>) -> String {
    let you = if is_self { " (you)" } else { "" };
    let volume = volume.map(|volume| format!(", volume {}", super::percent_text(volume))).unwrap_or_default();
    format!("{name}{you}, listening to {channel}{volume}")
}

/// The shell around the `ListItem` of every row, which has the row's context menu.
///
/// F06 (STEP 9.5): the selected row's shell also tracks `row_focus`, so the keyboard focus sits on the row
/// whose menu Shift+F10 opens (GPUI Kit's `ShowContextMenu` acts on the focused element or its ancestors).
fn wrap_with_context_menu(
    id: impl Into<gpui::ElementId>,
    list_item: ListItem,
    row_focus: Option<FocusHandle>,
    menu_fn: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> AnyElement {
    div()
        .id(id)
        .w_full()
        .when_some(row_focus, |this, focus| this.track_focus(&focus).tab_stop(true))
        .context_menu(menu_fn)
        .child(list_item)
        .into_any_element()
}

/// The last column of a row, for its [`details_icon`]. It is there without one too, so that the icons before it stand in
/// columns of their own.
fn details_column(icon: Option<impl IntoElement>) -> impl IntoElement {
    div().flex_none().size_4().children(icon)
}

/// The icon of a row with a text to read; a click opens the details.
fn details_icon(row: RowKind, tooltip: &'static str, color: gpui::Hsla, view: Entity<RosterView>) -> impl IntoElement {
    div()
        .id("details-icon")
        .flex_none()
        .debug_selector(move || format!("details-icon-{row:?}"))
        .cursor_pointer()
        .child(Icon::empty().path("icons/rumble/message-square-text.svg").text_color(color))
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            view.update(cx, |view, cx| view.show_details(row, cx));
        })
}

/// The channel row's expand/collapse chevron (F26).
fn collapse_toggle(channel_id: u32, has_children: bool, collapsed: bool, view: Entity<RosterView>, cx: &App) -> AnyElement {
    let slot = div()
        .id(("roster-collapse", channel_id as u64))
        .debug_selector(move || format!("roster-collapse-{channel_id}"))
        .w_4()
        .flex_shrink_0();
    if !has_children {
        return slot.into_any_element();
    }
    slot.cursor_pointer()
        .child(Icon::new(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }).text_color(cx.theme().secondary_foreground))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            view.update(cx, |view, cx| {
                view.set_collapsed(channel_id, !collapsed);
                cx.notify();
            });
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use gpui::AppContext as _;

    use super::*;
    use crate::audio::levels::HeardAs;
    use crate::net::VoiceOptions;
    use crate::state::{KeyCombo, Row};

    /// Root(0) with "me"(1) and Other(1) as a sub-channel holding "bob"(2):
    /// rows Channel(0), User(1), Channel(1), User(2).
    fn roster() -> Roster {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(1), parent: Some(0), name: Some("Other".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), channel_id: Some(0), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        roster.my_session = Some(1);
        roster
    }

    fn nav(roster: &Roster, collapsed: &BTreeSet<u32>, selected: Option<RowKind>, key: RosterKey) -> NavOutcome {
        let rows: Vec<Row> = roster.visible_rows(RowFilters { collapsed, ..Default::default() });
        roster_nav(&rows, selected, key, collapsed, |id| roster.channels_with_contents().contains(&id), |kind| match kind {
            RowKind::Channel(id) => roster.channels.get(&id).and_then(|c| c.parent),
            RowKind::User(session) => roster.users.get(&session).map(|u| u.channel_id),
            RowKind::Listener { channel_id, .. } => Some(channel_id),
        })
    }

    #[test]
    fn arrows_home_and_end_move_the_selection_and_stop_at_the_ends() {
        let roster = roster();
        let none = BTreeSet::new();
        assert_eq!(nav(&roster, &none, None, RosterKey::Down), NavOutcome::Select(RowKind::Channel(0)), "first key starts at the top");
        assert_eq!(nav(&roster, &none, None, RosterKey::End), NavOutcome::Select(RowKind::User(2)));
        assert_eq!(nav(&roster, &none, Some(RowKind::Channel(0)), RosterKey::Down), NavOutcome::Select(RowKind::User(1)));
        assert_eq!(nav(&roster, &none, Some(RowKind::Channel(0)), RosterKey::Up), NavOutcome::Select(RowKind::Channel(0)));
        assert_eq!(nav(&roster, &none, Some(RowKind::User(2)), RosterKey::Down), NavOutcome::Select(RowKind::User(2)));
        assert_eq!(nav(&roster, &none, Some(RowKind::User(2)), RosterKey::Home), NavOutcome::Select(RowKind::Channel(0)));
    }

    #[test]
    fn left_collapses_then_moves_to_the_parent_and_right_expands_then_enters() {
        let roster = roster();
        let none = BTreeSet::new();
        assert_eq!(nav(&roster, &none, Some(RowKind::Channel(1)), RosterKey::Left), NavOutcome::Collapse(1));
        let collapsed = BTreeSet::from([1]);
        assert_eq!(nav(&roster, &collapsed, Some(RowKind::Channel(1)), RosterKey::Left), NavOutcome::Select(RowKind::Channel(0)));
        assert_eq!(nav(&roster, &collapsed, Some(RowKind::Channel(1)), RosterKey::Right), NavOutcome::Expand(1));
        assert_eq!(nav(&roster, &none, Some(RowKind::Channel(1)), RosterKey::Right), NavOutcome::Select(RowKind::User(2)));
        assert_eq!(nav(&roster, &none, Some(RowKind::User(2)), RosterKey::Left), NavOutcome::Select(RowKind::Channel(1)), "a user's parent is its channel");
        assert_eq!(nav(&roster, &none, Some(RowKind::User(2)), RosterKey::Right), NavOutcome::Nothing);
        assert_eq!(nav(&roster, &none, Some(RowKind::Channel(0)), RosterKey::Left), NavOutcome::Collapse(0));
        let root_collapsed = BTreeSet::from([0]);
        assert_eq!(nav(&roster, &root_collapsed, Some(RowKind::Channel(0)), RosterKey::Left), NavOutcome::Nothing, "the root has no parent");
    }

    #[test]
    fn an_empty_roster_ignores_keys() {
        assert_eq!(nav(&Roster::default(), &BTreeSet::new(), None, RosterKey::Down), NavOutcome::Nothing);
    }

    #[test]
    fn a_channel_rows_accessible_name_includes_its_states() {
        assert_eq!(channel_row_label("Lobby", ChannelMarks::default()), "Lobby, channel");
        assert_eq!(channel_row_label("Lobby", ChannelMarks { collapsed: true, hidden: true, ..Default::default() }), "Lobby, channel, collapsed, hidden");
        assert_eq!(
            channel_row_label("Staff", ChannelMarks { locked: true, linked: true, has_description: true, ..Default::default() }),
            "Staff, channel, can't enter, linked with your channel, has a description"
        );
    }

    #[test]
    fn a_user_rows_accessible_name_includes_its_states() {
        let roster = roster();
        let mut me = roster.users[&1].clone();
        assert_eq!(user_row_label(&me, true, &LocalUserPrefs::default(), None), "me (you)");
        me.talking = Some(HeardAs::Speech);
        me.self_mute = true;
        assert_eq!(user_row_label(&me, true, &LocalUserPrefs::default(), None), "me (you), talking, muted");
        me.self_deaf = true;
        assert_eq!(user_row_label(&me, false, &LocalUserPrefs::default(), None), "me, talking, deafened");
    }

    /// STEP 9.17: "Mute for me" and "Ignore messages" left no trace on the row.
    #[test]
    fn a_user_rows_accessible_name_includes_the_local_prefs() {
        let mut bob = roster().users[&2].clone();
        bob.self_mute = true;
        let muted = LocalUserPrefs { local_mute: true, ..Default::default() };
        assert_eq!(user_row_label(&bob, false, &muted, None), "bob, muted, muted for me");
        let named = LocalUserPrefs { nickname: Some("Robert".to_string()), ..Default::default() };
        assert_eq!(user_row_label(&bob, false, &named, None), "bob, nickname Robert, muted");
        let friend = LocalUserPrefs { friend_name: Some("bob".to_string()), ..Default::default() };
        assert_eq!(user_row_label(&bob, false, &friend, None), "bob, muted, friend");
        let renamed = LocalUserPrefs { friend_name: Some("rob".to_string()), ..Default::default() };
        assert_eq!(user_row_label(&bob, false, &renamed, None), "bob, added as rob, muted, friend");
        let both = LocalUserPrefs { local_ignore: true, ..muted };
        assert_eq!(user_row_label(&bob, false, &both, None), "bob, muted, muted for me, messages ignored");
    }

    #[test]
    fn a_row_says_a_volume_that_is_not_the_normal_one() {
        let bob = roster().users[&2].clone();
        let label = |local_volume| user_row_label(&bob, false, &LocalUserPrefs { local_volume, ..Default::default() }, None);
        assert_eq!(label(0.35), "bob, volume 35%");
        assert_eq!(label(1.0), "bob");
    }

    #[test]
    fn a_notch_of_the_wheel_is_one_step_and_a_smooth_movement_adds_up() {
        use gpui::{point, px, ScrollDelta};
        let mut rest = 0.0;
        assert_eq!(wheel_steps(&mut rest, &ScrollDelta::Lines(point(0.0, 3.0))), 1.0);
        assert_eq!(wheel_steps(&mut rest, &ScrollDelta::Lines(point(0.0, -1.0))), -1.0);
        let steps: Vec<f32> = (0..4).map(|_| wheel_steps(&mut rest, &ScrollDelta::Pixels(point(px(0.0), px(-20.0))))).collect();
        assert_eq!(steps, [0.0, -1.0, 0.0, -1.0]);
        assert_eq!(wheel_steps(&mut rest, &ScrollDelta::Pixels(point(px(0.0), px(90.0)))), 2.0);
    }

    /// WP-R02 part 2: the own row's accessible name says when voice goes through TCP; other rows never do.
    #[test]
    fn user_row_label_names_the_transport() {
        let roster = roster();
        let me = roster.users[&1].clone();
        let bob = roster.users[&2].clone();
        let fallback = Some(VoiceTransportState::Fallback(FallbackReason::CannotSend));
        // STEP 9.8: nothing is said over UDP, where no icon is shown either.
        assert_eq!(user_row_label(&me, true, &LocalUserPrefs::default(), Some(VoiceTransportState::Udp { confirmed: true })), "me (you)");
        assert_eq!(user_row_label(&me, true, &LocalUserPrefs::default(), Some(VoiceTransportState::Udp { confirmed: false })), "me (you)");
        assert_eq!(user_row_label(&me, true, &LocalUserPrefs::default(), fallback), "me (you), voice over TCP (fallback)");
        assert_eq!(user_row_label(&me, true, &LocalUserPrefs::default(), Some(VoiceTransportState::Forced)), "me (you), voice over TCP (Force TCP)");
        assert_eq!(user_row_label(&bob, false, &LocalUserPrefs::default(), fallback), "bob");
    }

    /// WP-R02 part 2 (R-D6): a chat line on every automatic fallback and return, upstream's sentences;
    /// none at the start of a connection or for a Force TCP change.
    #[test]
    fn transport_chat_lines_follow_the_transitions_only() {
        let fell_back = Some(TransportTransition::FellBack { remember: true });
        let fallback = |reason| VoiceTransportState::Fallback(reason);
        assert_eq!(
            transport_chat_line(fallback(FallbackReason::CannotSend), fell_back),
            Some("UDP packets cannot be sent to the server. Switching to TCP mode.")
        );
        assert_eq!(
            transport_chat_line(fallback(FallbackReason::CannotReceive), Some(TransportTransition::FellBack { remember: false })),
            Some("UDP packets cannot be received from the server. Switching to TCP mode.")
        );
        assert_eq!(
            transport_chat_line(fallback(FallbackReason::CannotSendOrReceive), fell_back),
            Some("UDP packets cannot be sent to or received from the server. Switching to TCP mode.")
        );
        assert_eq!(
            transport_chat_line(VoiceTransportState::Udp { confirmed: true }, Some(TransportTransition::Recovered)),
            Some("UDP packets can be sent to and received from the server. Switching back to UDP mode.")
        );
        // The start of a connection on the tunnel for a remembered server, and Force TCP on or off.
        assert_eq!(transport_chat_line(fallback(FallbackReason::RememberedBroken), None), None);
        assert_eq!(transport_chat_line(VoiceTransportState::Forced, None), None);
        assert_eq!(transport_chat_line(VoiceTransportState::Udp { confirmed: false }, None), None);
    }

    /// WP-R02 part 2: every TCP state and fallback cause has its own tooltip, and the icon follows R-D2 as
    /// amended in STEP 9.8: no icon over UDP (confirmed or not, which also covers a pre-1.5 server), cable in
    /// the warning colour for the fallback, cable in the normal colour for Force TCP.
    #[test]
    fn transport_tooltip_texts() {
        let fallback = |reason| VoiceTransportState::Fallback(reason);
        let cases = [
            (
                fallback(FallbackReason::RememberedBroken),
                "Voice through TCP: UDP did not work with this server last time. Checking UDP again in the background.",
            ),
            (
                fallback(FallbackReason::CannotSend),
                "Voice through TCP: UDP packets cannot be sent to the server. Checking UDP again in the background.",
            ),
            (
                fallback(FallbackReason::CannotReceive),
                "Voice through TCP: UDP packets cannot be received from the server. Checking UDP again in the background.",
            ),
            (
                fallback(FallbackReason::CannotSendOrReceive),
                "Voice through TCP: UDP packets cannot be sent to or received from the server. Checking UDP again in the background.",
            ),
            (fallback(FallbackReason::Other), "Voice through TCP: UDP does not work with this server. Checking UDP again in the background."),
            (VoiceTransportState::Forced, "Voice through TCP: Force TCP mode is on in the Network settings."),
        ];
        for (state, text) in cases {
            assert_eq!(transport_tooltip(state), Some(text));
            let icon = transport_icon(state).expect("an icon while voice goes through TCP");
            assert_eq!(icon.tooltip, text);
            assert_eq!(icon.path, "icons/rumble/cable.svg");
        }
        for confirmed in [false, true] {
            assert_eq!(transport_icon(VoiceTransportState::Udp { confirmed }), None);
            assert_eq!(transport_tooltip(VoiceTransportState::Udp { confirmed }), None);
        }
        assert_eq!(transport_icon(fallback(FallbackReason::CannotReceive)).map(|i| i.tone), Some(TransportIconTone::Warning));
        assert_eq!(transport_icon(VoiceTransportState::Forced).map(|i| i.tone), Some(TransportIconTone::Normal));
    }

    /// F34 (STEP 9.8): the empty roster says why it is empty and offers "Connect…" only when not connected.
    #[test]
    fn the_empty_roster_says_what_is_going_on() {
        use crate::ui::connection_status::{ConnectTarget, ConnectionStatus, Phase};
        let not_connected = RosterEmptyState {
            title: "Not connected".to_string(),
            detail: "Connect to a server to see its channels and users.",
            offer: EmptyOffer::Connect,
        };
        let mut status = ConnectionStatus::default();
        assert_eq!(roster_empty_state(&status), not_connected);

        status.begin(ConnectTarget::test("Home"));
        assert_eq!(
            roster_empty_state(&status),
            RosterEmptyState {
                title: "Connecting to Home…".to_string(),
                detail: "Channels and users appear here once you're connected.",
                offer: EmptyOffer::Cancel,
            }
        );
        status.phase = Phase::AwaitingTrust;
        assert_eq!(roster_empty_state(&status).title, "Waiting for you to trust the certificate of Home");
        assert_eq!(roster_empty_state(&status).offer, EmptyOffer::Nothing);

        status.phase = Phase::Connected;
        assert_eq!(roster_empty_state(&status).title, "Joining the server…");
        assert_eq!(roster_empty_state(&status).offer, EmptyOffer::Nothing);

        for (next_attempt, is_waiting) in [(Some(Instant::now()), true), (None, false)] {
            status.phase = Phase::Reconnecting { reason: "Timeout.".to_string(), next_attempt };
            let state = roster_empty_state(&status);
            assert_eq!((state.title.as_str(), state.offer), ("Connection lost", EmptyOffer::Reconnect { is_waiting }));
        }

        status.phase = Phase::ConnectFailed { reason: "Wrong password.".to_string() };
        assert_eq!(roster_empty_state(&status), not_connected);
        status.phase = Phase::ConnectionLost { reason: "Kicked.".to_string() };
        assert_eq!(roster_empty_state(&status), not_connected);
    }

    /// Bob's avatar is asked for once his row is drawn, stays while it is on screen, and is dropped out of sight when the
    /// avatars take too much memory; gpui is told once nobody holds it.
    #[gpui::test]
    async fn avatars_are_asked_for_when_shown_and_dropped_when_out_of_sight(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let dir = std::env::temp_dir().join(format!("rumble-roster-avatar-test-{}", std::process::id()));
        cx.update(|cx| cx.set_global(SettingsStore::at(dir.join("settings.toml"))));
        let holder: Rc<RefCell<Option<Entity<RosterView>>>> = Rc::new(RefCell::new(None));
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let (_root, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let view = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                view.update(cx, |view, _| {
                    view.roster = roster();
                    let announced = UserState { session: Some(2), texture_hash: Some(vec![1; 20]), ..Default::default() };
                    view.roster.apply_user_state(&announced);
                });
                *holder.borrow_mut() = Some(view.clone());
                Root::new(view, window, cx)
            })
        };
        let view = holder.borrow_mut().take().unwrap();
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert!(view.visible_users.contains(&2));
            let picture = crate::state::avatar_test_support::png(64, 64);
            assert!(!view.roster.users.get_mut(&2).unwrap().avatar.start_request(), "drawing the row asked already");
            view.roster.apply_user_state(&UserState { session: Some(2), texture: Some(picture), ..Default::default() });
            view.trim_avatars(0, cx);
            assert!(view.roster.users[&2].avatar.value().is_some(), "on screen");
            assert_eq!(view.drawn_avatars.len(), 1);
            view.visible_users.clear();
            view.trim_avatars(usize::MAX, cx);
            assert!(view.roster.users[&2].avatar.value().is_some(), "there is room");
            view.trim_avatars(0, cx);
            assert!(view.roster.users[&2].avatar.value().is_none());
            assert!(view.drawn_avatars.is_empty());
            view.show_users(BTreeSet::from([2]));
            assert!(!view.roster.users.get_mut(&2).unwrap().avatar.start_request(), "asked for again when it comes back");
        });
    }

    /// F34: the empty state replaces the list until the first channel arrives.
    #[gpui::test]
    async fn the_empty_state_shows_until_a_channel_arrives(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let dir = std::env::temp_dir().join(format!("rumble-roster-empty-test-{}", std::process::id()));
        cx.update(|cx| cx.set_global(SettingsStore::at(dir.join("settings.toml"))));

        let holder: Rc<RefCell<Option<Entity<RosterView>>>> = Rc::new(RefCell::new(None));
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let (_root, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let view = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                *holder.borrow_mut() = Some(view.clone());
                Root::new(view, window, cx)
            })
        };
        let view = holder.borrow_mut().take().unwrap();
        cx.run_until_parked();
        assert!(cx.debug_bounds("roster-empty").is_some(), "no channel: the empty state is shown");
        assert!(cx.debug_bounds("roster-list").is_none());

        view.update(cx, |view, cx| {
            view.roster = roster();
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("roster-empty").is_none(), "the list replaces the empty state");
        assert!(cx.debug_bounds("roster-list").is_some());

        // STEP 9.17: changing a local preference repaints the row, and "Ignore messages" is read back.
        let repaints = Rc::new(std::cell::Cell::new(0));
        let _observer = cx.update(|_, cx| {
            let repaints = repaints.clone();
            cx.observe(&view, move |_, _| repaints.set(repaints.get() + 1))
        });
        view.update(cx, |view, cx| {
            assert!(!view.ignores_messages_from(cx, 2));
            view.set_local_prefs(cx, 2, None, LocalUserPrefs { local_ignore: true, ..Default::default() });
            assert!(view.ignores_messages_from(cx, 2));
            assert!(!view.ignores_messages_from(cx, 1));
        });
        cx.run_until_parked();
        assert_eq!(repaints.get(), 1);

        // STEP 9.18: a hidden channel comes back with "Show hidden channels", and stays once it is no longer hidden.
        let lists_channel_1 = |view: &RosterView| view.visible_rows().iter().any(|row| row.kind == RowKind::Channel(1));
        view.update(cx, |view, cx| {
            assert!(lists_channel_1(view));
            view.set_channel_hidden(1, true);
            assert!(!lists_channel_1(view));
            view.toggle_hidden_channels(cx);
            assert!(lists_channel_1(view));
            view.set_channel_hidden(1, false);
            view.toggle_hidden_channels(cx);
            assert!(lists_channel_1(view));
        });
    }

    #[test]
    fn the_transmit_indicator_names_the_mode_the_key_and_the_live_state() {
        let f8 = KeyCombo::bare("f8");
        assert_eq!(transmit_indicator(TransmitMode::Ptt, TalkKey::Own(&f8), Silence::No, None, false).label, "Hold F8 to talk");
        assert_eq!(transmit_indicator(TransmitMode::Ptt, TalkKey::None, Silence::No, None, false).label, "Push-to-talk: no key set");
        assert_eq!(transmit_indicator(TransmitMode::Ptt, TalkKey::Desktop("Press F9"), Silence::No, None, false).label, "Push-to-talk: Press F9");
        assert_eq!(transmit_indicator(TransmitMode::Voice, TalkKey::None, Silence::No, None, false).label, "Voice activation");
        let talking = transmit_indicator(TransmitMode::Ptt, TalkKey::Own(&f8), Silence::No, None, true);
        assert_eq!((talking.label.as_str(), talking.transmitting), ("Talking", true));
        let held = transmit_indicator(TransmitMode::Continuous, TalkKey::None, Silence::KeyHeld, None, true);
        assert_eq!((held.label.as_str(), held.transmitting), ("Muted while you hold the key", false));
        let muted = transmit_indicator(TransmitMode::Continuous, TalkKey::None, Silence::Muted, None, true);
        assert_eq!((muted.label.as_str(), muted.transmitting), ("Muted", false));
    }

    /// F06/F26 through real key dispatch: focus the roster, walk it with the arrow keys, collapse a
    /// channel with Left, expand it with Right, and the chevron collapses on click.
    #[gpui::test]
    async fn the_roster_can_be_walked_and_collapsed_from_the_keyboard(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let dir = std::env::temp_dir().join(format!("rumble-roster-test-{}", std::process::id()));
        cx.update(|cx| cx.set_global(SettingsStore::at(dir.join("settings.toml"))));

        let holder: Rc<RefCell<Option<Entity<RosterView>>>> = Rc::new(RefCell::new(None));
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let (_root, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let view = cx.new(|cx| {
                    let mut view = RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx);
                    view.roster = roster();
                    view
                });
                view.update(cx, |view, cx| view.list_focus.focus(window, cx));
                *holder.borrow_mut() = Some(view.clone());
                Root::new(view, window, cx)
            })
        };
        let view = holder.borrow_mut().take().unwrap();
        cx.run_until_parked();

        cx.simulate_keystrokes("down down down");
        view.update(cx, |view, _| assert_eq!(view.selected(), Some(RowKind::Channel(1))));
        view.update(cx, |view, _| assert!(!view.roster.start_permission_request(1), "selecting a channel asks for its permissions"));
        cx.simulate_keystrokes("left");
        view.update(cx, |view, _| assert!(view.is_collapsed(1), "Left on an expanded channel collapses it"));
        cx.simulate_keystrokes("down");
        view.update(cx, |view, _| assert_eq!(view.selected(), Some(RowKind::Channel(1)), "bob is hidden while Other is collapsed"));
        cx.simulate_keystrokes("right");
        view.update(cx, |view, _| assert!(!view.is_collapsed(1), "Right expands it again"));

        let chevron = cx.debug_bounds("roster-collapse-1").expect("Other has a chevron");
        cx.simulate_click(chevron.center(), gpui::Modifiers::default());
        view.update(cx, |view, _| assert!(view.is_collapsed(1), "clicking the chevron collapses the channel"));

        cx.simulate_click(chevron.center(), gpui::Modifiers::default());

        // The icons of a row are at the right edge, whatever its depth and the length of its name.
        view.update(cx, |view, cx| {
            for (channel_id, name) in [(0, "Root".to_string()), (1, "A long name ".repeat(40))] {
                let description = Some("Text".into());
                view.roster.apply_channel_state(&ChannelState { channel_id: Some(channel_id), name: Some(name), description, ..Default::default() });
            }
            for (session, name) in [(1, "me".to_string()), (2, "A long name ".repeat(40))] {
                view.roster.apply_user_state(&UserState { session: Some(session), name: Some(name), comment: Some("Text".into()), ..Default::default() });
            }
            // One row with a comment and one without.
            for (session, comment) in [(1, None), (2, Some(String::new()))] {
                view.roster.apply_user_state(&UserState { session: Some(session), self_mute: Some(true), comment, ..Default::default() });
            }
            cx.notify();
        });
        cx.run_until_parked();
        let width = cx.update(|window, _| window.viewport_size().width);
        let ends = ["details-icon-Channel(0)", "details-icon-Channel(1)", "details-icon-User(1)"].map(|icon| {
            cx.debug_bounds(icon).expect("the row has a description or a comment").right()
        });
        assert!(ends.iter().all(|end| *end == ends[0]), "{ends:?}");
        assert!(cx.debug_bounds("details-icon-User(2)").is_none());
        let muted = ["status-1", "status-2"].map(|icon| cx.debug_bounds(icon).expect("the user is muted").right());
        assert!(muted[0] == muted[1] && muted[0] < ends[0], "{muted:?} before {ends:?}, with a comment and without");
        assert!(ends[0] <= width && ends[0] > width - gpui::px(40.), "{ends:?} in {width:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_indicator_says_whom_the_held_key_reaches() {
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect::<Vec<_>>();
        let text = |users: &[&str], channels: &[&str], refused| reach_text(&Reach { users: names(users), channels: names(channels), refused, ..Default::default() });
        assert_eq!(text(&["Anna"], &[], true), "Whispering to Anna");
        assert_eq!(text(&["Anna", "Bob", "Lia"], &[], false), "Whispering to Anna, Bob and Lia");
        assert_eq!(text(&["Anna", "Bob", "Lia", "Zoe"], &[], false), "Whispering to Anna, Bob and 2 others");
        assert_eq!(text(&[], &["Lobby"], false), "Shouting to Lobby");
        assert_eq!(text(&["Anna"], &["Lobby"], false), "Speaking to Anna and Lobby");
        assert_eq!(text(&[], &[], true), "Not allowed to whisper");
        assert_eq!(text(&[], &[], false), "This key reaches nobody");

        let anna = Reach { users: names(&["Anna"]), ..Default::default() };
        assert_eq!(transmit_indicator(TransmitMode::Ptt, TalkKey::None, Silence::Muted, Some(&anna), false).label, "Muted");
    }

    /// A search shows the rows in collapsed channels too, and says when there is nothing to show.
    #[gpui::test]
    async fn a_search_opens_collapsed_channels_and_says_when_it_finds_nothing(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let dir = std::env::temp_dir().join(format!("rumble-roster-search-test-{}", std::process::id()));
        cx.update(|cx| cx.set_global(SettingsStore::at(dir.join("settings.toml"))));
        let holder: Rc<RefCell<Option<Entity<RosterView>>>> = Rc::new(RefCell::new(None));
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let (_root, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let view = cx.new(|cx| {
                    let mut view = RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx);
                    view.roster = roster();
                    view.roster.apply_user_state(&UserState { session: Some(2), comment: Some("hi".into()), ..Default::default() });
                    view.set_collapsed(1, true);
                    view
                });
                *holder.borrow_mut() = Some(view.clone());
                Root::new(view, window, cx)
            })
        };
        let view = holder.borrow_mut().take().unwrap();
        cx.run_until_parked();
        let bob = "details-icon-User(2)";
        assert!(cx.debug_bounds(bob).is_none(), "his channel is collapsed");
        cx.update(|window, cx| view.update(cx, |view, cx| view.open_finder(window, cx)));
        cx.simulate_input("bob");
        assert!(cx.debug_bounds(bob).is_some());
        assert!(cx.debug_bounds("roster-finder-nothing").is_none());
        cx.simulate_input("x");
        assert!(cx.debug_bounds("roster-finder-nothing").is_some());
        assert!(cx.debug_bounds("roster-collapse-0").is_none());
    }
}
