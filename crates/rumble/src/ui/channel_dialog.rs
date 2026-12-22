//! "Add channel…" and "Edit channel…": one dialog for both. "Remove channel…" only asks.
//!
//! The dialog closes when the server says that the change was made. The server does not say which message a refusal
//! answers, so the next refusal counts as the answer.

use std::rc::Rc;
use std::time::Duration;

use gpui::{div, prelude::*, px, App, Context, Entity, Focusable, Pixels, SharedString, Subscription, Task, Window};
use gpui_component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::{DialogButtonProps, DialogId};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::spinner::Spinner;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, IndexPath, Sizable, WindowExt};

use crate::net::{AccessRules, ChannelEdit, NetworkBridge, NewChannel, RulesAnswer, RulesChange, Token};
use crate::state::Roster;
use crate::ui::access_tokens::use_channel_password;
use crate::ui::rich_text_editor::{RichTextEditor, RichTextEvent};
use crate::ui::roster::{AccessRulesArrived, ChannelNews};
use crate::ui::roster_menu::{temporary_only, ROOT_CHANNEL};
use crate::ui::{colors, confirm_discard, too_long_text, RosterView};

const WIDTH: f32 = 600.0;
const INDENT: f32 = 16.0;
/// The server decides how deep the tree is; the names have to stay in sight.
const MAX_INDENTS: usize = 12;
/// The server drops some messages without a word, for instance when channels are added too quickly.
const ANSWER_TIME: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// A new channel inside this one.
    AddTo(u32),
    Edit(u32),
}

impl Purpose {
    /// The channel that has to exist for the dialog to make sense.
    fn channel_id(self) -> u32 {
        match self {
            Self::AddTo(id) | Self::Edit(id) => id,
        }
    }
}

pub(crate) fn open_channel_dialog(window: &mut Window, cx: &mut App, purpose: Purpose, roster: Entity<RosterView>, net: Rc<NetworkBridge>) {
    let state = roster.read(cx).roster();
    let (Some(my_session), Some(name)) = (state.my_session, state.channel_display_name(purpose.channel_id())) else { return };
    let title = SharedString::from(match purpose {
        Purpose::AddTo(_) => format!("Add channel in {name}"),
        Purpose::Edit(_) => format!("Edit {name}"),
    });
    if let Purpose::Edit(id) = purpose {
        roster.update(cx, |view, _| view.request_channel_description(id));
    }
    let dialog = cx.new(|cx| ChannelDialog::new(purpose, my_session, roster, net, window, cx));
    let content = dialog.clone();
    let id = window.open_dialog(cx, move |window_dialog, _window, _cx| {
        let content = content.clone();
        window_dialog
            .title(title.clone())
            .w(px(WIDTH))
            // A click beside the dialog is too easily made to lose a text by it.
            .overlay_closable(false)
            .child(content.clone())
            // The fields decide what Enter does.
            .on_ok(|_, _window, _cx| false)
            .on_cancel(move |_, window, cx| ChannelDialog::may_close(&content, window, cx))
    });
    dialog.update(cx, |dialog, cx| {
        dialog.id = Some(id);
        let first = if dialog.has_name() { &dialog.name } else { &dialog.position };
        first.focus_handle(cx).focus(window, cx);
    });
}

/// What the server was asked for.
enum Request {
    Add(NewChannel),
    Edit(ChannelEdit),
}

/// What the server has not answered yet.
struct Waiting {
    request: Option<Request>,
    /// The new password, or none any more.
    password: Option<Option<Token>>,
    _give_up: Task<()>,
}

/// The channel as it was when the dialog opened: what differs from it is what the user changed.
struct Original {
    parent: Option<u32>,
    name: String,
    position: i32,
    max_users: u32,
}

impl Original {
    /// The server made this change.
    fn accept(&mut self, edit: ChannelEdit) {
        let ChannelEdit { parent, name, description: _, position, max_users } = edit;
        self.parent = parent.or(self.parent);
        self.name = name.unwrap_or_else(|| std::mem::take(&mut self.name));
        self.position = position.unwrap_or(self.position);
        self.max_users = max_users.unwrap_or(self.max_users);
    }
}

