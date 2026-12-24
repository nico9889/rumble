//! The roster's right-click context menus: turns the entries `ui::roster_menu` chose into menu items, and opens the
//! dialogs their actions need.
//!
//! Every action goes to the server as a command and the server decides: a refusal shows up in the chat log like any
//! other `PermissionDenied`.

use std::rc::Rc;

use gpui::{div, prelude::*, px, App, ClickEvent, Context, Entity, Window};
use gpui_component::button::ButtonVariant;
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::slider::{Slider, SliderState};
use gpui_component::{v_flex, WindowExt};

use crate::audio::levels::MAX_VOLUME;
use crate::net::listening::MIN_LISTENING_VOLUME;
use crate::net::{NetworkBridge, UserContent};
use crate::state::{ChannelChoice, LocalUserPrefs, RowKind, SavedUser};
use crate::ui::ban_dialog::open_ban_dialog;
use crate::ui::access_rules::open_access_rules;
use crate::ui::avatar_dialog::choose_avatar;
use crate::ui::channel_dialog::{open_channel_dialog, open_remove_dialog, Purpose};
use crate::ui::comment_dialog::open_comment_dialog;
use crate::ui::message_dialog::{open_message_dialog, Recipient};
use crate::ui::roster::PermissionsChanged;
use crate::ui::roster_menu::{self, ChannelEntry, ListenerEntry, ModerationEntry, UserEntry, UserMenu};
use crate::ui::target_key_dialog::{open_target_key_dialog, Start};
use crate::ui::{connection_status, percent_text, RosterView};

/// Builds the context menu of the user `session`, and builds it again when the server's answer about permissions
/// changes what it should show.
pub(crate) fn user_menu(
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    view: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    session: u32,
) -> PopupMenu {
    view.update(cx, |view, _| {
        view.request_permissions(roster_menu::ROOT_CHANNEL);
        if let Some(channel_id) = view.roster().users.get(&session).map(|user| user.channel_id) {
            view.request_permissions(channel_id);
        }
    });
    let entries = roster_menu::user_menu(view.read(cx).roster(), session);
    let mut shown = entries.clone();
    cx.subscribe_in(&view, window, {
        let net = net.clone();
        move |menu, view, _: &PermissionsChanged, window, cx| {
            let entries = roster_menu::user_menu(view.read(cx).roster(), session);
            // Rebuilding drops the keyboard selection, so only a real difference is worth it.
            if entries != shown {
                shown = entries.clone();
                menu.rebuild(window, cx, |menu, window, cx| user_items(menu, window, cx, view, &net, session, entries));
            }
        }
    })
    .detach();
    user_items(menu, window, cx, &view, &net, session, entries)
}

fn user_items(
    mut menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    view: &Entity<RosterView>,
    net: &Rc<NetworkBridge>,
    session: u32,
    entries: UserMenu,
) -> PopupMenu {
    for group in entries.groups {
        // A separator at the start of an empty menu is dropped by `PopupMenu` itself.
        menu = menu.separator();
        for entry in group {
            menu = menu.item(user_item(entry, view, net, session, cx));
        }
    }
    if entries.moderation.is_empty() {
        return menu;
    }
    let (view, net) = (view.clone(), net.clone());
    menu.separator().submenu("Moderation", window, cx, move |menu, _window, cx| {
        entries.moderation.iter().fold(menu, |menu, entry| menu.item(moderation_item(*entry, &view, &net, session, cx)))
    })
}

