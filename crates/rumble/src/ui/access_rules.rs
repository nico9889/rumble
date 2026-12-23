//! "Access rules…": who may do what in a channel, and the channel's groups (`planning/WP-R13-access-rules.md`).
//!
//! All is saved together: applied one by one, the rules would open or close the channel halfway.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, size, AnyElement, App, Bounds, Context, Entity, Hsla, SharedString, Subscription, Task, Window, WindowBounds,
    WindowDecorations, WindowOptions,
};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::spinner::Spinner;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, IndexPath, Root, Selectable, Sizable, TitleBar, WindowExt};
use mumble_client::permissions::Permissions;

use crate::net::{Access, AccessRules, Group, NetworkBridge, Rule, RulesAnswer, RulesChange, Subject, Token};
use crate::ui::roster::{AccessRulesArrived, ChannelNews, RegisteredNamesArrived};
use crate::ui::roster_menu::ROOT_CHANNEL;
use crate::ui::single_window::SingleWindow;
use crate::ui::{colors, confirm_discard, RosterView};

const LIST_WIDTH: f32 = 240.0;
/// The server drops some messages without a word when they come too quickly.
const ANSWER_TIME: Duration = Duration::from_secs(5);
/// How long a name has to stay as it is before the server is asked for it.
const TYPING_PAUSE: Duration = Duration::from_millis(400);

/// A permission, its name, and what it lets one do.
type Description = (Permissions, &'static str, &'static str);

const IN_CHANNEL: [Description; 12] = [
    (Permissions::TRAVERSE, "Look into", "Without it, the channel and all the channels below are closed."),
    (Permissions::ENTER, "Enter", "Join the channel."),
    (Permissions::SPEAK, "Speak", "Without it, users are muted while they are in the channel."),
    (Permissions::WHISPER, "Whisper", "Speak to the channel from outside."),
    (Permissions::TEXT_MESSAGE, "Send messages", "Write to the channel and to the users in it."),
    (Permissions::LISTEN, "Listen", "Hear the channel without joining it."),
    (Permissions::WRITE, "Change the channel", "Edit or remove it, and change these rules. It brings all the rest, except speaking and whispering."),
    (Permissions::MUTE_DEAFEN, "Mute and deafen", "Mute and deafen other users."),
    (Permissions::MOVE, "Move users", "Bring users in, even those who may not enter."),
    (Permissions::MAKE_CHANNEL, "Add channels", "Add channels inside this one."),
    (Permissions::MAKE_TEMP_CHANNEL, "Add temporary channels", "Add channels that disappear when the last user leaves."),
    (Permissions::LINK_CHANNEL, "Link channels", "Let linked channels hear each other. It is needed in both of them."),
];

/// These count only in the root, in rules that apply to the root itself.
const ON_SERVER: [Description; 5] = [
    (Permissions::KICK, "Kick", "Disconnect users from the server."),
    (Permissions::BAN, "Ban", "Keep users out of the server."),
    (Permissions::REGISTER, "Register users", "Register other users, and remove their registration."),
    (Permissions::SELF_REGISTER, "Register themselves", "Register with their own certificate."),
    (Permissions::RESET_USER_CONTENT, "Remove content", "Remove the comments and avatars of other users."),
];

type RulesWindow = SingleWindow<RulesEditor, Root>;

/// Opens the rules of the channel in the window for them, in place of those of another channel.
pub(crate) fn open_access_rules(channel_id: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>, cx: &mut App) {
    let Some(my_session) = roster.read(cx).roster().my_session else { return };
    let open = move |cx: &mut App| open_window(channel_id, my_session, roster.clone(), net.clone(), cx);
    let waiting = open.clone();
    let is_open = RulesWindow::update_open(cx, |root, window, cx| {
        window.activate_window();
        let Ok(editor) = root.view().clone().downcast::<RulesEditor>() else { return };
        // Not from inside the update of the window's `Root`, which shows the question.
        window.defer(cx, move |window, cx| {
            let present = editor.read(cx);
            if present.channel_id == channel_id && present.my_session == my_session {
                return;
            }
            let replace = move |window: &mut Window, cx: &mut App| {
                window.remove_window();
                waiting(cx);
            };
            RulesEditor::when_unchanged(&editor, window, cx, replace);
        });
    });
    if !is_open {
        open(cx);
    }
}

fn open_window(channel_id: u32, my_session: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(860.0), px(640.0)), cx);
    let options = WindowOptions {
        app_id: Some(crate::app_identity::identifier()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(680.0), px(440.0))),
        titlebar: Some(TitleBar::title_bar_options()),
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    };
    RulesWindow::open(cx, options, move |window, cx| {
        let editor = cx.new(|cx| RulesEditor::new(channel_id, my_session, roster, net, window, cx));
        window.set_window_title(&editor.read(cx).title);
        window.on_window_should_close(cx, {
            let editor = editor.clone();
            move |window, cx| {
                RulesEditor::when_unchanged(&editor, window, cx, |window, _| window.remove_window());
                false
            }
        });
        cx.new(|cx| Root::new(editor, window, cx))
    });
}

/// What the user can choose a rule to be for. The last four are completed in a second field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Everyone,
    Registered,
    InChannel,
    InSubChannels,
    Group,
    User,
    Token,
    Other,
}

impl Choice {
    fn of(subject: &Subject) -> Self {
        match subject {
            Subject::Everyone => Self::Everyone,
            Subject::Registered => Self::Registered,
            Subject::InChannel => Self::InChannel,
            Subject::InSubChannels => Self::InSubChannels,
            Subject::Group(_) => Self::Group,
            Subject::User(_) => Self::User,
            Subject::Token(_) => Self::Token,
            Subject::Other(_) => Self::Other,
        }
    }

    fn title(&self) -> SharedString {
        match self {
            Self::Everyone => "Everyone".into(),
            Self::Registered => "Registered users".into(),
            Self::InChannel => "Users in the channel".into(),
            Self::InSubChannels => "Users in the sub-channels".into(),
            Self::Group => "A group".into(),
            Self::User => "A user".into(),
            Self::Token => "Who has an access token".into(),
            Self::Other => "Other".into(),
        }
    }

    /// The whole answer, if no second field has to complete it.
    fn subject(&self) -> Option<Subject> {
        Some(match self {
            Self::Everyone => Subject::Everyone,
            Self::Registered => Subject::Registered,
            Self::InChannel => Subject::InChannel,
            Self::InSubChannels => Subject::InSubChannels,
            Self::Group | Self::User | Self::Token | Self::Other => return None,
        })
    }
}

