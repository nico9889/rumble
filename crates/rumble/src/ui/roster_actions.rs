//! Roster right-click context menus (PLAN.md STEP 8.1, design recorded there in full): the user and
//! channel menus `ui::roster::render_row` attaches to each row, plus the dialogs their actions open.
//! Split out from `ui::roster` (mirroring `ui::image_actions`'s "shared builder function" pattern, the
//! only other context menu in the crate before this STEP) to keep `render_row` focused on the row's own
//! render tree.
//!
//! Every real (non-stub) item here follows the same `net::bridge::ConnectionCommand` → `send_raw`
//! pattern already established for `MoveToChannel`/`SetSelfMute`/etc. — no server-side permission
//! tracking exists yet, so every item is always enabled (except where disabled for an obvious
//! client-side reason, e.g. targeting yourself) and a rejected action surfaces as a visible chat error
//! the same way `PermissionDenied` already does (see PLAN.md's STEP 8.1 entry, "no-silent-degradation").
//! Items deferred to STEP 11 appear as disabled stubs in the same position Qt has them, so the menu's
//! shape never needs to change again once STEP 11 fills them in.

use std::rc::Rc;

use gpui::{div, prelude::*, px, App, Context, Entity, Window};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::slider::{Slider, SliderState};
use gpui_component::{v_flex, WindowExt};

use crate::chat::markdown_to_html;
use crate::net::NetworkBridge;
use crate::state::{LocalUserPrefs, MessageScope};
use crate::ui::RosterView;

/// Everything a user row's context menu needs about its own user, gathered once in `render_row` (which
/// already has `&Roster`/`&User` in scope) so this module's builder functions don't each re-derive it.
pub(crate) struct UserMenuContext {
    pub session: u32,
    pub name: String,
    pub channel_id: u32,
    pub cert_hash: Option<String>,
    pub is_self: bool,
    pub priority_speaker: bool,
}