fn user_item(entry: UserEntry, view: &Entity<RosterView>, net: &Rc<NetworkBridge>, session: u32, cx: &App) -> PopupMenuItem {
    let (view, net) = (view.clone(), net.clone());
    let roster_view = view.read(cx);
    let Some(user) = roster_view.roster().users.get(&session) else {
        return PopupMenuItem::label("This user has left");
    };
    let (name, channel_id, cert_hash) = (user.name.clone(), user.channel_id, user.cert_hash.clone());
    let prefs = roster_view.effective_local_prefs(cx, session, cert_hash.as_deref());
    match entry {
        UserEntry::MuteMyself => PopupMenuItem::new("Mute").checked(roster_view.self_mute()).on_click(own(entry, view, net)),
        UserEntry::DeafenMyself => PopupMenuItem::new("Deafen").checked(roster_view.self_deaf()).on_click(own(entry, view, net)),
        UserEntry::Comment => PopupMenuItem::new("Comment…").on_click(own(entry, view, net)),
        UserEntry::ChooseAvatar => PopupMenuItem::new("Choose avatar…").on_click(own(entry, view, net)),
        UserEntry::RemoveAvatar => PopupMenuItem::new("Remove avatar").on_click(own(entry, view, net)),
        UserEntry::Register => PopupMenuItem::new("Register…").on_click(own(entry, view, net)),
        UserEntry::SendMessage => PopupMenuItem::new("Send message…").on_click(move |_, window, cx| {
            open_message_dialog(window, cx, Recipient::User(session), view.clone(), net.clone());
        }),
        UserEntry::MuteForMe => PopupMenuItem::new("Mute for me").checked(prefs.local_mute).on_click(move |_, _window, cx| {
            let prefs = LocalUserPrefs { local_mute: !prefs.local_mute, ..prefs.clone() };
            view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), prefs));
        }),
        UserEntry::IgnoreMessages => PopupMenuItem::new("Ignore messages").checked(prefs.local_ignore).on_click(move |_, _window, cx| {
            let prefs = LocalUserPrefs { local_ignore: !prefs.local_ignore, ..prefs.clone() };
            view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), prefs));
        }),
        UserEntry::Volume => PopupMenuItem::new("Volume…").on_click(move |_, window, cx| {
            let (view, cert_hash, prefs) = (view.clone(), cert_hash.clone(), prefs.clone());
            open_volume_dialog(window, cx, format!("Volume for {name}"), prefs.local_volume, 0.0, move |local_volume, cx| {
                let prefs = LocalUserPrefs { local_volume, ..prefs.clone() };
                view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), prefs));
            });
        }),
        UserEntry::Nickname => PopupMenuItem::new("Nickname…").on_click(move |_, window, cx| {
            open_local_nickname_dialog(window, cx, name.clone(), view.clone(), session, cert_hash.clone(), prefs.clone());
        }),
        UserEntry::Friend => PopupMenuItem::new("Friend").checked(prefs.is_friend()).on_click(move |_, _window, cx| {
            let friend_name = (!prefs.is_friend()).then(|| name.clone());
            let prefs = LocalUserPrefs { friend_name, ..prefs.clone() };
            view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), prefs));
        }),
        UserEntry::WhisperKey => PopupMenuItem::new("Whisper key…").on_click(move |_, window, cx| {
            if let Some(cert_hash) = cert_hash.clone() {
                open_target_key_dialog(Start::WhisperTo(SavedUser { cert_hash, name: name.clone() }), view.clone(), window, cx);
            }
        }),
        UserEntry::JoinTheirChannel => {
            PopupMenuItem::new("Join their channel").on_click(move |_, _window, _cx| net.move_to_channel(channel_id))
        }
        UserEntry::MoveToMyChannel => PopupMenuItem::new("Move to my channel").on_click(move |_, _window, cx| {
            if let Some(mine) = view.read(cx).roster().my_channel_id() {
                net.move_user_to_channel(session, mine);
            }
        }),
        UserEntry::Information => PopupMenuItem::new("Information").on_click(move |_, _window, cx| {
            view.update(cx, |view, cx| view.show_details(RowKind::User(session), cx));
        }),
        UserEntry::Moderate(entry) => moderation_item(entry, &view, &net, session, cx),
    }
}

/// The click on an entry about the local user.
fn own(entry: UserEntry, view: Entity<RosterView>, net: Rc<NetworkBridge>) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| act_on_myself(entry, &view, &net, window, cx)
}