struct ChannelDialog {
    id: Option<DialogId>,
    purpose: Purpose,
    /// The connection the dialog was opened in: in another one the same numbers are other channels.
    my_session: u32,
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    original: Original,
    /// The channel around this one, to move it. `None` for a new channel and for the root.
    inside: Option<Entity<SelectState<SearchableVec<Place>>>>,
    name: Entity<InputState>,
    position: Entity<InputState>,
    max_users: Entity<InputState>,
    temporary: bool,
    password: Entity<InputState>,
    /// The password that the server has. `None` until it has said so.
    present_password: Option<Option<Token>>,
    /// `None` until the present description has arrived.
    description: Option<Entity<RichTextEditor>>,
    waiting: Option<Waiting>,
    /// Why the server did not do it.
    failure: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl ChannelDialog {
    fn new(purpose: Purpose, my_session: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = roster.read(cx).roster();
        let original = match purpose {
            Purpose::Edit(id) => state.channels.get(&id).map(|channel| Original {
                parent: channel.parent,
                name: channel.name.clone(),
                position: channel.position,
                max_users: channel.max_users,
            }),
            Purpose::AddTo(_) => None,
        }
        .unwrap_or(Original { parent: None, name: String::new(), position: 0, max_users: 0 });
        let temporary = purpose_allows_only_temporary(purpose, state);
        let max_users = if original.max_users == 0 { String::new() } else { original.max_users.to_string() };
        let name = cx.new(|cx| InputState::new(window, cx).default_value(original.name.clone()));
        let position = cx.new(|cx| InputState::new(window, cx).default_value(original.position.to_string()));
        let max_users = cx.new(|cx| InputState::new(window, cx).placeholder("Server's limit").default_value(max_users));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let places = match purpose {
            Purpose::Edit(id) if id != ROOT_CHANNEL => places(roster.read(cx).roster(), id),
            Purpose::Edit(_) | Purpose::AddTo(_) => Vec::new(),
        };
        let inside = (!places.is_empty()).then(|| {
            let at = places.iter().position(|place| Some(place.id) == original.parent).map(|row| IndexPath::default().row(row));
            cx.new(|cx| SelectState::new(SearchableVec::new(places), at, window, cx).searchable(true))
        });
        let mut subscriptions = vec![
            cx.subscribe_in(&roster, window, Self::on_news),
            cx.subscribe_in(&roster, window, Self::on_rules),
            cx.observe_in(&roster, window, |dialog, _, window, cx| {
                dialog.start_description(window, cx);
                cx.notify();
            }),
        ];
        subscriptions.extend([&name, &position, &max_users, &password].map(|field| {
            cx.subscribe_in(field, window, |dialog, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => dialog.changed(cx),
                InputEvent::PressEnter { .. } => dialog.save(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            })
        }));
        subscriptions.extend(inside.as_ref().map(|inside| cx.subscribe(inside, |dialog, _, _: &SelectEvent<_>, cx| dialog.changed(cx))));
        let mut dialog = Self {
            id: None,
            purpose,
            my_session,
            roster,
            net,
            original,
            inside,
            name,
            position,
            max_users,
            temporary,
            password,
            present_password: None,
            description: None,
            waiting: None,
            failure: None,
            _subscriptions: subscriptions,
        };
        dialog.start_description(window, cx);
        if let Purpose::Edit(id) = purpose {
            dialog.net.request_access_rules(id);
        }
        dialog
    }

    /// Opens the editor once the present description is known. What the server says later does not touch the text.
    fn start_description(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.description.is_some() {
            return;
        }
        let roster = self.roster.read(cx).roster();
        let html = match self.purpose {
            Purpose::AddTo(_) => String::new(),
            Purpose::Edit(id) => {
                let Some(channel) = roster.channels.get(&id) else { return };
                match channel.description.value() {
                    Some(html) => html.to_string(),
                    None if channel.description.exists() => return,
                    None => String::new(),
                }
            }
        };
        let limits = roster.limits;
        let editor = cx.new(|cx| RichTextEditor::new(&html, limits, window, cx));
        self._subscriptions.push(cx.subscribe_in(&editor, window, |dialog, _, event, window, cx| match event {
            RichTextEvent::Changed => dialog.changed(cx),
            RichTextEvent::Submitted => dialog.save(window, cx),
        }));
        self.description = Some(editor);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.failure = None;
        cx.notify();
    }

    /// The root channel cannot be renamed.
    fn has_name(&self) -> bool {
        self.purpose != Purpose::Edit(ROOT_CHANNEL)
    }

    /// Where the channel moves, if the user chose another place.
    fn new_parent(&self, cx: &App) -> Option<u32> {
        let chosen = *self.inside.as_ref()?.read(cx).selected_value()?;
        (Some(chosen) != self.original.parent).then_some(chosen)
    }

    /// The description, if the user changed it.
    fn new_description(&self, cx: &App) -> Option<String> {
        let editor = self.description.as_ref()?.read(cx);
        editor.is_modified().then(|| editor.html().to_string())
    }

    /// The password, if the user changed it.
    fn new_password(&self, cx: &App) -> Result<Option<Option<Token>>, SharedString> {
        let Some(present) = &self.present_password else { return Ok(None) };
        let written = self.password.read(cx).value();
        if written == present.as_ref().map_or("", Token::as_str) {
            return Ok(None);
        }
        if written.is_empty() {
            return Ok(Some(None));
        }
        let password = Token::new(&written).ok_or("The password can't begin with one of the characters ! ~ # $, and can't begin or end with a space.")?;
        Ok(Some(Some(password)))
    }

    /// The change as written, or why it cannot be sent.
    fn request(&self, cx: &App) -> Result<Request, SharedString> {
        let roster = self.roster.read(cx).roster();
        if roster.my_session != Some(self.my_session) {
            return Err("The connection has ended since you opened this window.".into());
        }
        if !roster.channels.contains_key(&self.purpose.channel_id()) {
            return Err("This channel no longer exists.".into());
        }
        let name = self.name.read(cx).value().to_string();
        let new_parent = self.new_parent(cx);
        if new_parent.is_some_and(|parent| !roster.channels.contains_key(&parent)) {
            return Err("The channel to move it into no longer exists.".into());
        }
        if self.has_name() {
            check_name(roster, self.purpose, new_parent, &name)?;
        }
        let position = number::<i32>(&self.position.read(cx).value()).ok_or("The position has to be a whole number.")?;
        let max_users = number::<u32>(&self.max_users.read(cx).value()).ok_or("The maximum number of users has to be a whole number.")?;
        if let Some(too_long) = self.description.as_ref().and_then(|editor| editor.read(cx).too_long()) {
            return Err(too_long_text(too_long));
        }
        let description = self.new_description(cx);
        Ok(match self.purpose {
            Purpose::AddTo(parent) => {
                Request::Add(NewChannel { parent, name, description: description.unwrap_or_default(), position, max_users, temporary: self.temporary })
            }
            Purpose::Edit(_) => Request::Edit(ChannelEdit {
                parent: new_parent,
                name: (self.has_name() && name != self.original.name).then_some(name),
                description,
                position: (position != self.original.position).then_some(position),
                max_users: (max_users != self.original.max_users).then_some(max_users),
            }),
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting.is_some() {
            return;
        }
        let (Ok(request), Ok(password)) = (self.request(cx), self.new_password(cx)) else { return };
        let request = Some(request).filter(|request| !matches!(request, Request::Edit(edit) if edit.is_empty()));
        if request.is_none() && password.is_none() {
            return self.close(window, cx);
        }
        match (&request, self.purpose) {
            (Some(Request::Edit(edit)), Purpose::Edit(id)) => self.net.edit_channel(id, edit.clone()),
            (Some(Request::Edit(_)), Purpose::AddTo(_)) => return,
            (Some(Request::Add(channel)), _) => self.net.add_channel(channel.clone()),
            (None, _) => {}
        }
        if let Some(password) = &password {
            self.net.change_access_rules(self.purpose.channel_id(), RulesChange::Password(password.clone()));
        }
        let give_up = cx.spawn(async move |dialog, cx| {
            cx.background_executor().timer(ANSWER_TIME).await;
            // The dialog may have closed meanwhile.
            let _ = dialog.update(cx, |dialog, cx| dialog.fail("The server hasn't answered. Try again in a moment.".into(), cx));
        });
        self.failure = None;
        self.waiting = Some(Waiting { request, password, _give_up: give_up });
        cx.notify();
    }

    fn fail(&mut self, reason: SharedString, cx: &mut Context<Self>) {
        if self.waiting.take().is_some() {
            self.failure = Some(reason);
            cx.notify();
        }
    }

    fn on_news(&mut self, _: &Entity<RosterView>, news: &ChannelNews, window: &mut Window, cx: &mut Context<Self>) {
        match news {
            ChannelNews::Refused(reason) => self.fail(reason.clone(), cx),
            ChannelNews::Changed(state) => {
                let Some(waiting) = &mut self.waiting else { return };
                let done = match (&waiting.request, self.purpose) {
                    (Some(Request::Add(channel)), _) => channel.is_done_by(state),
                    (Some(Request::Edit(edit)), Purpose::Edit(id)) => state.channel_id == Some(id) && edit.is_done_by(state),
                    _ => false,
                };
                if done {
                    // If the password fails, only that is to be sent again: the server refuses a name that is there already.
                    if let Some(Request::Edit(edit)) = waiting.request.take() {
                        self.original.accept(edit);
                    }
                    self.close_if_done(window, cx);
                }
            }
        }
    }

    fn on_rules(&mut self, _: &Entity<RosterView>, AccessRulesArrived(answer): &AccessRulesArrived, window: &mut Window, cx: &mut Context<Self>) {
        let (rules, changed) = match answer {
            RulesAnswer::Present(rules) => (rules, false),
            RulesAnswer::Changed(rules) => (rules, true),
            // Only the editor of all the rules can be told so.
            RulesAnswer::ChangedByOthers(_) => return,
        };
        if self.purpose != Purpose::Edit(rules.channel_id) || self.roster.read(cx).roster().my_session != Some(self.my_session) {
            return;
        }
        if changed {
            self.password_changed(rules, window, cx);
        } else if self.present_password.is_none() {
            let present = rules.password().cloned();
            let text = SharedString::from(present.as_ref().map_or("", Token::as_str).to_string());
            self.password.update(cx, |field, cx| field.set_value(text, window, cx));
            self.present_password = Some(present);
        }
        cx.notify();
    }

    fn password_changed(&mut self, rules: &AccessRules, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.present_password.replace(rules.password().cloned()).flatten();
        // Also when the answer comes too late for `waiting`: the password counts now.
        if let Some(new) = rules.password() {
            let (net, new) = (self.net.clone(), new.clone());
            use_channel_password(old.as_ref(), &new, &net, cx);
        }
        let Some(wanted) = self.waiting.as_mut().and_then(|waiting| waiting.password.take()) else { return };
        if wanted.is_some() && wanted.as_ref() != rules.password() {
            return self.fail("The server hasn't accepted the password.".into(), cx);
        }
        self.close_if_done(window, cx);
    }

    fn close_if_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting.as_ref().is_some_and(|waiting| waiting.request.is_none() && waiting.password.is_none()) {
            self.close(window, cx);
        }
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn is_modified(&self, cx: &App) -> bool {
        let max_users = self.max_users.read(cx).value();
        self.name.read(cx).value() != self.original.name.as_str()
            || number(&self.position.read(cx).value()) != Some(self.original.position)
            || number(&max_users) != Some(self.original.max_users)
            || self.new_parent(cx).is_some()
            || self.new_description(cx).is_some()
            || !matches!(self.new_password(cx), Ok(None))
    }

    /// Asks before a change is lost.
    fn may_close(dialog: &Entity<Self>, window: &mut Window, cx: &mut App) -> bool {
        let modified = dialog.read(cx).is_modified(cx);
        if modified {
            let dialog = dialog.clone();
            confirm_discard(window, cx, "Discard your changes?", move |window, cx| dialog.update(cx, |dialog, cx| dialog.close(window, cx)));
        }
        !modified
    }

    /// A new channel has no rules yet that the password could join.
    fn password_field(&self, cx: &App) -> Option<impl IntoElement> {
        let Purpose::Edit(_) = self.purpose else { return None };
        let input = Input::new(&self.password).mask_toggle().disabled(self.present_password.is_none()).aria_label("Password");
        let effect = "Others need it to enter and speak. It is added to your access tokens too.";
        Some(field("Password", input).child(hint(effect, cx)))
    }

    fn temporary_choice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Purpose::AddTo(_) = self.purpose else { return None };
        let only = purpose_allows_only_temporary(self.purpose, self.roster.read(cx).roster());
        let checkbox = Checkbox::new("temporary").label("Temporary").checked(self.temporary || only).disabled(only).on_click(cx.listener(|dialog, checked: &bool, _, cx| {
            dialog.temporary = *checked;
            dialog.changed(cx);
        }));
        let effect = "You join it at once, and it disappears when the last user leaves.";
        Some(v_flex().gap_1().child(checkbox).child(hint(effect, cx)))
    }
}

/// How far a channel at `depth` in the tree is moved to the right in a list.
pub(crate) fn indent(depth: usize) -> Pixels {
    px(INDENT * depth.min(MAX_INDENTS) as f32)
}

/// A channel in the list of "Inside".
#[derive(Clone)]
struct Place {
    id: u32,
    name: SharedString,
    depth: usize,
}

impl SearchableListItem for Place {
    type Value = u32;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    /// Indented like the tree, because channels in different places can have the same name.
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div().pl(indent(self.depth)).child(self.name.clone())
    }

    fn value(&self) -> &u32 {
        &self.id
    }
}

fn places(roster: &Roster, channel_id: u32) -> Vec<Place> {
    let place = |(id, depth)| Place { id, name: SharedString::from(roster.channel_display_name(id).unwrap_or_default().to_string()), depth };
    roster.possible_parents(channel_id).into_iter().map(place).collect()
}

/// Whether `purpose` is to add a channel where the user may add temporary ones only.
fn purpose_allows_only_temporary(purpose: Purpose, roster: &Roster) -> bool {
    matches!(purpose, Purpose::AddTo(parent) if temporary_only(roster, parent))
}

/// The server refuses these names without saying what is wrong with them.
fn check_name(roster: &Roster, purpose: Purpose, new_parent: Option<u32>, name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        return Err("The channel needs a name.");
    }
    let (parent, itself) = match purpose {
        Purpose::AddTo(parent) => (Some(parent), None),
        Purpose::Edit(id) => (new_parent.or_else(|| roster.channels.get(&id)?.parent), Some(id)),
    };
    let taken = roster.channels.values().any(|other| other.parent == parent && Some(other.id) != itself && other.name == name);
    if taken { Err("There is already a channel with this name in the same place.") } else { Ok(()) }
}