/// Builds the user row context menu. `view`/`net` are cloned per-item as needed (every `on_click`
/// closure must be `'static`).
pub(crate) fn user_menu(
    menu: PopupMenu,
    _window: &mut Window,
    cx: &mut Context<PopupMenu>,
    view: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    my_channel_id: Option<u32>,
    ctx: UserMenuContext,
) -> PopupMenu {
    let UserMenuContext { session, name, channel_id, cert_hash, is_self, priority_speaker } = ctx;
    let prefs = view.read(cx).effective_local_prefs(cx, session, cert_hash.as_deref());
    // Targeting yourself with an admin/local action is either a no-op (Join, Move Here) or nonsensical
    // (muting/ignoring/messaging yourself) — disabled rather than hidden, same "always show, disable
    // when it can't apply" precedent the rest of this menu uses for server-side permission gating.
    let disable_for_self = is_self;

    let menu = {
        let net = net.clone();
        menu.item(PopupMenuItem::new("Join").disabled(disable_for_self).on_click(move |_, _window, _cx| {
            net.move_to_channel(channel_id);
        }))
    };
    let menu = {
        let net = net.clone();
        let target = my_channel_id;
        menu.item(PopupMenuItem::new("Move Here").disabled(disable_for_self || target.is_none()).on_click(move |_, _window, _cx| {
            if let Some(target) = target {
                net.move_user_to_channel(session, target);
            }
        }))
    };
    let menu = menu.separator();

    let menu = {
        let net = net.clone();
        let name = name.clone();
        menu.item(PopupMenuItem::new("Kick...").disabled(disable_for_self).on_click(move |_, window, cx| {
            open_reason_dialog(window, cx, format!("Kick {name}"), "Kick", net.clone(), session, false);
        }))
    };
    let menu = {
        let net = net.clone();
        let name = name.clone();
        menu.item(PopupMenuItem::new("Ban...").disabled(disable_for_self).on_click(move |_, window, cx| {
            open_reason_dialog(window, cx, format!("Ban {name}"), "Ban", net.clone(), session, true);
        }))
    };
    let menu = menu.separator();

    let menu = {
        let net = net.clone();
        menu.item(PopupMenuItem::new("Mute").disabled(disable_for_self).on_click(move |_, _window, _cx| {
            net.set_user_mute(session, true);
        }))
    };
    let menu = {
        let net = net.clone();
        menu.item(PopupMenuItem::new("Deafen").disabled(disable_for_self).on_click(move |_, _window, _cx| {
            net.set_user_deaf(session, true);
        }))
    };
    let menu = {
        let net = net.clone();
        menu.item(PopupMenuItem::new("Priority Speaker").checked(priority_speaker).on_click(move |_, _window, _cx| {
            net.set_priority_speaker(session, !priority_speaker);
        }))
    };
    let menu = menu.separator();

    let menu = {
        let view = view.clone();
        let prefs = prefs.clone();
        let cert_hash = cert_hash.clone();
        menu.item(PopupMenuItem::new("Local Mute").disabled(disable_for_self).checked(prefs.local_mute).on_click(move |_, _window, cx| {
            let mut prefs = prefs.clone();
            prefs.local_mute = !prefs.local_mute;
            view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), prefs));
        }))
    };
    let menu = {
        let view = view.clone();
        let prefs = prefs.clone();
        let cert_hash = cert_hash.clone();
        menu.item(PopupMenuItem::new("Local Ignore").disabled(disable_for_self).checked(prefs.local_ignore).on_click(move |_, _window, cx| {
            let mut prefs = prefs.clone();
            prefs.local_ignore = !prefs.local_ignore;
            view.update(cx, |view, cx| view.set_local_prefs(cx, session, cert_hash.as_deref(), prefs));
        }))
    };
    // STEP 8.1's own design note: a stub on purpose even though TTS doesn't exist at all yet (STEP 14,
    // not STEP 11 like this menu's other stubs) — explicit user request, see PLAN.md's STEP 8.1 entry.
    let menu = menu.item(PopupMenuItem::new("Local Ignore TTS").disabled(true));
    let menu = {
        let view = view.clone();
        let prefs = prefs.clone();
        let cert_hash = cert_hash.clone();
        let name = name.clone();
        menu.item(PopupMenuItem::new("Local Volume...").disabled(disable_for_self).on_click(move |_, window, cx| {
            open_local_volume_dialog(window, cx, name.clone(), view.clone(), session, cert_hash.clone(), prefs.clone());
        }))
    };
    let menu = {
        let view = view.clone();
        let prefs = prefs.clone();
        let cert_hash = cert_hash.clone();
        let name = name.clone();
        menu.item(PopupMenuItem::new("Local Nickname...").disabled(disable_for_self).on_click(move |_, window, cx| {
            open_local_nickname_dialog(window, cx, name.clone(), view.clone(), session, cert_hash.clone(), prefs.clone());
        }))
    };
    let menu = menu.separator();

    let menu = {
        let view = view.clone();
        let net = net.clone();
        let name = name.clone();
        menu.item(PopupMenuItem::new("Send Message...").disabled(disable_for_self).on_click(move |_, window, cx| {
            open_private_message_dialog(window, cx, name.clone(), view.clone(), net.clone(), session);
        }))
    };
    let menu = menu.separator();

    // -- STEP 11 stubs: disabled, same position Qt has them, no tooltip/signal beyond the disabled state
    // (explicit design decision — see PLAN.md's STEP 8.1 entry).
    menu.item(PopupMenuItem::new("View Comment").disabled(true))
        .item(PopupMenuItem::new("Reset Avatar").disabled(true))
        .item(PopupMenuItem::new("User Information").disabled(true))
        .separator()
        .item(PopupMenuItem::new("Register").disabled(true))
        .separator()
        .item(PopupMenuItem::new("Add Friend").disabled(true))
        .item(PopupMenuItem::new("Update Friend").disabled(true))
        .item(PopupMenuItem::new("Remove Friend").disabled(true))
}

/// Everything a channel row's context menu needs, gathered once in `render_row`.
pub(crate) struct ChannelMenuContext {
    pub channel_id: u32,
    pub name: String,
    pub listening: bool,
    pub hidden: bool,
    pub pinned: bool,
}

