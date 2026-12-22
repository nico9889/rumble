//! The roster's right-click context menus: turns the entries `ui::roster_menu` chose into menu items, and opens the
//! dialogs their actions need.
//!
//! Every action goes to the server as a command and the server decides: a refusal shows up in the chat log like any
//! other `PermissionDenied`.

use std::path::Path;
use std::rc::Rc;

use gpui::{div, prelude::*, px, App, AsyncWindowContext, Context, Entity, PathPromptOptions, Window};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::slider::{Slider, SliderState};
use gpui_component::{v_flex, WindowExt};

use crate::chat::fit_image::{fit_image, FitImageError, ImageLimit, MAX_FILE_BYTES};
use crate::chat::markdown_to_html;
use crate::net::NetworkBridge;
use crate::state::{LocalUserPrefs, MessageScope, RowKind};
use crate::ui::roster::PermissionsChanged;
use crate::ui::roster_menu::{self, ChannelEntry, ModerationEntry, UserEntry, UserMenu};
use crate::ui::RosterView;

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
        UserEntry::MuteMyself => PopupMenuItem::new("Mute")
            .checked(roster_view.self_mute())
            .on_click(move |_, _window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_self_mute(cx);
                cx.notify();
            });
        }),
        UserEntry::DeafenMyself => PopupMenuItem::new("Deafen")
            .checked(roster_view.self_deaf())
            .on_click(move |_, _window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_self_deaf(cx);
                cx.notify();
            });
        }),
        UserEntry::ChooseAvatar => PopupMenuItem::new("Choose avatar…").on_click(move |_, window, cx| choose_avatar(window, cx, view.clone(), net.clone())),
        UserEntry::RemoveAvatar => PopupMenuItem::new("Remove avatar").on_click(move |_, _window, _cx| net.set_my_avatar(Vec::new())),
        UserEntry::Register => PopupMenuItem::new("Register…").on_click(move |_, window, cx| open_register_dialog(window, cx, &name, net.clone())),
        UserEntry::SendMessage => PopupMenuItem::new("Send message…").on_click(move |_, window, cx| {
            open_private_message_dialog(window, cx, name.clone(), view.clone(), net.clone(), session);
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
            open_local_volume_dialog(window, cx, name.clone(), view.clone(), session, cert_hash.clone(), prefs.clone());
        }),
        UserEntry::Nickname => PopupMenuItem::new("Nickname…").on_click(move |_, window, cx| {
            open_local_nickname_dialog(window, cx, name.clone(), view.clone(), session, cert_hash.clone(), prefs.clone());
        }),
        UserEntry::Friend => PopupMenuItem::new("Friend").checked(prefs.is_friend()).on_click(move |_, _window, cx| {
            let friend_name = (!prefs.is_friend()).then(|| name.clone());
            let prefs = LocalUserPrefs { friend_name, ..prefs.clone() };
            view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), prefs));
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
        ModerationEntry::Kick => removal_item("Kick…", Removal::Kick, user.name.clone(), net, session),
        ModerationEntry::Ban => removal_item("Ban…", Removal::Ban, user.name.clone(), net, session),
    }
}

fn removal_item(label: &'static str, removal: Removal, name: String, net: Rc<NetworkBridge>, session: u32) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, window, cx| open_reason_dialog(window, cx, &name, net.clone(), session, removal))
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
    view.update(cx, |view, _| view.request_permissions(channel_id));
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
            open_channel_message_dialog(window, cx, name.clone(), view.clone(), net.clone(), channel_id);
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
/// from `ServerHandler`'s live connection info: `rumble` has no equivalent single place holding "the
/// currently connected server's host/port" reachable from the roster view today, and a channel-name-only
/// `mumble://` URL is still a genuinely useful "paste this to point someone at this channel" link within
/// the same server. Percent-encodes the channel name (spaces and `/` in particular) so a link with either
/// still round-trips through `net::bridge`'s own `parse_mumble_url` (STEP 8).
fn channel_url(channel_id: u32, name: &str) -> String {
    let encoded = percent_encoding::percent_encode(name.as_bytes(), CHANNEL_URL_ENCODE_SET);
    format!("mumble:///{encoded}?channel_id={channel_id}")
}

/// RFC 3986 unreserved characters — everything else in a channel name gets percent-encoded for
/// `channel_url`. `percent-encoding` is already a direct dependency, used the same way by
/// `servers::percent_decode`/`chat::sanitize` for the other end of this same round trip
/// (`net::bridge`'s `parse_mumble_url`).
const CHANNEL_URL_ENCODE_SET: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// The longest side of an avatar, as in the official client.
const AVATAR_SIDE: u32 = 1024;
/// The size of an avatar on a server that states no limit: the one servers have by default.
const DEFAULT_AVATAR_BYTES: usize = 128 * 1024;

/// Lets the user pick a file and sends it as their avatar, made to fit the server's limit.
fn choose_avatar(window: &mut Window, cx: &mut App, view: Entity<RosterView>, net: Rc<NetworkBridge>) {
    let my_session = view.read(cx).roster().my_session;
    let picked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
    window
        .spawn(cx, async move |cx: &mut AsyncWindowContext| {
            let prepared = match picked.await {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.into_iter().next() else { return };
                    let bytes = view.read_with(cx, |view, _| view.roster().image_limit).unwrap_or(DEFAULT_AVATAR_BYTES);
                    let limit = ImageLimit { side: AVATAR_SIDE, bytes };
                    cx.background_executor().spawn(async move { avatar_from_file(&path, limit) }).await
                }
                Ok(Err(e)) => Err(format!("Unable to open the file chooser: {e}.")),
                // Cancelled.
                Ok(Ok(None)) | Err(_) => return,
            };
            // The window may be gone by now.
            let _ = cx.update(|window, cx| match prepared {
                // The user left while choosing: the picture was not meant for the next server.
                Ok(_) if view.read(cx).roster().my_session != my_session => {}
                Ok(image) => net.set_my_avatar(image),
                Err(reason) => {
                    window.open_alert_dialog(cx, move |alert, _window, _cx| {
                        alert.title("Unable to set the avatar").description(reason.clone())
                    });
                }
            });
        })
        .detach();
}