/// The number in a field; an empty field is zero.
fn number<T: std::str::FromStr + Default>(text: &str) -> Option<T> {
    match text.trim() {
        "" => Some(T::default()),
        digits => digits.parse().ok(),
    }
}

pub(crate) fn hint(text: &'static str, cx: &App) -> impl IntoElement {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text)
}

pub(crate) fn field(label: &'static str, input: impl IntoElement) -> gpui::Div {
    v_flex().gap_1().child(div().text_sm().child(label)).child(input)
}

impl Render for ChannelDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let request = self.request(cx).and_then(|request| self.new_password(cx).map(|_| request));
        // An empty name is no mistake yet while the user has not come to it.
        let untouched = matches!(self.purpose, Purpose::AddTo(_)) && self.name.read(cx).value().is_empty();
        let can_save = request.is_ok() && self.description.is_some() && self.waiting.is_none();
        let problem = request.err().filter(|_| !untouched).or_else(|| self.failure.clone());
        let save = match self.purpose {
            Purpose::AddTo(_) => "Add",
            Purpose::Edit(_) => "Save",
        };
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .when(self.has_name(), |el| el.child(field("Name", Input::new(&self.name).aria_label("Name"))))
            .children(self.inside.as_ref().map(|inside| {
                field("Inside", Select::new(inside).accessibility_label("Inside").search_placeholder("Search channels"))
            }))
            .child(field(
                "Description",
                match &self.description {
                    Some(editor) => editor.clone().into_any_element(),
                    None => h_flex().gap_1p5().items_center().text_color(muted).child(Spinner::new().small()).child("Loading…").into_any_element(),
                },
            ))
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(
                        field("Position", Input::new(&self.position).aria_label("Position"))
                            .flex_1()
                            .min_w_0()
                            .child(hint("Lower numbers come first.", cx)),
                    )
                    .child(
                        field("Maximum users", Input::new(&self.max_users).aria_label("Maximum users"))
                            .flex_1()
                            .min_w_0(),
                    ),
            )
            .children(self.password_field(cx))
            .children(self.temporary_choice(cx))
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
                        Button::new("save")
                            .primary()
                            .label(save)
                            .loading(self.waiting.is_some())
                            .disabled(!can_save)
                            .on_click(cx.listener(|dialog, _, window, cx| dialog.save(window, cx))),
                    ),
            )
    }
}