impl SearchableListItem for Choice {
    type Value = Self;

    fn title(&self) -> SharedString {
        Self::title(self)
    }

    fn value(&self) -> &Self {
        self
    }
}

/// Who a rule is for, while what the user wrote does not say so yet.
struct Draft {
    choice: Choice,
    text: SharedString,
    /// The server knows nobody with this name.
    is_unknown: bool,
}

impl Draft {
    fn problem(&self) -> SharedString {
        match self.choice {
            Choice::Group => "Choose a group.",
            Choice::User if self.text.is_empty() => "Write the name of a registered user.",
            Choice::User if self.is_unknown => return format!("There is no registered user called {}.", self.text).into(),
            Choice::User => "Looking for this user…",
            Choice::Token if self.text.is_empty() => "Write the access token.",
            Choice::Token => "An access token can't begin with one of the characters ! ~ # $, and can't begin or end with a space.",
            _ => "Write who the rule is for.",
        }
        .into()
    }
}

struct Row {
    /// Stays with the rule when it moves.
    key: usize,
    rule: Rule,
    draft: Option<Draft>,
}

/// The fields that say who the selected rule is for.
struct WhoFields {
    choice: Entity<SelectState<SearchableVec<Choice>>>,
    /// The groups to choose from, for [`Choice::Group`].
    group: Entity<SelectState<SearchableVec<SharedString>>>,
    text: Entity<InputState>,
    _subscriptions: [Subscription; 3],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Rules,
    Groups,
}

/// What the server has not answered yet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    ForRules,
    ForChange,
}

#[derive(Clone, Copy)]
enum Direction {
    Up,
    Down,
}

pub(super) struct RulesEditor {
    title: SharedString,
    channel_id: u32,
    /// The connection the editor was opened in.
    my_session: u32,
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    /// The rules as the server had them. `None` until they have arrived.
    known: Option<AccessRules>,
    inherits: bool,
    /// First those of the channels above, as the server sends them.
    rows: Vec<Row>,
    pub(super) groups: Vec<Group>,
    next_key: usize,
    /// Registered users by number, as far as the server has named them.
    names: BTreeMap<u32, SharedString>,
    section: Section,
    selected: Option<usize>,
    who: Option<WhoFields>,
    pub(super) selected_group: Option<String>,
    pub(super) new_group: Entity<InputState>,
    pub(super) new_member: Entity<InputState>,
    /// The group and the name of who is to join it, once the server has told the number.
    pub(super) wanted_member: Option<(String, SharedString)>,
    pub(super) group_problem: Option<SharedString>,
    lookup: Option<Task<()>>,
    /// The task ends the waiting.
    waiting: Option<(Asked, Task<()>)>,
    failure: Option<SharedString>,
    /// What the server has, if somebody else changed it meanwhile.
    changed_by_others: Option<AccessRules>,
    _subscriptions: Vec<Subscription>,
}