/// Reads and prepares the picked file; the error is a sentence for the user.
fn avatar_from_file(path: &Path, limit: ImageLimit) -> Result<Vec<u8>, String> {
    let size = std::fs::metadata(path).map_err(|e| format!("Unable to read the file: {e}."))?.len();
    if size > MAX_FILE_BYTES {
        return Err(format!("The file is larger than {} MB.", MAX_FILE_BYTES / (1024 * 1024)));
    }
    let file = std::fs::read(path).map_err(|e| format!("Unable to read the file: {e}."))?;
    fit_image(&file, limit).map_err(|e| match e {
        FitImageError::Unreadable(_) => "The file is not an image rumble can read, or it is damaged.".to_string(),
        FitImageError::LimitTooSmall { .. } => "The server's limit is too low for any image.".to_string(),
        FitImageError::Unwritable(_) => format!("{e}."),
    })
}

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

/// How a user is taken off the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    Kick,
    Ban,
}

/// Asks for the reason of a kick or a ban; an empty one is allowed, as in the official client. The ban has no address
/// or duration yet (WP-R04, wave 8).
fn open_reason_dialog(window: &mut Window, cx: &mut App, name: &str, net: Rc<NetworkBridge>, session: u32, removal: Removal) {
    let label = match removal {
        Removal::Kick => "Kick",
        Removal::Ban => "Ban",
    };
    let title = format!("{label} {name}");
    let reason_input = cx.new(|cx| InputState::new(window, cx).placeholder("Reason (optional)"));
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let reason_input = reason_input.clone();
        let net = net.clone();
        alert
            .title(title.clone())
            .close_button(true)
            .child(v_flex().gap_1().child(Input::new(&reason_input)))
            .button_props(DialogButtonProps::default().ok_text(label).show_cancel(true))
            .on_ok(move |_, _window, cx| {
                let reason = reason_input.read(cx).value().to_string();
                match removal {
                    Removal::Kick => net.kick_user(session, reason),
                    Removal::Ban => net.ban_user(session, reason),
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

/// A real, draggable `Slider` for per-user local playback gain (0%-200%) — deliberately its own
/// `AlertDialog` overlay rather than a `PopupMenuItem::element` embedded in the context menu itself:
/// `gpui-component`'s `PopupMenu` dismisses on *any* click within an item's row (confirmed reading
/// `menu/popup_menu.rs`'s `render_item`/`on_click`), which would cut a drag short before the pointer-up
/// that actually reads the slider's value — the same overlay mechanism already used for Kick/Ban/
/// Nickname above sidesteps that entirely. Applies live as the user drags via `SliderState`'s emitted
/// `SliderEvent::Change` isn't wired here (would need a `Subscription` this one-shot dialog has nowhere
/// to keep alive) — the value is instead read once, on "Apply", the same "read on confirm" pattern
/// `ui::settings`'s other dialogs already use for their own `Input`s. No `net` parameter: applying the
/// new volume goes through `RosterView::set_local_prefs`, which already calls `NetworkBridge::
/// set_local_volume` itself (see that method's doc).
fn open_local_volume_dialog(
    window: &mut Window,
    cx: &mut App,
    display_name: String,
    view: Entity<RosterView>,
    session: u32,
    cert_hash: Option<String>,
    prefs: LocalUserPrefs,
) {
    let slider = cx.new(|_| SliderState::new().min(0.0).max(200.0).step(5.0).default_value(prefs.local_volume * 100.0));
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let slider = slider.clone();
        let view = view.clone();
        let cert_hash = cert_hash.clone();
        let prefs = prefs.clone();
        alert
            .title(format!("Volume for {display_name}"))
            .close_button(true)
            .child(
                v_flex()
                    .gap_2()
                    .w(px(280.))
                    .child(div().flex().justify_between().text_xs().child("0%").child("100%").child("200%"))
                    .child(Slider::new(&slider)),
            )
            .button_props(DialogButtonProps::default().ok_text("Apply").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                let percent = slider.read(cx).value().end();
                let mut new_prefs = prefs.clone();
                new_prefs.local_volume = (percent / 100.0).max(0.0);
                view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), new_prefs));
                true
            })
    });
}