/// Does what an entry about the local user says, for the menu of their row and for the "User" menu.
pub(crate) fn act_on_myself(entry: UserEntry, view: &Entity<RosterView>, net: &Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    match entry {
        UserEntry::MuteMyself => view.update(cx, |view, cx| {
            view.toggle_self_mute(cx);
            cx.notify();
        }),
        UserEntry::DeafenMyself => view.update(cx, |view, cx| {
            view.toggle_self_deaf(cx);
            cx.notify();
        }),
        _ => {}
    }
    // The rest is about the user on the server.
    let roster = view.read(cx).roster();
    let Some((session, user)) = roster.my_session.and_then(|session| Some((session, roster.users.get(&session)?))) else { return };
    match entry {
        UserEntry::Comment => open_comment_dialog(window, cx, view.clone(), net.clone()),
        UserEntry::ChooseAvatar => choose_avatar(window, cx, view.clone(), net.clone()),
        UserEntry::RemoveAvatar => net.set_my_avatar(Vec::new()),
        UserEntry::Register => {
            let name = user.name.clone();
            // Both are sent again after registering (see `main`), so they have to be here by then.
            view.update(cx, |view, _| view.request_user_content(session));
            open_register_dialog(window, cx, &name, net.clone());
        }
        UserEntry::Moderate(ModerationEntry::PrioritySpeaker) => net.set_priority_speaker(session, !user.priority_speaker),
        UserEntry::Information => view.update(cx, |view, cx| view.show_details(RowKind::User(session), cx)),
        _ => {}
    }
}

fn moderation_item(entry: ModerationEntry, view: &Entity<RosterView>, net: &Rc<NetworkBridge>, session: u32, cx: &App) -> PopupMenuItem {
    let net = net.clone();
    let Some(user) = view.read(cx).roster().users.get(&session) else {
        return PopupMenuItem::label("This user has left");
    };
    match entry {
        ModerationEntry::ServerMute => {
            let change = roster_menu::mute_change(user);
            PopupMenuItem::new("Mute on the server")
                .checked(user.mute || user.suppress)
                .on_click(move |_, _window, _cx| net.set_user_mute(session, change))
        }
        ModerationEntry::ServerDeafen => {
            let deaf = user.deaf;
            PopupMenuItem::new("Deafen on the server").checked(deaf).on_click(move |_, _window, _cx| net.set_user_deaf(session, !deaf))
        }
        ModerationEntry::PrioritySpeaker => {
            let enabled = user.priority_speaker;
            PopupMenuItem::new("Priority speaker")
                .checked(enabled)
                .on_click(move |_, _window, _cx| net.set_priority_speaker(session, !enabled))
        }
        ModerationEntry::Register => question_item("Register…", view, session, {
            let question = Question {
                title: format!("Register {}?", user.name),
                description: "The name will belong to the certificate of this user, who can then enter even if the server's password changes. An administrator can undo it.",
                ok: "Register",
                variant: ButtonVariant::Primary,
            };
            (question, move || net.register_user(session))
        }),
        ModerationEntry::RemoveComment => question_item("Remove comment…", view, session, {
            let question = Question {
                title: format!("Remove the comment of {}?", user.name),
                description: "This can't be undone.",
                ok: "Remove",
                variant: ButtonVariant::Danger,
            };
            (question, move || net.remove_content(session, UserContent::Comment))
        }),
        ModerationEntry::RemoveAvatar => question_item("Remove avatar…", view, session, {
            let question = Question {
                title: format!("Remove the avatar of {}?", user.name),
                description: "This can't be undone.",
                ok: "Remove",
                variant: ButtonVariant::Danger,
            };
            (question, move || net.remove_content(session, UserContent::Avatar))
        }),
        ModerationEntry::Kick => {
            let name = user.name.clone();
            PopupMenuItem::new("Kick…").on_click(move |_, window, cx| open_kick_dialog(window, cx, &name, net.clone(), session))
        }
        ModerationEntry::Ban => {
            let view = view.clone();
            PopupMenuItem::new("Ban…").on_click(move |_, window, cx| open_ban_dialog(window, cx, session, view.clone(), net.clone()))
        }
    }
}

fn question_item(
    label: &'static str,
    view: &Entity<RosterView>,
    session: u32,
    (question, act): (Question, impl Fn() + Clone + 'static),
) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| ask_about_user(window, cx, session, view.clone(), question.clone(), act.clone()))
}