impl RulesEditor {
    fn new(channel_id: u32, my_session: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = roster.read(cx).roster();
        let title = format!("Access rules of {}", state.channel_display_name(channel_id).unwrap_or("the channel")).into();
        let users = state.users.values();
        let names = users.filter_map(|user| Some((user.user_id?, SharedString::from(user.name.clone())))).collect();
        let new_group = cx.new(|cx| InputState::new(window, cx).placeholder("New group"));
        let new_member = cx.new(|cx| InputState::new(window, cx).placeholder("Registered user"));
        let subscriptions = vec![
            cx.subscribe_in(&roster, window, Self::on_answer),
            cx.subscribe_in(&roster, window, Self::on_names),
            cx.subscribe(&roster, |editor, _, news: &ChannelNews, cx| {
                if let ChannelNews::Refused(reason) = news {
                    editor.fail(reason.clone(), cx);
                }
            }),
            cx.subscribe_in(&new_group, window, |editor, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => editor.add_group(window, cx),
                InputEvent::Change => editor.clear_group_problem(cx),
                InputEvent::Focus | InputEvent::Blur => {}
            }),
            cx.subscribe_in(&new_member, window, |editor, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => editor.add_member(window, cx),
                InputEvent::Change => editor.clear_group_problem(cx),
                InputEvent::Focus | InputEvent::Blur => {}
            }),
        ];
        net.request_access_rules(channel_id);
        Self {
            title,
            channel_id,
            my_session,
            roster,
            net,
            known: None,
            inherits: true,
            rows: Vec::new(),
            groups: Vec::new(),
            next_key: 0,
            names,
            section: Section::Rules,
            selected: None,
            who: None,
            selected_group: None,
            new_group,
            new_member,
            wanted_member: None,
            group_problem: None,
            lookup: None,
            waiting: Some((Asked::ForRules, Self::give_up_later(cx))),
            failure: None,
            changed_by_others: None,
            _subscriptions: subscriptions,
        }
    }

    fn give_up_later(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |editor, cx| {
            cx.background_executor().timer(ANSWER_TIME).await;
            // The dialog may have closed meanwhile.
            let _ = editor.update(cx, |editor, cx| editor.fail("The server hasn't answered. Try again in a moment.".into(), cx));
        })
    }

    fn fail(&mut self, reason: SharedString, cx: &mut Context<Self>) {
        if self.waiting.take().is_some() {
            self.failure = Some(reason);
            cx.notify();
        }
    }

    fn load(&mut self, rules: AccessRules, window: &mut Window, cx: &mut Context<Self>) {
        self.inherits = rules.inherits;
        self.rows = rules.rules.iter().zip(self.next_key..).map(|(rule, key)| Row { key, rule: rule.clone(), draft: None }).collect();
        self.next_key += self.rows.len();
        self.groups = rules.groups.clone();
        if !self.groups.iter().any(|group| Some(&group.name) == self.selected_group.as_ref()) {
            self.selected_group = self.groups.first().map(|group| group.name.clone());
        }
        self.known = Some(rules);
        self.changed_by_others = None;
        let first = self.visible_rows().find(|row| !row.rule.inherited).or(self.visible_rows().next()).map(|row| row.key);
        self.select(first, window, cx);
    }

    fn on_answer(&mut self, _: &Entity<RosterView>, AccessRulesArrived(answer): &AccessRulesArrived, window: &mut Window, cx: &mut Context<Self>) {
        let (RulesAnswer::Present(rules) | RulesAnswer::Changed(rules) | RulesAnswer::ChangedByOthers(rules)) = answer;
        if rules.channel_id != self.channel_id || !self.is_connected(cx) {
            return;
        }
        match (answer, &self.waiting) {
            (RulesAnswer::Present(rules), _) if self.known.is_none() => {
                self.waiting = None;
                self.failure = None;
                self.load(rules.clone(), window, cx);
            }
            (RulesAnswer::Changed(rules), Some((Asked::ForChange, _))) => {
                self.waiting = None;
                if rules.include(&self.edited()) {
                    return self.close(window, cx);
                }
                self.load(rules.clone(), window, cx);
                self.failure = Some("The server hasn't accepted everything. These are the rules it has now.".into());
            }
            // The answer comes too late to close the window, but these are not the changes of somebody else.
            (RulesAnswer::Changed(rules), None) => self.known = Some(rules.clone()),
            (RulesAnswer::ChangedByOthers(rules), Some((Asked::ForChange, _))) => {
                self.waiting = None;
                self.changed_by_others = Some(rules.clone());
            }
            _ => {}
        }
        cx.notify();
    }

    fn on_names(&mut self, _: &Entity<RosterView>, RegisteredNamesArrived(names): &RegisteredNamesArrived, window: &mut Window, cx: &mut Context<Self>) {
        self.names.extend(names.iter().map(|(id, name)| (*id, SharedString::from(name.clone()))));
        for index in 0..self.rows.len() {
            let Some(draft) = self.rows[index].draft.as_ref().filter(|draft| draft.choice == Choice::User) else { continue };
            let found = self.user_called(&draft.text);
            let row = &mut self.rows[index];
            match (found, &mut row.draft) {
                (Some(id), draft) => {
                    row.rule.subject = Subject::User(id);
                    *draft = None;
                }
                // The names that come with the rules can say so too early. The answer about this one corrects it.
                (None, Some(draft)) => draft.is_unknown = true,
                (None, None) => {}
            }
        }
        self.member_named(window, cx);
        cx.notify();
    }

    pub(super) fn user_called(&self, name: &str) -> Option<u32> {
        let name = name.trim().to_lowercase();
        self.names.iter().find(|(_, known)| known.to_lowercase() == name).map(|(id, _)| *id)
    }

    pub(super) fn user_name(&self, id: u32) -> SharedString {
        self.names.get(&id).cloned().unwrap_or_else(|| format!("User number {id}").into())
    }

    pub(super) fn find_user(&self, name: &str) {
        self.net.find_registered_user(name.trim().to_string());
    }

    fn is_connected(&self, cx: &App) -> bool {
        self.roster.read(cx).roster().my_session == Some(self.my_session)
    }

    pub(super) fn is_root(&self) -> bool {
        self.channel_id == ROOT_CHANNEL
    }

    /// Those that count: a channel can do without the rules of the channels above.
    fn visible_rows(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|row| self.inherits || !row.rule.inherited)
    }

    fn selected_row(&self) -> Option<&Row> {
        self.visible_rows().find(|row| Some(row.key) == self.selected)
    }

    /// The selected rule, if it can be changed here.
    fn selected_mut(&mut self) -> Option<&mut Row> {
        let selected = self.selected?;
        self.rows.iter_mut().find(|row| row.key == selected && !row.rule.inherited)
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Rule)) {
        if let Some(row) = self.selected_mut() {
            change(&mut row.rule);
        }
        self.changed(cx);
    }

    pub(super) fn changed(&mut self, cx: &mut Context<Self>) {
        self.failure = None;
        cx.notify();
    }

    fn edited(&self) -> AccessRules {
        AccessRules {
            channel_id: self.channel_id,
            inherits: self.inherits,
            rules: self.rows.iter().map(|row| row.rule.clone()).collect(),
            groups: self.groups.clone(),
        }
    }

    fn is_modified(&self) -> bool {
        self.rows.iter().any(|row| row.draft.is_some()) || self.known.as_ref().is_some_and(|known| !known.is_same_change(&self.edited()))
    }

    /// Why the rules cannot be saved as they are.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        if !self.is_connected(cx) {
            return Some("The connection has ended since you opened this window.".into());
        }
        if !self.roster.read(cx).roster().channels.contains_key(&self.channel_id) {
            return Some("This channel no longer exists.".into());
        }
        self.rows.iter().find_map(|row| row.draft.as_ref()).map(Draft::problem)
    }

    /// Selects a rule, and fills the fields that say who it is for.
    fn select(&mut self, key: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = key;
        self.who = self.selected_row().map(|row| {
            match &row.draft {
                Some(draft) => (draft.choice, draft.text.clone()),
                None => (Choice::of(&row.rule.subject), self.subject_text(&row.rule.subject)),
            }
        }).map(|(chosen, text)| {
            let choices = vec![
                Choice::Everyone,
                Choice::Registered,
                Choice::InChannel,
                Choice::InSubChannels,
                Choice::Group,
                Choice::User,
                Choice::Token,
                Choice::Other,
            ];
            let at = choices.iter().position(|choice| *choice == chosen).map(|row| IndexPath::default().row(row));
            let choice = cx.new(|cx| SelectState::new(SearchableVec::new(choices), at, window, cx).searchable(true));
            let mut groups: Vec<SharedString> = self.groups.iter().map(|group| group.name.clone().into()).collect();
            // The rule can name a group that is gone.
            if chosen == Choice::Group && !text.is_empty() && !groups.contains(&text) {
                groups.push(text.clone());
            }
            let at = groups.iter().position(|group| chosen == Choice::Group && *group == text).map(|row| IndexPath::default().row(row));
            let group = cx.new(|cx| SelectState::new(SearchableVec::new(groups), at, window, cx).searchable(true));
            let text = cx.new(|cx| InputState::new(window, cx).default_value(text));
            let subscriptions = [
                cx.subscribe_in(&choice, window, |editor, _, event: &SelectEvent<SearchableVec<Choice>>, window, cx| {
                    let SelectEvent::Confirm(chosen) = event;
                    if let Some(chosen) = *chosen {
                        editor.choose(chosen, window, cx);
                    }
                }),
                cx.subscribe(&group, |editor, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                    let SelectEvent::Confirm(chosen) = event;
                    if let Some(name) = chosen {
                        editor.choose_group(name, cx);
                    }
                }),
                cx.subscribe(&text, |editor, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        editor.on_who_text(cx);
                    }
                }),
            ];
            WhoFields { choice, group, text, _subscriptions: subscriptions }
        });
        cx.notify();
    }

    fn subject_text(&self, subject: &Subject) -> SharedString {
        match subject {
            Subject::Group(name) => SharedString::from(name.clone()),
            Subject::User(id) => self.user_name(*id),
            Subject::Token(token) => SharedString::from(token.as_str().to_string()),
            Subject::Other(text) => SharedString::from(text.clone()),
            _ => SharedString::default(),
        }
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_mut() else { return };
        match choice.subject() {
            Some(subject) => {
                row.rule.subject = subject;
                row.draft = None;
            }
            None => {
                row.draft = Some(Draft { choice, text: SharedString::default(), is_unknown: false });
                match &self.who {
                    Some(who) if choice == Choice::Group => who.group.update(cx, |group, cx| {
                        group.set_selected_index(None, window, cx);
                        group.focus(window, cx);
                    }),
                    Some(who) => who.text.update(cx, |text, cx| {
                        text.set_value("", window, cx);
                        text.focus(window, cx);
                    }),
                    None => {}
                }
            }
        }
        self.changed(cx);
    }

    fn choose_group(&mut self, name: &SharedString, cx: &mut Context<Self>) {
        let Some(row) = self.selected_mut() else { return };
        row.rule.subject = Subject::Group(name.to_string());
        row.draft = None;
        self.changed(cx);
    }

    fn on_who_text(&mut self, cx: &mut Context<Self>) {
        let Some(who) = &self.who else { return };
        let text = who.text.read(cx).value();
        let Some(choice) = who.choice.read(cx).selected_value().copied() else { return };
        let subject = match choice {
            Choice::User => self.user_called(&text).map(Subject::User),
            Choice::Token => Token::new(&text).map(Subject::Token),
            Choice::Other => (!text.trim().is_empty()).then(|| Subject::parse(text.trim())),
            // These need no text.
            _ => return,
        };
        self.lookup = None;
        if subject.is_none() && choice == Choice::User && !text.trim().is_empty() {
            let name = text.clone();
            self.lookup = Some(cx.spawn(async move |editor, cx| {
                cx.background_executor().timer(TYPING_PAUSE).await;
                // The dialog may have closed meanwhile.
                let _ = editor.update(cx, |editor, _| editor.find_user(&name));
            }));
        }
        let Some(row) = self.selected_mut() else { return };
        match subject {
            Some(subject) => {
                row.rule.subject = subject;
                row.draft = None;
            }
            None => row.draft = Some(Draft { choice, text, is_unknown: false }),
        }
        self.changed(cx);
    }

    fn add_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.next_key;
        self.next_key += 1;
        // The last one wins, so a new one counts at once.
        self.rows.push(Row { key, rule: Rule::new(Subject::Everyone), draft: None });
        self.select(Some(key), window, cx);
        self.changed(cx);
    }

    fn own_index(&self) -> Option<usize> {
        self.rows.iter().position(|row| Some(row.key) == self.selected && !row.rule.inherited)
    }

    fn remove_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.own_index() else { return };
        self.rows.remove(index);
        let next = self.rows.get(index).or(index.checked_sub(1).and_then(|above| self.rows.get(above)));
        let next = next.filter(|row| self.inherits || !row.rule.inherited).map(|row| row.key);
        self.select(next, window, cx);
        self.changed(cx);
    }

    /// The place next to the selected rule, if it can move there: those of the channels above stay first.
    fn neighbour(&self, direction: Direction) -> Option<(usize, usize)> {
        let index = self.own_index()?;
        let other = match direction {
            Direction::Up => index.checked_sub(1)?,
            Direction::Down => index + 1,
        };
        self.rows.get(other).filter(|row| !row.rule.inherited).map(|_| (index, other))
    }

    fn move_rule(&mut self, direction: Direction, cx: &mut Context<Self>) {
        if let Some((index, other)) = self.neighbour(direction) {
            self.rows.swap(index, other);
            self.changed(cx);
        }
    }

    fn set_inherits(&mut self, inherits: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.inherits = inherits;
        if self.selected_row().is_none() {
            let first = self.visible_rows().next().map(|row| row.key);
            self.select(first, window, cx);
        }
        self.changed(cx);
    }

    fn open_section(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.section = section;
        // The groups to choose from may have changed.
        self.select(self.selected, window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting.is_some() || self.problem(cx).is_some() {
            return;
        }
        let Some(known) = self.known.clone() else { return };
        let new = self.edited();
        if known.is_same_change(&new) {
            return self.close(window, cx);
        }
        self.net.change_access_rules(self.channel_id, RulesChange::Replace { known, new });
        self.failure = None;
        self.waiting = Some((Asked::ForChange, Self::give_up_later(cx)));
        cx.notify();
    }

    /// Saves although somebody else changed the rules.
    fn replace_others(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(present) = self.changed_by_others.take() {
            self.known = Some(present);
            self.save(window, cx);
            cx.notify();
        }
    }

    fn load_others(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(present) = self.changed_by_others.take() {
            self.load(present, window, cx);
        }
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        // Not from inside this update, whose caller may still use the window.
        window.defer(cx, |window, _| window.remove_window());
    }

    /// Runs `then` at once if nothing would be lost, else after the user has agreed to that.
    fn when_unchanged(editor: &Entity<Self>, window: &mut Window, cx: &mut App, then: impl Fn(&mut Window, &mut App) + 'static) {
        if !editor.read(cx).is_modified() {
            then(window, cx);
        } else if !window.has_active_dialog(cx) {
            confirm_discard(window, cx, "Discard your changes?", then);
        }
    }

    fn row_button(&self, row: &Row, cx: &mut Context<Self>) -> Button {
        let (icon, title) = match (&row.draft, &row.rule.subject) {
            (Some(draft), _) if draft.text.is_empty() => (choice_icon(&draft.choice), draft.choice.title()),
            (Some(draft), _) => (choice_icon(&draft.choice), draft.text.clone()),
            (None, subject @ (Subject::User(_) | Subject::Other(_))) => (choice_icon(&Choice::of(subject)), self.subject_text(subject)),
            (None, Subject::Group(name)) => (choice_icon(&Choice::Group), format!("Group {name}").into()),
            (None, Subject::Token(token)) => (choice_icon(&Choice::Token), format!("Token {}", token.as_str()).into()),
            (None, subject) => (choice_icon(&Choice::of(subject)), Choice::of(subject).title()),
        };
        let key = row.key;
        list_button(("rule", key), icon, title, self.selected == Some(key), row.rule.inherited, cx)
            .on_click(cx.listener(move |editor, _, window, cx| editor.select(Some(key), window, cx)))
    }

    fn rules_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (above, here): (Vec<&Row>, Vec<&Row>) = self.visible_rows().partition(|row| row.rule.inherited);
        let above: Vec<_> = above.into_iter().map(|row| self.row_button(row, cx)).collect();
        let here: Vec<_> = here.into_iter().map(|row| self.row_button(row, cx)).collect();
        let is_empty = here.is_empty();
        let inherits = (!self.is_root()).then(|| {
            Checkbox::new("inherit-rules").label("Use the rules of the channels above").checked(self.inherits).on_click(cx.listener(
                |editor, checked: &bool, window, cx| editor.set_inherits(*checked, window, cx),
            ))
        });
        let tool = |id: &'static str, icon: Icon, tooltip: &'static str| Button::new(id).ghost().small().icon(icon).tooltip(tooltip);
        let tools = h_flex()
            .gap_1()
            .child(tool("add-rule", Icon::new(IconName::Plus), "Add a rule").on_click(cx.listener(|editor, _, window, cx| editor.add_rule(window, cx))))
            .child(
                tool("remove-rule", Icon::new(IconName::Close), "Remove the rule")
                    .disabled(self.own_index().is_none())
                    .on_click(cx.listener(|editor, _, window, cx| editor.remove_rule(window, cx))),
            )
            .child(
                tool("rule-up", Icon::empty().path("icons/rumble/arrow-up.svg"), "Move up")
                    .disabled(self.neighbour(Direction::Up).is_none())
                    .on_click(cx.listener(|editor, _, _, cx| editor.move_rule(Direction::Up, cx))),
            )
            .child(
                tool("rule-down", Icon::empty().path("icons/rumble/arrow-down.svg"), "Move down")
                    .disabled(self.neighbour(Direction::Down).is_none())
                    .on_click(cx.listener(|editor, _, _, cx| editor.move_rule(Direction::Down, cx))),
            );
        side_list()
            .children(inherits)
            .child(
                v_flex()
                    .id("rules")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_0p5()
                    .when(!above.is_empty(), |list| list.child(heading("From the channels above", cx)).children(above))
                    .child(heading("Of this channel", cx))
                    .when(is_empty, |list| list.child(note("No rules", cx)))
                    .children(here),
            )
            .child(note("When two rules disagree, the lower one counts.", cx))
            .child(tools)
    }

    fn rule_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(row), Some(who)) = (self.selected_row(), &self.who) else {
            let text = "Without rules, everyone may look into the channel, enter, speak, whisper, send messages and listen.";
            return div().flex_1().min_w_0().text_sm().text_color(cx.theme().muted_foreground).child(text).into_any_element();
        };
        let fixed = row.rule.inherited;
        let chosen = who.choice.read(cx).selected_value().copied();
        let applies = |id: &'static str, label: &'static str, checked: bool| Checkbox::new(id).label(label).checked(checked).disabled(fixed);
        let place = h_flex()
            .gap_4()
            .child(applies("applies-here", "This channel", row.rule.applies_here).on_click(cx.listener(|editor, checked: &bool, _, cx| {
                // A rule that applies nowhere makes no sense.
                editor.change(cx, |rule| {
                    rule.applies_here = *checked;
                    rule.applies_below |= !*checked;
                });
            })))
            .child(applies("applies-below", "Its sub-channels", row.rule.applies_below).on_click(cx.listener(|editor, checked: &bool, _, cx| {
                editor.change(cx, |rule| {
                    rule.applies_below = *checked;
                    rule.applies_here |= !*checked;
                });
            })));
        let who_label = "Who the rule is for";
        let choice = Select::new(&who.choice).accessibility_label(who_label).search_placeholder("Search").disabled(fixed);
        let second = match chosen {
            Some(Choice::Group) => {
                let groups = Select::new(&who.group).accessibility_label("Group").placeholder("Choose a group").search_placeholder("Search");
                Some(groups.disabled(fixed).into_any_element())
            }
            Some(choice) if choice.subject().is_none() => Some(Input::new(&who.text).aria_label("Name").disabled(fixed).into_any_element()),
            _ => None,
        };
        let mut permissions: Vec<AnyElement> = IN_CHANNEL.iter().map(|description| self.permission(row, description, cx)).collect();
        if self.is_root() {
            permissions.push(heading("On the whole server", cx).into_any_element());
            permissions.extend(ON_SERVER.iter().map(|description| self.permission(row, description, cx)));
        }
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_3()
            .child(
                v_flex().gap_1().child(div().text_sm().child(who_label)).child(
                    h_flex().gap_2().child(div().flex_1().min_w_0().child(choice)).children(second.map(|field| div().flex_1().min_w_0().child(field))),
                ),
            )
            .child(v_flex().gap_1().child(div().text_sm().child("Where it applies")).child(place))
            // A new element for each rule starts at the top.
            .child(v_flex().id(("permissions", row.key)).flex_1().min_h_0().overflow_y_scroll().pr_3().children(permissions))
            .into_any_element()
    }

    fn permission(&self, row: &Row, (permission, name, explanation): &Description, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .py_2()
            .gap_4()
            .items_start()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(*name))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(*explanation)),
            )
            .child(self.access_switch(row, *permission, name, cx))
            .into_any_element()
    }

    /// Deny, not set, or allow.
    fn access_switch(&self, row: &Row, permission: Permissions, name: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let present = row.rule.access(permission);
        let (red, green) = (colors::status_icon(cx.theme().danger, cx), colors::status_icon(cx.theme().success, cx));
        let options = [
            (Access::Deny, "Deny", Icon::new(IconName::Close), Some(red)),
            (Access::NotSet, "Not set", Icon::empty().path("icons/rumble/slash.svg"), None),
            (Access::Allow, "Allow", Icon::new(IconName::Check), Some(green)),
        ];
        let buttons = options.into_iter().enumerate().map(|(index, (access, label, icon, color))| {
            let chosen = access == present;
            // The chosen icon has the color of the text on the filled button, and a rule from above is grey.
            let icon = if chosen || row.rule.inherited { icon } else { icon.when_some(color, |icon, color| icon.text_color(color)) };
            let button = Button::new((label, permission.bits() as usize)).small().icon(icon).rounded(px(0.));
            let button = match (chosen, access) {
                (false, _) => button.ghost(),
                // Greyed out by the theme.
                (true, Access::Deny) if row.rule.inherited => button.danger(),
                (true, Access::Allow) if row.rule.inherited => button.success(),
                (true, Access::Deny) => button.custom(filled(red, cx)),
                (true, Access::NotSet) => button.secondary(),
                (true, Access::Allow) => button.custom(filled(green, cx)),
            };
            let button = button
                .selected(chosen)
                .toggled(chosen)
                .tooltip(label)
                .accessibility_label(format!("{name}: {label}"))
                .disabled(row.rule.inherited)
                .on_click(cx.listener(move |editor, _, _, cx| editor.change(cx, |rule| rule.set_access(permission, access))));
            div().when(index > 0, |el| el.border_l_1().border_color(cx.theme().border)).child(button)
        });
        let buttons: Vec<_> = buttons.collect();
        h_flex().flex_none().border_1().border_color(cx.theme().border).rounded(cx.theme().radius).overflow_hidden().children(buttons)
    }

    fn others_question(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.changed_by_others.as_ref()?;
        let text = "Somebody else has changed these rules since you opened them. Loading the new ones discards your changes.";
        Some(
            h_flex()
                .gap_2()
                .child(div().flex_1().min_w_0().text_sm().child(text))
                .child(Button::new("replace").label("Replace them").on_click(cx.listener(|editor, _, window, cx| editor.replace_others(window, cx))))
                .child(Button::new("load").label("Load the new rules").on_click(cx.listener(|editor, _, window, cx| editor.load_others(window, cx)))),
        )
    }
}