pub(crate) fn channel_menu(
    menu: PopupMenu,
    _window: &mut Window,
    _cx: &mut Context<PopupMenu>,
    view: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    ctx: ChannelMenuContext,
) -> PopupMenu {
    let ChannelMenuContext { channel_id, name, listening, hidden, pinned } = ctx;

    let menu = {
        let net = net.clone();
        menu.item(PopupMenuItem::new("Join").on_click(move |_, _window, _cx| {
            net.move_to_channel(channel_id);
        }))
    };
    let menu = {
        let net = net.clone();
        menu.item(PopupMenuItem::new("Listen").checked(listening).on_click(move |_, _window, _cx| {
            net.toggle_channel_listening(channel_id, !listening);
        }))
    };
    let menu = menu.separator();

    let menu = {
        let name = name.clone();
        menu.item(PopupMenuItem::new("Copy URL").on_click(move |_, _window, cx| {
            let url = channel_url(channel_id, &name);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url));
        }))
    };
    let menu = {
        let view = view.clone();
        let net = net.clone();
        let name = name.clone();
        menu.item(PopupMenuItem::new("Send Message...").on_click(move |_, window, cx| {
            open_channel_message_dialog(window, cx, name.clone(), view.clone(), net.clone(), channel_id);
        }))
    };
    let menu = menu.separator();

    let menu = {
        let view = view.clone();
        menu.item(PopupMenuItem::new("Hide").checked(hidden).on_click(move |_, _window, cx| {
            view.update(cx, |view, cx| {
                view.set_channel_hidden(channel_id, !hidden);
                cx.notify();
            });
        }))
    };
    let menu = {
        let view = view.clone();
        menu.item(PopupMenuItem::new("Pin").checked(pinned).on_click(move |_, _window, cx| {
            view.update(cx, |view, cx| {
                view.set_channel_pinned(channel_id, !pinned);
                cx.notify();
            });
        }))
    };
    let menu = menu.separator();

    // -- STEP 11 stubs.
    menu.item(PopupMenuItem::new("Add Channel").disabled(true))
        .item(PopupMenuItem::new("ACL...").disabled(true))
        .item(PopupMenuItem::new("Remove Channel").disabled(true))
        .separator()
        .item(PopupMenuItem::new("Link").disabled(true))
        .item(PopupMenuItem::new("Unlink").disabled(true))
        .item(PopupMenuItem::new("Unlink All").disabled(true))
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

/// A single-line reason prompt for Kick (`ban: false`) / Ban (`ban: true`) — the "simplified Ban" this
/// STEP offers (reason only, no IP/duration/existing-ban-list management; that's the full `BanDialog`,
/// deferred to STEP 11 per PLAN.md). An empty reason is allowed (mirrors Qt's own
/// `QInputDialog::getText`, which accepts empty text on OK). A `bool` flag rather than a generic
/// `impl Fn(&NetworkBridge, String)` callback: `AlertDialog::on_ok` requires `Fn` (not `FnMut`), and the
/// outer dialog-content closure itself can be invoked more than once (every other dialog in this module
/// re-clones its captures for exactly this reason) — a boxed/`Rc`-wrapped callback would work too, but
/// two call sites don't justify that generality here.
fn open_reason_dialog(window: &mut Window, cx: &mut App, title: String, ok_label: &'static str, net: Rc<NetworkBridge>, session: u32, ban: bool) {
    let reason_input = cx.new(|cx| InputState::new(window, cx).placeholder("Reason (optional)"));
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let reason_input = reason_input.clone();
        let net = net.clone();
        alert
            .title(title.clone())
            .overlay_closable(true)
            .close_button(true)
            .child(v_flex().gap_1().child(Input::new(&reason_input)))
            .button_props(DialogButtonProps::default().ok_text(ok_label).show_cancel(true))
            .on_ok(move |_, _window, cx| {
                let reason = reason_input.read(cx).value().to_string();
                if ban {
                    net.ban_user(session, reason);
                } else {
                    net.kick_user(session, reason);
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
            .title(format!("Local nickname for {display_name}"))
            .overlay_closable(true)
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
            .title(format!("Local volume for {display_name}"))
            .overlay_closable(true)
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
fn open_private_message_dialog(window: &mut Window, cx: &mut App, recipient_name: String, view: Entity<RosterView>, net: Rc<NetworkBridge>, session: u32) {
    let compose = cx.new(|cx| InputState::new(window, cx).auto_grow(1, 8).placeholder("Message…"));
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let compose = compose.clone();
        let view = view.clone();
        let net = net.clone();
        alert
            .title(format!("Message to {recipient_name}"))
            .overlay_closable(true)
            .close_button(true)
            .child(v_flex().gap_1().w(px(360.)).child(Input::new(&compose)))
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
    let compose = cx.new(|cx| InputState::new(window, cx).auto_grow(1, 8).placeholder("Message…"));
    let recursive = cx.new(|_| false);
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let compose = compose.clone();
        let view = view.clone();
        let net = net.clone();
        let recursive = recursive.clone();
        alert
            .title(format!("Message to #{channel_name}"))
            .overlay_closable(true)
            .close_button(true)
            .child(
                v_flex()
                    .gap_2()
                    .w(px(360.))
                    .child(Input::new(&compose))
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