/// Builds the context menu of the local user's own row under a channel they listen to.
pub(crate) fn listener_menu(menu: PopupMenu, view: &RosterView, net: &Rc<NetworkBridge>, channel_id: u32) -> PopupMenu {
    let roster = view.roster();
    let volume = roster.my_listening_volume(channel_id).unwrap_or(1.0);
    let title = format!("Volume of {}", roster.channel_display_name(channel_id).unwrap_or_default());
    roster_menu::listener_menu(roster, channel_id).into_iter().fold(menu, |menu, entry| {
        let (net, title) = (net.clone(), title.clone());
        menu.item(match entry {
            ListenerEntry::Volume => PopupMenuItem::new("Volume…").on_click(move |_, window, cx| {
                let net = net.clone();
                open_volume_dialog(window, cx, title.clone(), volume, MIN_LISTENING_VOLUME, move |volume, _cx| net.set_listening_volume(channel_id, volume));
            }),
            ListenerEntry::StopListening => {
                PopupMenuItem::new("Stop listening").on_click(move |_, _window, _cx| net.toggle_channel_listening(channel_id, false))
            }
        })
    })
}

/// Builds the context menu of the channel `channel_id`; see [`user_menu`] for the permissions.
pub(crate) fn channel_menu(
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    view: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    channel_id: u32,
) -> PopupMenu {
    view.update(cx, |view, _| {
        view.request_permissions(channel_id);
        // To link two channels one needs the right in both.
        if let Some(mine) = view.roster().my_channel_id() {
            view.request_permissions(mine);
        }
    });
    let groups = roster_menu::channel_menu(view.read(cx).roster(), channel_id);
    let mut shown = groups.clone();
    cx.subscribe_in(&view, window, {
        let net = net.clone();
        move |menu, view, _: &PermissionsChanged, window, cx| {
            let groups = roster_menu::channel_menu(view.read(cx).roster(), channel_id);
            if groups != shown {
                shown = groups.clone();
                menu.rebuild(window, cx, |menu, _window, cx| channel_items(menu, view, &net, channel_id, groups, cx));
            }
        }
    })
    .detach();
    channel_items(menu, &view, &net, channel_id, groups, cx)
}

fn channel_items(
    mut menu: PopupMenu,
    view: &Entity<RosterView>,
    net: &Rc<NetworkBridge>,
    channel_id: u32,
    groups: Vec<Vec<ChannelEntry>>,
    cx: &App,
) -> PopupMenu {
    for group in groups {
        menu = menu.separator();
        for entry in group {
            menu = menu.item(channel_item(entry, view, net, channel_id, cx));
        }
    }
    menu
}