/// The chosen side of a switch.
fn filled(color: Hsla, cx: &App) -> ButtonCustomVariant {
    let on_it = cx.theme().background;
    ButtonCustomVariant::new(cx).color(color).foreground(on_it).hover(color).hover_foreground(on_it).active(color)
}

fn choice_icon(choice: &Choice) -> &'static str {
    match choice {
        Choice::User => "icons/rumble/user.svg",
        Choice::Token => "icons/rumble/key.svg",
        _ => "icons/rumble/users.svg",
    }
}

/// An entry of the list on the left. What comes from above is grey.
pub(super) fn list_button(
    id: impl Into<gpui::ElementId>,
    icon: &'static str,
    title: SharedString,
    selected: bool,
    from_above: bool,
    cx: &App,
) -> Button {
    let muted = cx.theme().muted_foreground;
    let content = h_flex()
        .w_full()
        .gap_2()
        .when(from_above, |el| el.text_color(muted))
        .child(Icon::empty().path(icon).small())
        .child(div().flex_1().min_w_0().truncate().child(title.clone()));
    Button::new(id).ghost().small().w_full().selected(selected).accessibility_label(title).child(content)
}

pub(super) fn side_list() -> gpui::Div {
    v_flex().w(px(LIST_WIDTH)).flex_none().h_full().gap_2()
}

