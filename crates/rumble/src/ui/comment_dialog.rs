//! "Comment…": the dialog in which the local user writes their own comment.

use std::rc::Rc;

use gpui::{div, prelude::*, px, App, Context, Entity, Focusable, SharedString, Subscription, Window};
use gpui_component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_component::dialog::{DialogButtonProps, DialogId};
use gpui_component::spinner::Spinner;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, Sizable, WindowExt};

use crate::net::NetworkBridge;
use crate::state::{Roster, TooLong};
use crate::ui::rich_text_editor::{RichTextEditor, RichTextEvent};
use crate::ui::{colors, RosterView};

const WIDTH: f32 = 600.0;

/// Opens the dialog. The comment is asked for first when the server only announced it.
pub(crate) fn open_comment_dialog(window: &mut Window, cx: &mut App, roster: Entity<RosterView>, net: Rc<NetworkBridge>) {
    let Some(session) = roster.read(cx).roster().my_session else { return };
    roster.update(cx, |view, _| view.request_user_content(session));
    let dialog = cx.new(|cx| CommentDialog::new(session, roster, net, window, cx));
    let content = dialog.clone();
    let id = window.open_dialog(cx, move |window_dialog, _window, _cx| {
        let content = content.clone();
        window_dialog
            .title("Your comment")
            .w(px(WIDTH))
            // A click beside the dialog is too easily made to lose a text by it.
            .overlay_closable(false)
            .child(content.clone())
            // Enter belongs to the text.
            .on_ok(|_, _window, _cx| false)
            .on_cancel(move |_, window, cx| CommentDialog::may_close(&content, window, cx))
    });
    dialog.update(cx, |dialog, cx| {
        dialog.id = Some(id);
        dialog.focus_text(window, cx);
    });
}

struct CommentDialog {
    id: Option<DialogId>,
    session: u32,
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    /// `None` until the present comment has arrived.
    editor: Option<Entity<RichTextEditor>>,
    _subscriptions: Vec<Subscription>,
}

impl CommentDialog {
    fn new(session: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe_in(&roster, window, |dialog, _, window, cx| {
            if dialog.editor.is_none() {
                dialog.start_editing(window, cx);
                dialog.focus_text(window, cx);
            }
            cx.notify();
        });
        let mut dialog = Self { id: None, session, roster, net, editor: None, _subscriptions: vec![subscription] };
        dialog.start_editing(window, cx);
        dialog
    }

    /// Opens the editor once the present comment is known. What the server says later does not touch the text.
    fn start_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let roster = self.roster.read(cx).roster();
        let Some(me) = roster.users.get(&self.session) else { return };
        let html = match me.comment.value() {
            Some(html) => html.to_string(),
            None if me.comment.exists() => return,
            None => String::new(),
        };
        let limits = roster.limits;
        let editor = cx.new(|cx| RichTextEditor::new(&html, limits, window, cx));
        self._subscriptions.push(cx.subscribe_in(&editor, window, |dialog, _, event, window, cx| match event {
            RichTextEvent::Changed => cx.notify(),
            RichTextEvent::Submitted => dialog.save(window, cx),
        }));
        self.editor = Some(editor);
    }

    /// The dialog itself would focus the first button of the toolbar when it opens.
    fn focus_text(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.focus_handle(cx).focus(window, cx);
        }
    }

    fn problem(&self, cx: &App) -> Option<SharedString> {
        if self.roster.read(cx).roster().my_session != Some(self.session) {
            return Some("You are no longer connected to this server.".into());
        }
        self.editor.as_ref()?.read(cx).too_long().map(|too_long| match too_long {
            TooLong::Text { length, limit } => format!("Too long for this server: {length} of {limit} characters, formatting included.").into(),
            TooLong::WithImages { length, limit } => {
                format!("Too large for this server: {} of {} KB, images included.", length.div_ceil(1024), limit / 1024).into()
            }
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref().filter(|_| self.problem(cx).is_none()) else { return };
        let editor = editor.read(cx);
        if editor.is_modified() {
            self.net.set_my_comment(editor.html().to_string());
        }
        self.close(window, cx);
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }

    /// Asks before a changed text is lost.
    fn may_close(dialog: &Entity<Self>, window: &mut Window, cx: &mut App) -> bool {
        let modified = dialog.read(cx).editor.as_ref().is_some_and(|editor| editor.read(cx).is_modified());
        if modified {
            let dialog = dialog.clone();
            window.open_alert_dialog(cx, move |alert, _window, _cx| {
                let dialog = dialog.clone();
                alert
                    .title("Discard your changes?")
                    .button_props(DialogButtonProps::default().ok_text("Discard").ok_variant(ButtonVariant::Danger).show_cancel(true))
                    .on_ok(move |_, window, cx| {
                        dialog.update(cx, |dialog, cx| dialog.close(window, cx));
                        true
                    })
            });
        }
        !modified
    }
}

/// What to know before writing: the server keeps the comment of registered users only, and SuperUser's not even then.
fn forgetful_server(roster: &Roster, session: u32) -> Option<&'static str> {
    let me = roster.users.get(&session)?;
    if me.is_superuser() {
        Some("The server forgets SuperUser's comment when you leave.")
    } else if me.user_id.is_none() {
        Some("The server forgets the comment when you leave, because you are not registered on it.")
    } else {
        None
    }
}

impl Render for CommentDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let problem = self.problem(cx);
        let can_save = self.editor.is_some() && problem.is_none();
        let note = forgetful_server(self.roster.read(cx).roster(), self.session)
            .map(|note| div().text_sm().text_color(muted).child(note));
        v_flex()
            .gap_3()
            .child(match &self.editor {
                Some(editor) => editor.clone().into_any_element(),
                None => h_flex().gap_1p5().items_center().text_color(muted).child(Spinner::new().small()).child("Loading…").into_any_element(),
            })
            .children(note)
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
                    .child(
                        Button::new("save").primary().label("Save").disabled(!can_save).on_click(cx.listener(|dialog, _, window, cx| dialog.save(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::UserState;

    use super::*;

    #[test]
    fn it_says_when_the_server_forgets_the_comment() {
        let mut roster = Roster::default();
        let mut me = |user_id| {
            roster.apply_user_state(&UserState { session: Some(1), user_id, name: Some("me".into()), ..Default::default() });
            forgetful_server(&roster, 1).is_some()
        };
        assert!(me(None));
        assert!(!me(Some(7)));
        assert!(me(Some(0)), "SuperUser");
    }
}