fn channel_item(entry: ChannelEntry, view: &Entity<RosterView>, net: &Rc<NetworkBridge>, channel_id: u32, cx: &App) -> PopupMenuItem {
    let (view, net) = (view.clone(), net.clone());
    let roster_view = view.read(cx);
    let name = roster_view.roster().channel_display_name(channel_id).unwrap_or_default().to_string();
    match entry {
        ChannelEntry::Join => PopupMenuItem::new("Join").on_click(move |_, _window, _cx| net.move_to_channel(channel_id)),
        ChannelEntry::Listen => {
            let listening = roster_view.roster().is_listening_to(channel_id);
            PopupMenuItem::new("Listen")
                .checked(listening)
                .on_click(move |_, _window, _cx| net.toggle_channel_listening(channel_id, !listening))
        }
        ChannelEntry::SendMessage => PopupMenuItem::new("Send message…").on_click(move |_, window, cx| {
            open_message_dialog(window, cx, Recipient::Channel(channel_id), view.clone(), net.clone());
        }),
        ChannelEntry::ShoutKey => PopupMenuItem::new("Shout key…").on_click(move |_, window, cx| {
            if let Some(server) = connection_status::connected_server_key(cx) {
                open_target_key_dialog(Start::ShoutTo(ChannelChoice::Saved { server, id: channel_id, name: name.clone() }), view.clone(), window, cx);
            }
        }),
        ChannelEntry::CopyLink => PopupMenuItem::new("Copy link").on_click(move |_, _window, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(channel_url(channel_id, &name)));
        }),
        ChannelEntry::Description => PopupMenuItem::new("Description").on_click(move |_, _window, cx| {
            view.update(cx, |view, cx| view.show_details(RowKind::Channel(channel_id), cx));
        }),
        ChannelEntry::Pin => {
            let pinned = roster_view.is_channel_pinned(channel_id);
            PopupMenuItem::new("Pin").checked(pinned).on_click(move |_, _window, cx| {
                view.update(cx, |view, cx| {
                    view.set_channel_pinned(channel_id, !pinned);
                    cx.notify();
                });
            })
        }
        ChannelEntry::Link => PopupMenuItem::new("Link to my channel").on_click(move |_, _window, cx| {
            if let Some(mine) = view.read(cx).roster().my_channel_id() {
                net.link_channels(channel_id, mine);
            }
        }),
        ChannelEntry::Unlink => PopupMenuItem::new("Unlink from my channel").on_click(move |_, _window, cx| {
            if let Some((end, other)) = roster_menu::link_to_mine(view.read(cx).roster(), channel_id) {
                net.unlink_channels(end, vec![other]);
            }
        }),
        ChannelEntry::UnlinkAll => PopupMenuItem::new("Remove all links").on_click(move |_, _window, cx| {
            if let Some(channel) = view.read(cx).roster().channels.get(&channel_id) {
                net.unlink_channels(channel_id, channel.links.iter().copied().collect());
            }
        }),
        ChannelEntry::Add => PopupMenuItem::new("Add channel…").on_click(move |_, window, cx| {
            open_channel_dialog(window, cx, Purpose::AddTo(channel_id), view.clone(), net.clone());
        }),
        ChannelEntry::Edit => PopupMenuItem::new("Edit channel…").on_click(move |_, window, cx| {
            open_channel_dialog(window, cx, Purpose::Edit(channel_id), view.clone(), net.clone());
        }),
        ChannelEntry::AccessRules => PopupMenuItem::new("Access rules…").on_click(move |_, _window, cx| {
            open_access_rules(channel_id, view.clone(), net.clone(), cx);
        }),
        ChannelEntry::Remove => PopupMenuItem::new("Remove channel…").on_click(move |_, window, cx| {
            open_remove_dialog(window, cx, channel_id, view.clone(), net.clone());
        }),
        ChannelEntry::Hide => {
            let hidden = roster_view.is_channel_hidden(channel_id);
            PopupMenuItem::new("Hide").checked(hidden).on_click(move |_, _window, cx| {
                view.update(cx, |view, cx| {
                    view.set_channel_hidden(channel_id, !hidden);
                    cx.notify();
                });
            })
        }
    }
}

/// `mumble://` URL for `channel_id` — mirrors the original client's own `on_qaChannelCopyURL_triggered`
/// (`mumble/src/mumble/MainWindow.cpp`), minus the host/port/username query parameters that method adds
/// from `ServerHandler`'s live connection info: the link points someone who is on the same server at
/// this channel. Percent-encodes the channel name (spaces and `/` in particular) so a link with either
/// still round-trips through `servers::parse_mumble_url` (STEP 8).
fn channel_url(channel_id: u32, name: &str) -> String {
    let encoded = percent_encoding::percent_encode(name.as_bytes(), CHANNEL_URL_ENCODE_SET);
    format!("mumble:///{encoded}?channel_id={channel_id}")
}

/// RFC 3986 unreserved characters — everything else in a channel name gets percent-encoded for
/// `channel_url`. `percent-encoding` is already a direct dependency, used the same way by
/// `servers::percent_decode`/`chat::sanitize` for the other end of this same round trip
/// (`servers::parse_mumble_url`).
const CHANNEL_URL_ENCODE_SET: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// Registering cannot be undone by the user, so the dialog says what it means.
fn open_register_dialog(window: &mut Window, cx: &mut App, name: &str, net: Rc<NetworkBridge>) {
    let description = format!(
        "The name \u{201c}{name}\u{201d} will belong to the certificate you are connected with. Only an administrator can change this later. \
         Without that certificate you lose the registration: keep a copy of it with \u{201c}Export…\u{201d} in the Identity settings."
    );
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let net = net.clone();
        alert
            .title("Register on this server?")
            .description(description.clone())
            .button_props(DialogButtonProps::default().ok_text("Register").show_cancel(true))
            .on_ok(move |_, _window, _cx| {
                net.register_myself();
                true
            })
    });
}

