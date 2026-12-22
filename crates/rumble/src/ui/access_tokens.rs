//! "Access tokens…": the words that open the channels of the server one is connected to (STEP 9.21).

use std::rc::Rc;

use gpui::{div, prelude::*, px, App, Context, Entity, SharedString, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Input, InputState};
use gpui_component::notification::Notification;
use gpui_component::{h_flex, v_flex, ActiveTheme, IconName, Sizable, WindowExt};
use zeroize::Zeroizing;

use crate::net::{NetworkBridge, Token};
use crate::servers::AccessTokens;
use crate::ui::{colors, connecting, connection_status};

/// Opens the dialog, if there is a connection.
pub fn open_access_tokens(net: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    let status = connection_status::current(cx);
    let Some(target) = status.connected_target() else { return };
    let saved = connecting::saved_server(target.server.id.as_ref(), cx).cloned();
    // Connecting went on without them, so the ones in use are not all there are.
    let unreadable = saved.as_ref().is_some_and(|favorite| connecting::favorites_store(cx).resolve_tokens(favorite).is_err());
    let server_is_saved = saved.is_some();
    let form = cx.new(|cx| TokensForm::new(&target.tokens, server_is_saved, unreadable, window, cx));
    window.open_alert_dialog(cx, {
        let form = form.clone();
        move |alert, _, _| {
            let (submitted, net) = (form.clone(), net.clone());
            alert
                .title("Access tokens")
                .child(form.clone())
                .button_props(DialogButtonProps::default().ok_text("Save").show_cancel(true))
                .on_ok(move |_, window, cx| {
                    let tokens = submitted.read(cx).tokens(cx);
                    if let Err(error) = apply(tokens, &net, cx) {
                        let message = format!("The tokens are in use until you disconnect, but were not saved. {error}");
                        window.push_notification(Notification::new().message(message), cx);
                    }
                    true
                })
        }
    });
    // After the dialog has taken the focus for its first control.
    form.update(cx, |form, cx| form.focus_last(window, cx));
}

/// Uses `tokens` from now on, and saves them if the server is saved. Says why they could not be saved.
fn apply(tokens: AccessTokens, net: &NetworkBridge, cx: &mut App) -> Result<(), String> {
    let status = connection_status::current(cx);
    let Some(target) = status.connected_target() else { return Ok(()) };
    let favorite = connecting::saved_server(target.server.id.as_ref(), cx).cloned();
    let saved = favorite.map_or(Ok(()), |favorite| connecting::save_tokens(favorite, &tokens, cx));
    connection_status::set_tokens(tokens.clone(), cx);
    net.set_access_tokens(tokens);
    saved
}

/// Uses the password that the user gave to a channel, in place of the `old` one: without it they could not speak there.
pub(crate) fn use_channel_password(old: Option<&Token>, new: &Token, net: &NetworkBridge, cx: &mut App) {
    let status = connection_status::current(cx);
    let Some(target) = status.connected_target() else { return };
    let mut tokens = target.tokens.clone();
    tokens.replace(old.map(Token::as_str), new.as_str());
    if tokens == target.tokens {
        return;
    }
    let favorite = connecting::saved_server(target.server.id.as_ref(), cx).cloned();
    // Saved tokens that cannot be read are not in `tokens`, and saving would delete them.
    if let Some(favorite) = favorite.filter(|favorite| connecting::favorites_store(cx).resolve_tokens(favorite).is_ok()) {
        if let Err(e) = connecting::save_tokens(favorite, &tokens, cx) {
            tracing::warn!("the password of a channel was not saved: {e}");
        }
    }
    connection_status::set_tokens(tokens.clone(), cx);
    net.set_access_tokens(tokens);
}

struct TokensForm {
    /// One field per token. The number makes a row's elements unique: the position changes when a row above is removed.
    rows: Vec<(usize, Entity<InputState>)>,
    next_row: usize,
    server_is_saved: bool,
    unreadable: bool,
}

impl TokensForm {
    fn new(tokens: &AccessTokens, server_is_saved: bool, unreadable: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut form = Self { rows: Vec::new(), next_row: 0, server_is_saved, unreadable };
        for token in tokens.as_slice() {
            form.add_row(token, window, cx);
        }
        if form.rows.is_empty() {
            form.add_row("", window, cx);
        }
        form
    }

    fn add_row(&mut self, token: &str, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| InputState::new(window, cx).default_value(SharedString::from(token.to_string())));
        self.rows.push((self.next_row, field));
        self.next_row += 1;
    }

    fn focus_last(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, field)) = self.rows.last() {
            field.update(cx, |field, cx| field.focus(window, cx));
        }
    }

    fn tokens(&self, cx: &App) -> AccessTokens {
        let fields: Vec<_> = self.rows.iter().map(|(_, field)| field.read(cx).value()).collect();
        let mut text = Zeroizing::new(String::with_capacity(fields.iter().map(|field| field.len() + 1).sum()));
        for field in &fields {
            text.push_str(field);
            text.push('\n');
        }
        AccessTokens::from_lines(&text)
    }
}

impl Render for TokensForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let explanation = if self.server_is_saved {
            "A token opens the channels that ask for it."
        } else {
            "A token opens the channels that ask for it. These last until you disconnect, because this server is not saved."
        };
        let rows = self.rows.iter().map(|(number, field)| {
            let number = *number;
            h_flex().gap_2().child(div().flex_1().child(Input::new(field))).child(
                Button::new(("remove-token", number)).ghost().icon(IconName::Close).tooltip("Remove").on_click(cx.listener(move |form, _, _, cx| {
                    form.rows.retain(|(row, _)| *row != number);
                    cx.notify();
                })),
            )
        });
        v_flex()
            .gap_3()
            .child(div().text_sm().child(explanation))
            .when(self.unreadable, |this| {
                let warning = "The saved tokens cannot be read from the system Keychain. Saving here replaces them.";
                this.child(div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(warning))
            })
            // The dialog grows with its content past the window, so the list scrolls instead.
            .child(v_flex().id("tokens").max_h(px(280.0)).overflow_y_scroll().gap_2().children(rows))
            .child(h_flex().child(Button::new("add-token").small().icon(IconName::Plus).label("Add").on_click(cx.listener(|form, _, window, cx| {
                form.add_row("", window, cx);
                form.focus_last(window, cx);
                cx.notify();
            }))))
    }
}