/// Asks before a channel is removed, and says what goes with it.
pub(crate) fn open_remove_dialog(window: &mut Window, cx: &mut App, channel_id: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>) {
    let state = roster.read(cx).roster();
    let (Some(my_session), Some(name)) = (state.my_session, state.channel_display_name(channel_id)) else { return };
    let title = SharedString::from(format!("Remove {name}?"));
    window.open_alert_dialog(cx, move |alert, _window, cx| {
        let (net, roster) = (net.clone(), roster.clone());
        // Read each time, because people come and go while the question is open.
        let (channels, users) = roster.read(cx).roster().contents_of(channel_id);
        alert
            .title(title.clone())
            .description(removal_text(channels, users))
            .button_props(DialogButtonProps::default().ok_text("Remove").ok_variant(ButtonVariant::Danger).show_cancel(true))
            .on_ok(move |_, _window, cx| {
                // In another connection the same number is another channel.
                if roster.read(cx).roster().my_session == Some(my_session) {
                    net.remove_channel(channel_id);
                }
                true
            })
    });
}

fn removal_text(channels: usize, users: usize) -> String {
    let channels = match channels {
        0 => String::new(),
        1 => "Its sub-channel is removed too. ".to_string(),
        count => format!("Its {count} sub-channels are removed too. "),
    };
    let users = match users {
        0 => "",
        1 => "The user in it is moved to the channel above. ",
        _ => "The users in it are moved to the channel above. ",
    };
    format!("{channels}{users}This can't be undone.")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::{Acl, ChannelState, UserState};
    use mumble_client::permissions::Permissions;

    use super::*;
    use crate::net::VoiceOptions;

    fn channel(id: u32, name: &str) -> ChannelState {
        ChannelState { channel_id: Some(id), parent: (id != 0).then_some(0), name: Some(name.into()), ..Default::default() }
    }

    type Made = (Entity<ChannelDialog>, Entity<RosterView>);

    /// A dialog over a server with the channels Root, Lobby (1, with an announced description) and Music (2).
    fn dialog(cx: &mut gpui::TestAppContext, purpose: Purpose) -> (Entity<ChannelDialog>, Entity<RosterView>, &mut gpui::VisualTestContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let net = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let made: Rc<RefCell<Option<Made>>> = Rc::default();
        let (_root, cx) = {
            let made = made.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _| {
                    let state = view.roster_mut();
                    state.my_session = Some(1);
                    state.apply_channel_state(&channel(0, "Root"));
                    state.apply_channel_state(&ChannelState { description_hash: Some(vec![1; 20]), position: Some(4), ..channel(1, "Lobby") });
                    state.apply_channel_state(&channel(2, "Music"));
                    state.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), channel_id: Some(0), ..Default::default() });
                    state.apply_permissions(0, Permissions::WRITE);
                    state.apply_permissions(2, Permissions::MAKE_TEMP_CHANNEL);
                });
                let dialog = cx.new(|cx| ChannelDialog::new(purpose, 1, roster.clone(), net.clone(), window, cx));
                *made.borrow_mut() = Some((dialog.clone(), roster));
                Root::new(dialog, window, cx)
            })
        };
        let (dialog, roster) = made.borrow_mut().take().expect("the window was opened");
        (dialog, roster, cx)
    }

    fn type_name(dialog: &Entity<ChannelDialog>, name: &str, cx: &mut gpui::VisualTestContext) {
        dialog.update_in(cx, |dialog, window, cx| dialog.name.update(cx, |field, cx| field.set_value(name.to_string(), window, cx)));
    }

    fn requested(dialog: &Entity<ChannelDialog>, cx: &mut gpui::VisualTestContext) -> Result<ChannelEdit, String> {
        dialog.read_with(cx, |dialog, cx| match dialog.request(cx) {
            Ok(Request::Edit(edit)) => Ok(edit),
            Ok(Request::Add(channel)) => panic!("not an edit: {channel:?}"),
            Err(problem) => Err(problem.to_string()),
        })
    }

    #[gpui::test]
    async fn only_what_changed_is_sent(cx: &mut gpui::TestAppContext) {
        let (dialog, _, cx) = dialog(cx, Purpose::Edit(1));
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit::default()));
        type_name(&dialog, "Hall", cx);
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit { name: Some("Hall".into()), ..Default::default() }));
        type_name(&dialog, "Music", cx);
        assert!(requested(&dialog, cx).is_err(), "a sibling has this name");
        type_name(&dialog, " ", cx);
        assert!(requested(&dialog, cx).is_err());
        type_name(&dialog, "Lobby", cx);
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit::default()), "its own name is not taken");
        dialog.update_in(cx, |dialog, window, cx| dialog.position.update(cx, |field, cx| field.set_value("4.5", window, cx)));
        assert!(requested(&dialog, cx).is_err());
        dialog.update_in(cx, |dialog, window, cx| dialog.position.update(cx, |field, cx| field.set_value("-2", window, cx)));
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit { position: Some(-2), ..Default::default() }));
    }

    #[gpui::test]
    async fn a_channel_moves_where_its_name_is_free(cx: &mut gpui::TestAppContext) {
        let (dialog, roster, cx) = dialog(cx, Purpose::Edit(1));
        let choose = |id: u32, cx: &mut gpui::VisualTestContext| {
            dialog.update_in(cx, |dialog, window, cx| {
                dialog.inside.as_ref().expect("it is not the root").update(cx, |inside, cx| inside.set_selected_value(&id, window, cx));
            });
        };
        choose(2, cx);
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit { parent: Some(2), ..Default::default() }));
        dialog.read_with(cx, |dialog, cx| assert!(dialog.is_modified(cx)));
        roster.update(cx, |view, _| view.roster_mut().apply_channel_state(&ChannelState { parent: Some(2), ..channel(3, "Lobby") }));
        assert!(requested(&dialog, cx).is_err(), "Music has a Lobby");
        choose(0, cx);
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit::default()));
    }

    #[gpui::test]
    async fn the_root_has_no_name_to_change(cx: &mut gpui::TestAppContext) {
        let (dialog, _, cx) = dialog(cx, Purpose::Edit(0));
        type_name(&dialog, "Other", cx);
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit::default()));
    }

    #[gpui::test]
    async fn a_description_is_edited_once_it_has_arrived(cx: &mut gpui::TestAppContext) {
        let (dialog, roster, cx) = dialog(cx, Purpose::Edit(1));
        dialog.read_with(cx, |dialog, _| assert!(dialog.description.is_none()));
        roster.update(cx, |view, cx| view.apply_channel_state(ChannelState { channel_id: Some(1), description: Some("<b>old</b>".into()), ..Default::default() }, cx));
        cx.run_until_parked();
        dialog.read_with(cx, |dialog, cx| assert_eq!(dialog.description.as_ref().map(|editor| editor.read(cx).html().to_string()).as_deref(), Some("<b>old</b>")));
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit::default()));
    }

    #[gpui::test]
    async fn a_refusal_or_silence_keeps_the_dialog_and_says_why(cx: &mut gpui::TestAppContext) {
        let (dialog, roster, cx) = dialog(cx, Purpose::AddTo(0));
        type_name(&dialog, "Hall", cx);
        let state = |cx: &mut gpui::VisualTestContext| dialog.read_with(cx, |dialog, _| (dialog.waiting.is_some(), dialog.failure.clone()));
        dialog.update_in(cx, |dialog, window, cx| dialog.save(window, cx));
        assert_eq!(state(cx), (true, None));
        roster.update(cx, |_, cx| cx.emit(ChannelNews::Refused("no".into())));
        assert_eq!(state(cx), (false, Some("no".into())));

        dialog.update_in(cx, |dialog, window, cx| dialog.save(window, cx));
        assert_eq!(state(cx), (true, None));
        cx.executor().advance_clock(ANSWER_TIME);
        cx.run_until_parked();
        let (waiting, failure) = state(cx);
        assert!(!waiting && failure.is_some());
        dialog.read_with(cx, |dialog, cx| assert_eq!(dialog.name.read(cx).value(), "Hall"));

        // The refusal of something else is not about this dialog.
        dialog.update(cx, |dialog, cx| dialog.changed(cx));
        roster.update(cx, |_, cx| cx.emit(ChannelNews::Refused("no".into())));
        assert_eq!(state(cx), (false, None));
    }

    fn rules_with(password: Option<&str>) -> AccessRules {
        let mut rules = AccessRules::from(Acl { channel_id: 1, ..Default::default() });
        rules.set_password(password.and_then(Token::new));
        rules
    }

    fn write_password(dialog: &Entity<ChannelDialog>, password: &str, cx: &mut gpui::VisualTestContext) {
        dialog.update_in(cx, |dialog, window, cx| dialog.password.update(cx, |field, cx| field.set_value(password.to_string(), window, cx)));
    }

    #[gpui::test]
    async fn a_password_is_changed_once_it_has_arrived(cx: &mut gpui::TestAppContext) {
        let (dialog, roster, cx) = dialog(cx, Purpose::Edit(1));
        let answer = |answer: RulesAnswer, cx: &mut gpui::VisualTestContext| roster.update(cx, |_, cx| cx.emit(AccessRulesArrived(answer)));
        let changed = |cx: &mut gpui::VisualTestContext| dialog.read_with(cx, |dialog, cx| dialog.new_password(cx));
        write_password(&dialog, "too early", cx);
        assert_eq!(changed(cx), Ok(None));

        answer(RulesAnswer::Present(rules_with(Some("old"))), cx);
        dialog.read_with(cx, |dialog, cx| assert_eq!(dialog.password.read(cx).value(), "old"));
        assert_eq!(changed(cx), Ok(None));
        write_password(&dialog, "", cx);
        assert_eq!(changed(cx), Ok(Some(None)));
        write_password(&dialog, "#word", cx);
        assert!(changed(cx).is_err());
        write_password(&dialog, "new", cx);
        assert_eq!(changed(cx), Ok(Some(Token::new("new"))));
        dialog.read_with(cx, |dialog, cx| assert!(dialog.is_modified(cx)));

        // The server made the other change, but kept the old password.
        type_name(&dialog, "Hall", cx);
        dialog.update_in(cx, |dialog, window, cx| dialog.save(window, cx));
        let renamed = ChannelState { channel_id: Some(1), name: Some("Hall".into()), ..Default::default() };
        roster.update(cx, |_, cx| cx.emit(ChannelNews::Changed(Box::new(renamed))));
        dialog.read_with(cx, |dialog, _| assert!(dialog.waiting.is_some(), "the password is not there yet"));
        answer(RulesAnswer::Changed(rules_with(Some("old"))), cx);
        dialog.read_with(cx, |dialog, _| assert!(dialog.waiting.is_none() && dialog.failure.is_some()));
        assert_eq!(requested(&dialog, cx), Ok(ChannelEdit::default()), "the name is not sent again");
        assert_eq!(changed(cx), Ok(Some(Token::new("new"))));
    }

    #[gpui::test]
    async fn whoever_may_add_temporary_channels_only_adds_those(cx: &mut gpui::TestAppContext) {
        let (dialog, roster, cx) = dialog(cx, Purpose::AddTo(2));
        type_name(&dialog, "Hall", cx);
        dialog.read_with(cx, |dialog, cx| assert!(matches!(dialog.request(cx), Ok(Request::Add(NewChannel { temporary: true, parent: 2, .. })))));
        roster.update(cx, |view, cx| {
            view.roster_mut().my_session = Some(9);
            cx.notify();
        });
        dialog.read_with(cx, |dialog, cx| assert!(dialog.request(cx).is_err(), "another connection"));
    }

    #[test]
    fn the_question_says_what_goes_with_the_channel() {
        assert_eq!(removal_text(0, 0), "This can't be undone.");
        assert_eq!(removal_text(1, 1), "Its sub-channel is removed too. The user in it is moved to the channel above. This can't be undone.");
        assert_eq!(removal_text(3, 0), "Its 3 sub-channels are removed too. This can't be undone.");
    }
}