pub(super) fn heading(text: &'static str, cx: &App) -> gpui::Div {
    div().pt_2().text_xs().text_color(cx.theme().muted_foreground).child(text)
}

pub(super) fn note(text: &'static str, cx: &App) -> gpui::Div {
    div().text_xs().text_color(cx.theme().muted_foreground).child(text)
}

impl Render for RulesEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = self.problem(cx);
        let can_save = problem.is_none() && self.known.is_some() && self.waiting.is_none() && self.changed_by_others.is_none();
        let problem = problem.or_else(|| self.failure.clone());
        let content = match (&self.known, self.section) {
            (None, _) => h_flex()
                .gap_1p5()
                .items_center()
                .text_color(cx.theme().muted_foreground)
                .when(self.waiting.is_some(), |el| el.child(Spinner::new().small()).child("Loading…"))
                .into_any_element(),
            (Some(_), Section::Rules) => {
                h_flex().size_full().gap_4().items_stretch().child(self.rules_list(cx)).child(self.rule_fields(cx)).into_any_element()
            }
            (Some(_), Section::Groups) => self.groups_section(cx).into_any_element(),
        };
        let body = v_flex()
            .flex_1()
            .min_h_0()
            .p_4()
            .gap_3()
            .child(
                h_flex().child(
                    TabBar::new("access-tabs")
                        .segmented()
                        .small()
                        .selected_index(if self.section == Section::Rules { 0 } else { 1 })
                        .on_click(cx.listener(|editor, index: &usize, window, cx| {
                            editor.open_section(if *index == 0 { Section::Rules } else { Section::Groups }, window, cx);
                        }))
                        .child(Tab::new().label("Rules"))
                        .child(Tab::new().label("Groups")),
                ),
            )
            .child(div().flex_1().min_h_0().child(content))
            .children(self.others_question(cx))
            .children(problem.map(|problem| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(problem)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|_, _, window, cx| {
                        let editor = cx.entity();
                        // Not from inside this entity's own update, which `when_unchanged` reads.
                        window.defer(cx, move |window, cx| Self::when_unchanged(&editor, window, cx, |window, _| window.remove_window()));
                    })))
                    .child(
                        Button::new("save")
                            .primary()
                            .label("Save")
                            .loading(matches!(self.waiting, Some((Asked::ForChange, _))))
                            .disabled(!can_save)
                            .on_click(cx.listener(|editor, _, window, cx| editor.save(window, cx))),
                    ),
            );
        let editor = cx.entity();
        let title_bar = TitleBar::new()
            .on_close_window(move |_, window, cx| Self::when_unchanged(&editor, window, cx, |window, _| window.remove_window()))
            .child(div().text_sm().min_w_0().truncate().child(self.title.clone()));
        v_flex().size_full().child(title_bar).child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::{acl, Acl, ChannelState, UserState};

    use super::*;
    use crate::net::VoiceOptions;

    type Made = (Entity<RulesEditor>, Entity<RosterView>);

    /// The editor of the channel Lobby (1), on a server where carol (7) is registered and connected.
    fn editor(cx: &mut gpui::TestAppContext) -> (Entity<RulesEditor>, Entity<RosterView>, &mut gpui::VisualTestContext) {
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
                    for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Lobby")] {
                        state.apply_channel_state(&ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() });
                    }
                    state.apply_user_state(&UserState { session: Some(2), name: Some("Carol".into()), user_id: Some(7), channel_id: Some(0), ..Default::default() });
                });
                let editor = cx.new(|cx| RulesEditor::new(1, 1, roster.clone(), net.clone(), window, cx));
                *made.borrow_mut() = Some((editor.clone(), roster));
                Root::new(editor, window, cx)
            })
        };
        let (editor, roster) = made.borrow_mut().take().expect("the window was opened");
        (editor, roster, cx)
    }

    fn rule(group: &str, inherited: bool) -> acl::ChanAcl {
        acl::ChanAcl { group: Some(group.into()), inherited: Some(inherited), grant: Some(4), ..Default::default() }
    }

    /// One rule from above and two of the channel.
    fn rules() -> AccessRules {
        let staff = acl::ChanGroup { name: "staff".into(), inherited: Some(true), inherited_members: vec![7, 8], ..Default::default() };
        Acl { channel_id: 1, acls: vec![rule("admin", true), rule("auth", false), rule("staff", false)], groups: vec![staff], ..Default::default() }.into()
    }

    fn answer(roster: &Entity<RosterView>, answer: RulesAnswer, cx: &mut gpui::VisualTestContext) {
        roster.update(cx, |_, cx| cx.emit(AccessRulesArrived(answer)));
        cx.run_until_parked();
    }

    fn name(roster: &Entity<RosterView>, names: &[(u32, &str)], cx: &mut gpui::VisualTestContext) {
        let names = names.iter().map(|(id, name)| (*id, name.to_string())).collect();
        roster.update(cx, |_, cx| cx.emit(RegisteredNamesArrived(names)));
        cx.run_until_parked();
    }

    fn write_who(editor: &Entity<RulesEditor>, choice: Choice, text: &str, cx: &mut gpui::VisualTestContext) {
        editor.update_in(cx, |editor, window, cx| {
            let who = editor.who.as_ref().expect("a rule is selected");
            who.choice.update(cx, |state, cx| state.set_selected_value(&choice, window, cx));
            editor.choose(choice, window, cx);
        });
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    fn subjects(editor: &RulesEditor) -> Vec<Subject> {
        editor.rows.iter().map(|row| row.rule.subject.clone()).collect()
    }

    fn state(editor: &Entity<RulesEditor>, cx: &mut gpui::VisualTestContext) -> (bool, Option<SharedString>) {
        editor.read_with(cx, |editor, cx| (editor.is_modified(), editor.problem(cx)))
    }

    #[gpui::test]
    async fn rules_are_added_moved_and_removed(cx: &mut gpui::TestAppContext) {
        let (editor, roster, cx) = editor(cx);
        answer(&roster, RulesAnswer::Present(rules()), cx);
        editor.read_with(cx, |editor, _| assert_eq!(editor.selected_row().map(|row| &row.rule.subject), Some(&Subject::Registered)));
        let staff = || Subject::Group("staff".into());
        let admin = || Subject::Group("admin".into());
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.neighbour(Direction::Up).is_none(), "the rule from above stays first");
            editor.move_rule(Direction::Down, cx);
            assert_eq!(subjects(editor), [admin(), staff(), Subject::Registered]);
            assert!(editor.is_modified() && editor.neighbour(Direction::Down).is_none());
            editor.add_rule(window, cx);
            assert_eq!(subjects(editor), [admin(), staff(), Subject::Registered, Subject::Everyone]);
            for _ in 0..3 {
                editor.remove_rule(window, cx);
            }
            assert_eq!(subjects(editor), [admin()]);
            assert_eq!(editor.selected_row().map(|row| &row.rule.subject), Some(&admin()));
            editor.remove_rule(window, cx);
            assert_eq!(subjects(editor), [admin()], "it is not of this channel");
            editor.change(cx, |rule| rule.applies_here = false);
            assert!(editor.rows[0].rule.applies_here);
            editor.set_inherits(false, window, cx);
            assert!(editor.selected_row().is_none() && editor.who.is_none());
        });
    }

    #[gpui::test]
    async fn a_user_is_known_once_the_server_gives_the_number(cx: &mut gpui::TestAppContext) {
        let (editor, roster, cx) = editor(cx);
        answer(&roster, RulesAnswer::Present(rules()), cx);
        write_who(&editor, Choice::User, "carol", cx);
        editor.read_with(cx, |editor, _| assert_eq!(subjects(editor)[1], Subject::User(7)));
        assert_eq!(state(&editor, cx), (true, None));

        write_who(&editor, Choice::User, "dave", cx);
        assert!(state(&editor, cx).1.is_some(), "nobody knows yet who that is");
        name(&roster, &[], cx);
        editor.read_with(cx, |editor, _| assert!(editor.rows[1].draft.as_ref().is_some_and(|draft| draft.is_unknown)));
        name(&roster, &[(9, "Dave")], cx);
        editor.read_with(cx, |editor, _| assert_eq!(subjects(editor)[1], Subject::User(9)));
        assert_eq!(state(&editor, cx), (true, None));

        write_who(&editor, Choice::Token, "#word", cx);
        assert!(state(&editor, cx).1.is_some());
        write_who(&editor, Choice::Token, "word", cx);
        editor.read_with(cx, |editor, _| assert_eq!(subjects(editor)[1], Subject::parse("#word")));
        write_who(&editor, Choice::Other, "~sub,0,1", cx);
        editor.read_with(cx, |editor, _| assert_eq!(subjects(editor)[1], Subject::Other("~sub,0,1".into())));
    }

    #[gpui::test]
    async fn a_group_is_chosen_in_a_field_of_its_own(cx: &mut gpui::TestAppContext) {
        let (editor, roster, cx) = editor(cx);
        answer(&roster, RulesAnswer::Present(rules()), cx);
        let group = |cx: &mut gpui::VisualTestContext| {
            editor.read_with(cx, |editor, cx| editor.who.as_ref().and_then(|who| who.group.read(cx).selected_value().cloned()))
        };
        editor.update_in(cx, |editor, window, cx| editor.choose(Choice::Group, window, cx));
        assert_eq!(state(&editor, cx).1.as_deref(), Some("Choose a group."));
        assert_eq!(group(cx), None);
        editor.update_in(cx, |editor, window, cx| {
            editor.choose_group(&"staff".into(), cx);
            assert_eq!(subjects(editor)[1], Subject::Group("staff".into()));
            editor.select(editor.selected, window, cx);
        });
        assert_eq!(group(cx).as_deref(), Some("staff"));
        assert_eq!(state(&editor, cx), (true, None));

        // The channel has no group "admin" any more, but the rule still names it.
        editor.update_in(cx, |editor, window, cx| editor.select(Some(editor.rows[0].key), window, cx));
        assert_eq!(group(cx).as_deref(), Some("admin"));
    }

    #[gpui::test]
    async fn members_join_and_are_excluded(cx: &mut gpui::TestAppContext) {
        let (editor, roster, cx) = editor(cx);
        answer(&roster, RulesAnswer::Present(rules()), cx);
        let add = |name: &str, cx: &mut gpui::VisualTestContext| {
            editor.update_in(cx, |editor, window, cx| {
                editor.new_member.update(cx, |field, cx| field.set_value(name.to_string(), window, cx));
                editor.add_member(window, cx);
            });
        };
        let members = |cx: &mut gpui::VisualTestContext| {
            editor.read_with(cx, |editor, _| (editor.groups[0].added.iter().copied().collect::<Vec<_>>(), editor.group_problem.is_some()))
        };
        add("Carol", cx);
        assert_eq!(members(cx), (vec![], false), "a member already, from above");
        add("dave", cx);
        name(&roster, &[], cx);
        assert_eq!(members(cx), (vec![], true));
        add("dave", cx);
        name(&roster, &[(9, "Dave")], cx);
        assert_eq!(members(cx), (vec![9], false));
        assert!(state(&editor, cx).0);
    }

    #[gpui::test]
    async fn the_changes_of_others_are_not_lost_unasked(cx: &mut gpui::TestAppContext) {
        let (editor, roster, cx) = editor(cx);
        answer(&roster, RulesAnswer::Present(rules()), cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.remove_rule(window, cx);
            editor.save(window, cx);
            assert!(editor.waiting.is_some());
        });
        let theirs = AccessRules { inherits: false, ..rules() };
        answer(&roster, RulesAnswer::ChangedByOthers(theirs.clone()), cx);
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.waiting.is_none() && editor.changed_by_others.is_some());
            assert_eq!(editor.rows.len(), 2, "one's own changes are still there");
            editor.replace_others(window, cx);
            assert_eq!(editor.known.as_ref(), Some(&theirs));
            assert!(editor.waiting.is_some() && editor.rows.len() == 2);
        });
        answer(&roster, RulesAnswer::ChangedByOthers(theirs.clone()), cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.load_others(window, cx);
            assert_eq!(editor.edited(), theirs);
            assert!(!editor.is_modified());
        });
    }

    #[gpui::test]
    async fn what_the_server_did_not_take_is_shown(cx: &mut gpui::TestAppContext) {
        let (editor, roster, cx) = editor(cx);
        answer(&roster, RulesAnswer::Present(rules()), cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.add_rule(window, cx);
            editor.save(window, cx);
        });
        answer(&roster, RulesAnswer::Changed(rules()), cx);
        editor.read_with(cx, |editor, _| {
            assert!(editor.failure.is_some() && editor.waiting.is_none());
            assert_eq!(editor.edited(), rules());
        });

        // Refused, or not answered: the changes stay, to try again.
        editor.update_in(cx, |editor, window, cx| {
            editor.add_rule(window, cx);
            editor.save(window, cx);
        });
        roster.update(cx, |_, cx| cx.emit(ChannelNews::Refused("no".into())));
        editor.read_with(cx, |editor, _| assert!(editor.failure.as_deref() == Some("no") && editor.is_modified()));
        editor.update_in(cx, |editor, window, cx| editor.save(window, cx));
        cx.executor().advance_clock(ANSWER_TIME);
        cx.run_until_parked();
        editor.read_with(cx, |editor, _| assert!(editor.waiting.is_none() && editor.failure.is_some() && editor.is_modified()));
        let late = editor.read_with(cx, |editor, _| editor.edited());
        answer(&roster, RulesAnswer::Changed(late), cx);
        assert!(!state(&editor, cx).0, "the change was made after all");
    }

    #[gpui::test]
    async fn the_rules_have_a_window_which_asks_before_it_loses_changes(cx: &mut gpui::TestAppContext) {
        let (embedded, roster, main) = editor(cx);
        let net = embedded.read_with(main, |editor, _| editor.net.clone());
        let open = |channel_id: u32, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| open_access_rules(channel_id, roster.clone(), net.clone(), cx));
            cx.run_until_parked();
            let handle = cx.update(|_, cx| RulesWindow::handle(cx)).expect("the window is open");
            let root = handle.entity(cx).expect("the window has not closed");
            let shown = root.read_with(cx, |root, _| root.view().clone().downcast::<RulesEditor>().expect("it shows the editor"));
            (shown, gpui::VisualTestContext::from_window(handle.into(), cx))
        };
        let (first, _) = open(1, main);
        let (second, _) = open(0, main);
        assert_eq!(second.read_with(main, |editor, _| editor.channel_id), 0, "nothing was changed: the other channel takes the place");
        assert_ne!(first, second);

        let (changed, mut window) = open(1, main);
        answer(&roster, RulesAnswer::Present(rules()), main);
        changed.update_in(&mut window, |editor, window, cx| editor.add_rule(window, cx));
        assert_eq!(open(1, main).0, changed, "the same channel");
        assert_eq!(open(0, main).0, changed, "the user is asked first");
        assert!(!window.simulate_close(), "nor does the window close");
        window.run_until_parked();
        assert!(window.update(|window, cx| window.has_active_dialog(cx)));
        // The question comes in with an animation.
        main.executor().advance_clock(Duration::from_secs(1));
        window.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let discard = window.debug_bounds("dialog-0").expect("the question is shown").bottom_right() - gpui::point(px(50.), px(32.));
        window.simulate_click(discard, gpui::Modifiers::default());
        main.run_until_parked();
        let (other, mut window) = open(0, main);
        assert_eq!(other.read_with(main, |editor, _| editor.channel_id), 0);

        other.update_in(&mut window, |editor, window, cx| editor.close(window, cx));
        main.run_until_parked();
        assert_eq!(main.windows().len(), 1);
    }
}