/// Asks for the reason of a kick; an empty one is allowed, as in the official client.
fn open_kick_dialog(window: &mut Window, cx: &mut App, name: &str, net: Rc<NetworkBridge>, session: u32) {
    let title = format!("Kick {name}");
    let reason_input = cx.new(|cx| InputState::new(window, cx).placeholder("Reason (optional)"));
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let reason_input = reason_input.clone();
        let net = net.clone();
        alert
            .title(title.clone())
            .close_button(true)
            .child(v_flex().gap_1().child(Input::new(&reason_input)))
            .button_props(DialogButtonProps::default().ok_text("Kick").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                net.kick_user(session, reason_input.read(cx).value().to_string());
                true
            })
    });
}

/// Asked before something that whoever chose it cannot simply undo.
#[derive(Clone)]
struct Question {
    title: String,
    description: &'static str,
    ok: &'static str,
    variant: ButtonVariant,
}

/// Asks, and does it if the user is still the same: the server gives the number of who leaves to the next one who comes.
fn ask_about_user(window: &mut Window, cx: &mut App, session: u32, view: Entity<RosterView>, question: Question, act: impl Fn() + Clone + 'static) {
    let who = move |view: &Entity<RosterView>, cx: &App| {
        let roster = view.read(cx).roster();
        roster.users.get(&session).map(|user| (roster.my_session, user.name.clone(), user.cert_hash.clone()))
    };
    let asked_about = who(&view, cx);
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let (view, asked_about, act) = (view.clone(), asked_about.clone(), act.clone());
        alert
            .title(question.title.clone())
            .description(question.description)
            .button_props(DialogButtonProps::default().ok_text(question.ok).ok_variant(question.variant).show_cancel(true))
            .on_ok(move |_, _window, cx| {
                if asked_about.is_some() && who(&view, cx) == asked_about {
                    act();
                }
                true
            })
    });
}

/// A local display-name override — dialog only, no server round-trip (see `LocalUserPrefs::nickname`'s
/// doc). Blank input clears the override back to the real name.
fn open_local_nickname_dialog(
    window: &mut Window,
    cx: &mut App,
    display_name: String,
    view: Entity<RosterView>,
    session: u32,
    cert_hash: Option<String>,
    prefs: LocalUserPrefs,
) {
    let name_input = cx.new(|cx| {
        InputState::new(window, cx).placeholder("Nickname").default_value(prefs.nickname.clone().unwrap_or_default())
    });
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let name_input = name_input.clone();
        let view = view.clone();
        let cert_hash = cert_hash.clone();
        let prefs = prefs.clone();
        alert
            .title(format!("Nickname for {display_name}"))
            .close_button(true)
            .child(v_flex().gap_1().child(Input::new(&name_input)))
            .button_props(DialogButtonProps::default().ok_text("Set").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                let value = name_input.read(cx).value().to_string();
                let mut new_prefs = prefs.clone();
                new_prefs.nickname = (!value.trim().is_empty()).then_some(value);
                view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), new_prefs));
                true
            })
    });
}

/// Asks for a volume of at least `min`, starting from `volume`; `apply` gets it.
///
/// A dialog and not a slider in the menu, because a menu closes at any click in it, so also at the start of a drag.
fn open_volume_dialog(window: &mut Window, cx: &mut App, title: String, volume: f32, min: f32, apply: impl Fn(f32, &mut App) + 'static) {
    let slider = cx.new(|_| SliderState::new().min(min * 100.0).max(MAX_VOLUME * 100.0).step(5.0).default_value(volume * 100.0));
    let apply = Rc::new(apply);
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let (slider, apply) = (slider.clone(), apply.clone());
        alert
            .title(title.clone())
            .close_button(true)
            .child(
                v_flex()
                    .gap_2()
                    .w(px(280.))
                    .child(div().flex().justify_between().text_xs().child(percent_text(min)).child("100%").child(percent_text(MAX_VOLUME)))
                    .child(Slider::new(&slider)),
            )
            .button_props(DialogButtonProps::default().ok_text("Apply").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                let percent = slider.read(cx).value().end();
                apply(percent / 100.0, cx);
                true
            })
    });
}