/// The local user's own name/session, for `log_outgoing`'s `sender_name`/`sender_session` — shared by
/// [`open_private_message_dialog`] and [`open_channel_message_dialog`], the two `on_ok` handlers that
/// each need to attribute their own local echo to "me". `("", None)` before the roster has synced
/// (`my_session` unset), same fallback `ChatView::on_input_event`'s own send path already uses.
fn my_identity(view: &RosterView) -> (String, Option<u32>) {
    view.roster().my_session.map(|s| (view.roster().user_display_name(s).unwrap_or_default().to_string(), Some(s))).unwrap_or_default()
}

/// Composes and sends a private (1:1) message via the roster's user context menu — reuses the same
/// Markdown→HTML compose pipeline as the main compose box (`chat::markdown_to_html`, STEP 5), not a
/// plain-text input, matching the original client's own `TextMessage` dialog (a rich-text editor, not
/// plain text — see PLAN.md's STEP 8.1 entry). Local echo goes through `ChatView::log_outgoing` — see
/// that method's doc for why a private message needs its own local echo at all.
pub(crate) fn open_private_message_dialog(window: &mut Window, cx: &mut App, recipient_name: String, view: Entity<RosterView>, net: Rc<NetworkBridge>, session: u32) {
    let compose = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Message…"));
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let compose = compose.clone();
        let view = view.clone();
        let net = net.clone();
        alert
            .title(format!("Message to {recipient_name}"))
            .close_button(true)
            .child(v_flex().gap_1().w(px(360.)).child(Textarea::new(&compose)))
            .button_props(DialogButtonProps::default().ok_text("Send").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                let raw = compose.read(cx).text().to_string();
                if raw.trim().is_empty() {
                    return true;
                }
                let html = markdown_to_html(&raw);
                net.send_private_message(vec![session], html.clone());
                view.update(cx, |view, cx| {
                    let (my_name, my_session) = my_identity(view);
                    if let Some(chat) = view.chat_entity() {
                        chat.update(cx, |chat, cx| {
                            chat.log_outgoing(MessageScope::Private, my_name, my_session, None, Some(session), &html);
                            cx.notify();
                        });
                    }
                });
                true
            })
    });
}

/// Composes and sends a message to an arbitrary channel (not necessarily the local user's current one)
/// via the channel context menu, with an optional "tree" (recursive to sub-channels) checkbox — same
/// compose pipeline as [`open_private_message_dialog`], see that function's doc.
fn open_channel_message_dialog(window: &mut Window, cx: &mut App, channel_name: String, view: Entity<RosterView>, net: Rc<NetworkBridge>, channel_id: u32) {
    let compose = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Message…"));
    let recursive = cx.new(|_| false);
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let compose = compose.clone();
        let view = view.clone();
        let net = net.clone();
        let recursive = recursive.clone();
        alert
            .title(format!("Message to #{channel_name}"))
            .close_button(true)
            .child(
                v_flex()
                    .gap_2()
                    .w(px(360.))
                    .child(Textarea::new(&compose))
                    .child(gpui_component::checkbox::Checkbox::new("channel-message-tree").label("Include sub-channels").on_click({
                        let recursive = recursive.clone();
                        move |checked, _window, cx| {
                            recursive.update(cx, |value, _| *value = *checked);
                        }
                    })),
            )
            .button_props(DialogButtonProps::default().ok_text("Send").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                let raw = compose.read(cx).text().to_string();
                if raw.trim().is_empty() {
                    return true;
                }
                let html = markdown_to_html(&raw);
                let tree = *recursive.read(cx);
                net.send_channel_message(channel_id, html.clone(), tree);
                view.update(cx, |view, cx| {
                    let (my_name, my_session) = my_identity(view);
                    let scope = if tree { MessageScope::Tree } else { MessageScope::Channel };
                    if let Some(chat) = view.chat_entity() {
                        chat.update(cx, |chat, cx| {
                            chat.log_outgoing(scope, my_name, my_session, Some(channel_id), None, &html);
                            cx.notify();
                        });
                    }
                });
                true
            })
    });
}
