//! "Send message…": the dialog that writes to a user or to any channel, with the editor of the comment.

use std::rc::Rc;

use gpui::{div, prelude::*, px, App, Context, Entity, Focusable, SharedString, Subscription, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::DialogId;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, WindowExt};

use crate::net::NetworkBridge;
use crate::state::{MessageScope, Roster};
use crate::ui::rich_text_editor::{RichTextEditor, RichTextEvent};
use crate::ui::{colors, confirm_discard, too_long_text, RosterView};

const WIDTH: f32 = 600.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recipient {
    User(u32),
    Channel(u32),
}

impl Recipient {
    fn name(self, roster: &Roster) -> Option<&str> {
        match self {
            Self::User(session) => roster.user_display_name(session),
            Self::Channel(id) => roster.channel_display_name(id),
        }
    }
}

pub(crate) fn open_message_dialog(window: &mut Window, cx: &mut App, recipient: Recipient, roster: Entity<RosterView>, net: Rc<NetworkBridge>) {
    let state = roster.read(cx).roster();
    let (Some(my_session), Some(name)) = (state.my_session, recipient.name(state)) else { return };
    let title = SharedString::from(format!("Message to {name}"));
    let dialog = cx.new(|cx| MessageDialog::new(recipient, my_session, roster, net, window, cx));
    let content = dialog.clone();
    let id = window.open_dialog(cx, move |window_dialog, _window, _cx| {
        let content = content.clone();
        window_dialog
            .title(title.clone())
            .w(px(WIDTH))
            // A click beside the dialog is too easily made to lose a text by it.
            .overlay_closable(false)
            .child(content.clone())
            // Enter belongs to the text.
            .on_ok(|_, _window, _cx| false)
            .on_cancel(move |_, window, cx| MessageDialog::may_close(&content, window, cx))
    });
    dialog.update(cx, |dialog, cx| {
        dialog.id = Some(id);
        // The dialog itself would focus the first button of the toolbar.
        dialog.editor.focus_handle(cx).focus(window, cx);
    });
}

struct MessageDialog {
    id: Option<DialogId>,
    recipient: Recipient,
    /// The connection the dialog was opened in: in another one the same numbers are other people.
    my_session: u32,
    sub_channels: bool,
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    editor: Entity<RichTextEditor>,
    _subscriptions: Vec<Subscription>,
}

impl MessageDialog {
    fn new(recipient: Recipient, my_session: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let limits = roster.read(cx).roster().limits;
        let editor = cx.new(|cx| RichTextEditor::new("", limits, window, cx));
        let subscriptions = vec![
            cx.observe(&roster, |_, _, cx| cx.notify()),
            cx.subscribe_in(&editor, window, |dialog, _, event, window, cx| match event {
                RichTextEvent::Changed => cx.notify(),
                RichTextEvent::Submitted => dialog.send(window, cx),
            }),
        ];
        Self { id: None, recipient, my_session, sub_channels: false, roster, net, editor, _subscriptions: subscriptions }
    }

    /// Why the message cannot be sent now. The text stays.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        unreachable_reason(self.roster.read(cx).roster(), self.my_session, self.recipient)
            .map(SharedString::from)
            .or_else(|| self.editor.read(cx).too_long().map(too_long_text))
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let html = self.editor.read(cx).html().to_string();
        if html.is_empty() || self.problem(cx).is_some() {
            return;
        }
        let (scope, channel, user) = match self.recipient {
            Recipient::User(session) => {
                self.net.send_private_message(vec![session], html.clone());
                (MessageScope::Private, None, Some(session))
            }
            Recipient::Channel(id) => {
                self.net.send_channel_message(id, html.clone(), self.sub_channels);
                (if self.sub_channels { MessageScope::Tree } else { MessageScope::Channel }, Some(id), None)
            }
        };
        // The server does not send a message back to who wrote it.
        let roster = self.roster.read(cx);
        let my_name = roster.roster().user_display_name(self.my_session).unwrap_or_default().to_string();
        if let Some(chat) = roster.chat_entity().cloned() {
            chat.update(cx, |chat, cx| {
                chat.log_outgoing(scope, my_name, Some(self.my_session), channel, user, &html);
                cx.notify();
            });
        }
        self.close(window, cx);
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }

    /// Asks before a written text is lost.
    fn may_close(dialog: &Entity<Self>, window: &mut Window, cx: &mut App) -> bool {
        let written = dialog.read(cx).editor.read(cx).is_modified();
        if written {
            let dialog = dialog.clone();
            confirm_discard(window, cx, "Discard the message?", move |window, cx| dialog.update(cx, |dialog, cx| dialog.close(window, cx)));
        }
        !written
    }
}

fn unreachable_reason(roster: &Roster, my_session: u32, recipient: Recipient) -> Option<&'static str> {
    if roster.my_session != Some(my_session) {
        return Some("The connection has ended since you opened this message.");
    }
    if recipient.name(roster).is_some() {
        return None;
    }
    Some(match recipient {
        Recipient::User(_) => "This user has left the server.",
        Recipient::Channel(_) => "This channel no longer exists.",
    })
}

impl Render for MessageDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = self.problem(cx);
        let can_send = problem.is_none() && !self.editor.read(cx).html().is_empty();
        let to_sub_channels = matches!(self.recipient, Recipient::Channel(_)).then(|| {
            Checkbox::new("message-sub-channels").label("Include sub-channels").checked(self.sub_channels).on_click(cx.listener(|dialog, checked: &bool, _, cx| {
                dialog.sub_channels = *checked;
                cx.notify();
            }))
        });
        v_flex()
            .gap_3()
            .child(self.editor.clone())
            .children(to_sub_channels)
            .children(problem.map(|problem| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(problem)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|_, _, window, cx| {
                        let dialog = cx.entity();
                        // Not from inside this entity's own update, which `may_close` reads.
                        window.defer(cx, move |window, cx| {
                            if Self::may_close(&dialog, window, cx) {
                                dialog.update(cx, |dialog, cx| dialog.close(window, cx));
                            }
                        });
                    })))
                    .child(Button::new("send").primary().label("Send").disabled(!can_send).on_click(cx.listener(|dialog, _, window, cx| dialog.send(window, cx)))),
            )
    }
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;

    #[test]
    fn a_message_goes_only_to_who_it_was_written_for() {
        let mut roster = Roster { my_session: Some(1), ..Default::default() };
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        assert_eq!(unreachable_reason(&roster, 1, Recipient::User(2)), None);
        assert_eq!(unreachable_reason(&roster, 1, Recipient::Channel(0)), None);
        assert!(unreachable_reason(&roster, 1, Recipient::User(3)).is_some());
        assert!(unreachable_reason(&roster, 1, Recipient::Channel(3)).is_some());
        roster.my_session = Some(5);
        assert!(unreachable_reason(&roster, 1, Recipient::User(2)).is_some(), "2 may be somebody else now");
    }
}
